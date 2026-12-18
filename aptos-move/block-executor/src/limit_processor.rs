// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    counters, hot_state_op_accumulator::BlockHotStateOpAccumulator, types::ReadWriteSummary,
};
use aptos_logger::{info, warn};
use aptos_metrics_core::IntCounterVecHelper;
use aptos_types::{
    error::PanicError,
    fee_statement::FeeStatement,
    on_chain_config::{BlockGasLimitType, OnChainHotStateConfig},
    transaction::block_epilogue::{BlockEndInfo, TBlockEndInfoExt},
};
use claims::{assert_le, assert_none};
use once_cell::sync::Lazy;
use parking_lot::RwLock;
use std::{
    any::Any,
    collections::BTreeSet,
    env,
    fmt::Debug,
    hash::Hash,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};

pub static PRINT_CONFLICTS_INFO: Lazy<bool> =
    Lazy::new(|| env::var("PRINT_CONFLICTS_INFO").is_ok());

/// Callback that receives per-transaction read/write summaries, see
/// [set_read_write_summary_sink].
pub type ReadWriteSummarySink = Arc<dyn Fn(&FeeStatement, &dyn Any) + Send + Sync>;

static READ_WRITE_SUMMARY_SINK_INSTALLED: AtomicBool = AtomicBool::new(false);
static READ_WRITE_SUMMARY_SINK: Lazy<RwLock<Option<ReadWriteSummarySink>>> =
    Lazy::new(|| RwLock::new(None));

/// Installs (or, with [None], removes) a process-wide sink for offline analysis tools, such as
/// aptos-replay-benchmark. When installed, the sink is called for every committed transaction,
/// in commit order, with its fee statement and its read/write summary (the same summary used by
/// the conflict-aware block gas limit, i.e., with Block-STM conflict semantics: aggregator deltas
/// and in-place delayed field changes are not conflicting writes). The summary is passed as
/// [Any] to keep the sink non-generic: for AptosVM it is a `ReadWriteSummary<StateKey, StructTag>`.
/// The summary is reported before resource group conflicts are collapsed.
///
/// Summaries are only computed when the block gas limit type has a conflict penalty window.
/// Not meant to be used by nodes: there is a single sink for all concurrently executing blocks.
pub fn set_read_write_summary_sink(sink: Option<ReadWriteSummarySink>) {
    let mut guard = READ_WRITE_SUMMARY_SINK.write();
    READ_WRITE_SUMMARY_SINK_INSTALLED.store(sink.is_some(), Ordering::Release);
    *guard = sink;
}

fn report_to_read_write_summary_sink(fee_statement: &FeeStatement, summary: &dyn Any) {
    if READ_WRITE_SUMMARY_SINK_INSTALLED.load(Ordering::Acquire) {
        if let Some(sink) = READ_WRITE_SUMMARY_SINK.read().as_ref() {
            sink(fee_statement, summary);
        }
    }
}

pub struct BlockGasLimitProcessor<K, T> {
    block_gas_limit_type: BlockGasLimitType,
    block_gas_limit_override: Option<u64>,
    accumulated_raw_block_gas: u64,
    accumulated_effective_block_gas: u64,
    accumulated_approx_output_size: u64,
    accumulated_fee_statement: FeeStatement,
    txn_fee_statements: Vec<FeeStatement>,
    txn_read_write_summaries: Vec<ReadWriteSummary<K, T>>,
    start_time: Instant,
    print_conflicts_info: bool,
    hot_state_op_accumulator: Option<BlockHotStateOpAccumulator<K>>,
    /// When set, `should_end_block` returned true and this label identifies which limit fired.
    /// `"gas"` for the per-block effective-gas limit; `"output_size"` for the output-size limit.
    halted_by: Option<&'static str>,
}

impl<K, T> BlockGasLimitProcessor<K, T>
where
    K: Send + Sync + Clone + Hash + Eq + Debug + 'static,
    T: Eq + Hash + Debug + 'static,
{
    pub fn new(
        block_gas_limit_type: BlockGasLimitType,
        block_gas_limit_override: Option<u64>,
        hot_state_config: Option<&OnChainHotStateConfig>,
        init_size: usize,
    ) -> Self {
        let hot_state_op_accumulator = block_gas_limit_type
            .add_block_limit_outcome_onchain()
            .then(|| BlockHotStateOpAccumulator::new(hot_state_config));
        Self {
            block_gas_limit_type,
            block_gas_limit_override,
            accumulated_raw_block_gas: 0,
            accumulated_effective_block_gas: 0,
            accumulated_approx_output_size: 0,
            accumulated_fee_statement: FeeStatement::zero(),
            txn_fee_statements: Vec::with_capacity(init_size),
            txn_read_write_summaries: Vec::with_capacity(init_size),
            start_time: Instant::now(),
            // TODO: have a configuration for it.
            print_conflicts_info: *PRINT_CONFLICTS_INFO,
            hot_state_op_accumulator,
            halted_by: None,
        }
    }

    pub(crate) fn accumulate_fee_statement(
        &mut self,
        fee_statement: FeeStatement,
        txn_read_write_summary: Option<ReadWriteSummary<K, T>>,
        approx_output_size: Option<u64>,
    ) {
        self.accumulated_fee_statement
            .add_fee_statement(&fee_statement);
        self.txn_fee_statements.push(fee_statement);

        let conflict_multiplier = if let Some(conflict_overlap_length) =
            self.block_gas_limit_type.conflict_penalty_window()
        {
            let txn_read_write_summary = txn_read_write_summary.expect(
                "txn_read_write_summary needs to be computed if conflict_penalty_window is set",
            );
            if self.print_conflicts_info {
                println!("{:?}", txn_read_write_summary);
            }
            report_to_read_write_summary_sink(&fee_statement, &txn_read_write_summary);
            let rw_summary = if self
                .block_gas_limit_type
                .use_granular_resource_group_conflicts()
            {
                txn_read_write_summary
            } else {
                txn_read_write_summary.collapse_resource_group_conflicts()
            };
            self.txn_read_write_summaries.push(rw_summary);
            self.compute_conflict_multiplier(conflict_overlap_length as usize)
        } else {
            assert_none!(txn_read_write_summary);
            1
        };

        // When the accumulated execution and io gas of the committed txns exceeds
        // PER_BLOCK_GAS_LIMIT, early halt BlockSTM. Storage fee does not count towards
        // the per block gas limit, as we measure execution related cost here.
        let raw_gas_used = fee_statement.execution_gas_used()
            * self
                .block_gas_limit_type
                .execution_gas_effective_multiplier()
            + fee_statement.io_gas_used() * self.block_gas_limit_type.io_gas_effective_multiplier();
        self.accumulated_raw_block_gas += raw_gas_used;
        self.accumulated_effective_block_gas += conflict_multiplier * raw_gas_used;

        if self.block_gas_limit_type.block_output_limit().is_some() {
            self.accumulated_approx_output_size += approx_output_size
                .expect("approx_output_size needs to be computed if block_output_limit is set");
        } else {
            assert_none!(approx_output_size);
        }
    }

    /// Returns whether hot state promotions are being accumulated for this block. Callers
    /// use this to skip extracting the per-transaction key sets when they would be unused.
    pub(crate) fn is_hot_state_accumulation_enabled(&self) -> bool {
        self.hot_state_op_accumulator.is_some()
    }

    /// Feeds the hot state accumulator with the keys the transaction read (the VM-observed
    /// read set carried by the output) and the keys it writes. Called per transaction in
    /// commit order.
    pub(crate) fn accumulate_hot_state_rw<'a>(
        &mut self,
        writes: impl Iterator<Item = &'a K>,
        reads: impl Iterator<Item = &'a K>,
    ) where
        K: 'a,
    {
        if let Some(accumulator) = &mut self.hot_state_op_accumulator {
            accumulator.add_transaction(writes, reads);
        }
    }

    fn block_gas_limit(&self) -> Option<u64> {
        // The override is proposer-supplied (via the payload's TxnAndGasLimits) and
        // is not validated against the on-chain cap during consensus payload
        // verification. Clamp it to the on-chain limit so a Byzantine proposer
        // cannot raise the per-block gas cap; the override may only lower it.
        match (
            self.block_gas_limit_override,
            self.block_gas_limit_type.block_gas_limit(),
        ) {
            (Some(override_limit), Some(onchain_limit)) => Some(override_limit.min(onchain_limit)),
            (Some(override_limit), None) => Some(override_limit),
            (None, onchain_limit) => onchain_limit,
        }
    }

    fn should_end_block(&mut self, mode: &str) -> bool {
        if let Some(per_block_gas_limit) = self.block_gas_limit() {
            // When the accumulated block gas of the committed txns exceeds
            // PER_BLOCK_GAS_LIMIT, early halt BlockSTM.
            let accumulated_block_gas = self.get_effective_accumulated_block_gas();
            if accumulated_block_gas >= per_block_gas_limit {
                counters::EXCEED_PER_BLOCK_GAS_LIMIT_COUNT.inc_with(&[mode]);
                info!(
                    "[BlockSTM]: execution ({}) early halted due to \
                    accumulated_block_gas {} >= PER_BLOCK_GAS_LIMIT {}",
                    mode, accumulated_block_gas, per_block_gas_limit,
                );
                self.halted_by = Some("gas");
                return true;
            }
        }

        if let Some(per_block_output_limit) = self.block_gas_limit_type.block_output_limit() {
            let accumulated_output = self.get_accumulated_approx_output_size();
            if accumulated_output >= per_block_output_limit {
                counters::EXCEED_PER_BLOCK_OUTPUT_LIMIT_COUNT.inc_with(&[mode]);
                info!(
                    "[BlockSTM]: execution ({}) early halted due to \
                    accumulated_output {} >= PER_BLOCK_OUTPUT_LIMIT {}",
                    mode, accumulated_output, per_block_output_limit,
                );
                self.halted_by = Some("output_size");
                return true;
            }
        }

        false
    }

    pub(crate) fn should_end_block_parallel(&mut self) -> bool {
        self.should_end_block(counters::Mode::PARALLEL)
    }

    pub(crate) fn should_end_block_sequential(&mut self) -> bool {
        self.should_end_block(counters::Mode::SEQUENTIAL)
    }

    fn get_effective_accumulated_block_gas(&self) -> u64 {
        self.accumulated_effective_block_gas
    }

    fn get_accumulated_approx_output_size(&self) -> u64 {
        self.accumulated_approx_output_size
    }

    fn compute_conflict_multiplier(&self, conflict_overlap_length: usize) -> u64 {
        let start = self
            .txn_read_write_summaries
            .len()
            .saturating_sub(conflict_overlap_length);
        let end = self.txn_read_write_summaries.len() - 1;

        let mut conflict_count = 0;
        let current = &self.txn_read_write_summaries[end];
        for prev in &self.txn_read_write_summaries[start..end] {
            if current.conflicts_with_previous(prev) {
                if self.print_conflicts_info {
                    println!(
                        "Conflicts with previous: {:?}",
                        current.find_conflicts(prev)
                    );
                }
                conflict_count += 1;
            }
        }
        if self.print_conflicts_info {
            println!(
                "Number of conflicts: {} out of {}",
                conflict_count, conflict_overlap_length
            );
        }
        assert_le!(conflict_count + 1, conflict_overlap_length);
        (conflict_count + 1) as u64
    }

    fn finish_update_counters_and_log_info(
        &self,
        is_parallel: bool,
        num_committed: u32,
        num_total: u32,
        num_workers: usize,
    ) {
        let accumulated_effective_block_gas = self.get_effective_accumulated_block_gas();
        let accumulated_approx_output_size = self.get_accumulated_approx_output_size();
        let accumulated_raw_block_gas = self.accumulated_raw_block_gas;

        counters::update_block_gas_counters(
            &self.accumulated_fee_statement,
            accumulated_effective_block_gas,
            accumulated_approx_output_size,
            num_committed as usize,
            is_parallel,
        );
        counters::update_txn_gas_counters(&self.txn_fee_statements, is_parallel);

        if let Some(reason) = self.halted_by {
            let mode = if is_parallel {
                counters::Mode::PARALLEL
            } else {
                counters::Mode::SEQUENTIAL
            };
            let cut = num_total.saturating_sub(num_committed);
            counters::BLOCK_TXNS_CUT_BY_LIMIT
                .with_label_values(&[reason, mode])
                .observe(cut as f64);
        }

        info!(
            eff_gas = accumulated_effective_block_gas,
            raw_gas = accumulated_raw_block_gas,
            gas_lmt = self.block_gas_limit_type.block_gas_limit().unwrap_or(0),
            gas_lmt_override = self.block_gas_limit_override.unwrap_or(0),
            output_size = accumulated_approx_output_size,
            output_lmt = self.block_gas_limit_type.block_output_limit().unwrap_or(0),
            elapsed_ms = self.start_time.elapsed().as_millis(),
            committed = num_committed,
            total = num_total,
            workers = num_workers,
            parallel = is_parallel,
            "block_executed",
        );
    }

    pub(crate) fn finish_parallel_update_counters_and_log_info(
        &self,
        num_committed: u32,
        num_total: u32,
        num_workers: usize,
    ) {
        self.finish_update_counters_and_log_info(true, num_committed, num_total, num_workers)
    }

    pub(crate) fn finish_sequential_update_counters_and_log_info(
        &self,
        num_committed: u32,
        num_total: u32,
    ) {
        self.finish_update_counters_and_log_info(false, num_committed, num_total, 1)
    }

    pub(crate) fn get_block_end_info<O, F, S>(
        &self,
        convert: F,
        key_size: S,
    ) -> Result<TBlockEndInfoExt<O>, PanicError>
    where
        O: Debug + Ord,
        F: Fn(&K) -> Result<O, PanicError>,
        S: Fn(&O) -> usize,
    {
        let inner = BlockEndInfo::V0 {
            block_gas_limit_reached: self
                .block_gas_limit()
                .map(|per_block_gas_limit| {
                    self.get_effective_accumulated_block_gas() >= per_block_gas_limit
                })
                .unwrap_or(false),
            block_output_limit_reached: self
                .block_gas_limit_type
                .block_output_limit()
                .map(|per_block_output_limit| {
                    self.get_accumulated_approx_output_size() >= per_block_output_limit
                })
                .unwrap_or(false),
            block_effective_block_gas_units: self.get_effective_accumulated_block_gas(),
            block_approx_output_size: self.get_accumulated_approx_output_size(),
        };

        let to_make_hot = self.get_keys_to_make_hot(convert, &key_size)?;
        if self.hot_state_op_accumulator.is_some() {
            counters::HOT_STATE_PROMOTIONS_PER_BLOCK.observe(to_make_hot.len() as f64);
            let promoted_bytes: usize = to_make_hot.iter().map(key_size).sum();
            counters::HOT_STATE_PROMOTION_BYTES_PER_BLOCK.observe(promoted_bytes as f64);
        }
        Ok(TBlockEndInfoExt::new(inner, to_make_hot))
    }

    fn get_keys_to_make_hot<O, F, S>(
        &self,
        convert: F,
        key_size: S,
    ) -> Result<BTreeSet<O>, PanicError>
    where
        O: Ord,
        F: Fn(&K) -> Result<O, PanicError>,
        S: Fn(&O) -> usize,
    {
        match self.hot_state_op_accumulator.as_ref() {
            Some(acc) => acc.get_keys_to_make_hot(convert, key_size),
            None => {
                warn!("BlockHotStateOpAccumulator is not set.");
                Ok(BTreeSet::new())
            },
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::{combinatorial_tests::types::KeyType, types::InputOutputKey};
    use aptos_mvhashmap::types::FastHashSet;
    // TODO: add tests for accumulate_fee_statement / compute_conflict_multiplier for different BlockGasLimitType configs

    const DEFAULT_COMPLEX_LIMIT: BlockGasLimitType = BlockGasLimitType::ComplexLimitV1 {
        effective_block_gas_limit: 1000000,
        execution_gas_effective_multiplier: 1,
        io_gas_effective_multiplier: 1,
        conflict_penalty_window: 1,
        use_module_publishing_block_conflict: false,
        block_output_limit: None,
        include_user_txn_size_in_block_output: true,
        add_block_limit_outcome_onchain: false,
        use_granular_resource_group_conflicts: false,
    };

    type TestProcessor = BlockGasLimitProcessor<KeyType<u64>, u32>;

    #[test]
    fn test_output_limit_not_used() {
        let mut processor = TestProcessor::new(DEFAULT_COMPLEX_LIMIT, None, None, 10);
        // Assert passing none here doesn't panic.
        processor.accumulate_fee_statement(FeeStatement::zero(), None, None);
        assert!(!processor.should_end_block_parallel());
    }

    fn execution_fee(execution_gas: u64) -> FeeStatement {
        FeeStatement::builder()
            .total_charge_gas_units(execution_gas)
            .execution_gas_units(execution_gas)
            .io_gas_units(0)
            .storage_fee_octas(0)
            .storage_fee_refund_octas(0)
            .build()
    }

    #[test]
    fn test_gas_limit() {
        let block_gas_limit = BlockGasLimitType::ComplexLimitV1 {
            effective_block_gas_limit: 100,
            execution_gas_effective_multiplier: 1,
            io_gas_effective_multiplier: 1,
            conflict_penalty_window: 1,
            use_module_publishing_block_conflict: false,
            block_output_limit: None,
            include_user_txn_size_in_block_output: true,
            add_block_limit_outcome_onchain: false,
            use_granular_resource_group_conflicts: false,
        };

        let mut processor = TestProcessor::new(block_gas_limit, None, None, 10);

        processor.accumulate_fee_statement(execution_fee(10), None, None);
        assert!(!processor.should_end_block_parallel());
        processor.accumulate_fee_statement(execution_fee(50), None, None);
        assert!(!processor.should_end_block_parallel());
        processor.accumulate_fee_statement(execution_fee(40), None, None);
        assert!(processor.should_end_block_parallel());
    }

    #[test]
    fn test_override_cannot_exceed_onchain_limit() {
        // Onchain effective cap is 100. A (potentially Byzantine) proposer-supplied
        // override of u64::MAX must be clamped to 100, not honored as-is.
        let block_gas_limit = BlockGasLimitType::ComplexLimitV1 {
            effective_block_gas_limit: 100,
            execution_gas_effective_multiplier: 1,
            io_gas_effective_multiplier: 1,
            conflict_penalty_window: 1,
            use_module_publishing_block_conflict: false,
            block_output_limit: None,
            include_user_txn_size_in_block_output: true,
            add_block_limit_outcome_onchain: false,
            use_granular_resource_group_conflicts: false,
        };

        let mut processor = TestProcessor::new(block_gas_limit, Some(u64::MAX), None, 10);

        processor.accumulate_fee_statement(execution_fee(60), None, None);
        assert!(!processor.should_end_block_parallel());
        // After 110 raw gas, the clamped (=100) onchain cap must trigger early halt.
        processor.accumulate_fee_statement(execution_fee(50), None, None);
        assert!(processor.should_end_block_parallel());
    }

    #[test]
    fn test_override_can_lower_onchain_limit() {
        // Override may still lower the effective cap below the onchain value.
        let block_gas_limit = BlockGasLimitType::ComplexLimitV1 {
            effective_block_gas_limit: 1_000_000,
            execution_gas_effective_multiplier: 1,
            io_gas_effective_multiplier: 1,
            conflict_penalty_window: 1,
            use_module_publishing_block_conflict: false,
            block_output_limit: None,
            include_user_txn_size_in_block_output: true,
            add_block_limit_outcome_onchain: false,
            use_granular_resource_group_conflicts: false,
        };

        let mut processor = TestProcessor::new(block_gas_limit, Some(50), None, 10);

        processor.accumulate_fee_statement(execution_fee(20), None, None);
        assert!(!processor.should_end_block_parallel());
        processor.accumulate_fee_statement(execution_fee(40), None, None);
        assert!(processor.should_end_block_parallel());
    }

    #[test]
    fn test_override_when_onchain_is_no_limit() {
        // When the onchain config has no cap, the override applies as given:
        // there is no protocol cap to enforce, and Byzantine-amplification is moot.
        let mut processor = TestProcessor::new(BlockGasLimitType::NoLimit, Some(50), None, 10);

        processor.accumulate_fee_statement(execution_fee(20), None, None);
        assert!(!processor.should_end_block_parallel());
        processor.accumulate_fee_statement(execution_fee(40), None, None);
        assert!(processor.should_end_block_parallel());
    }

    #[test]
    fn test_output_limit_used() {
        let block_gas_limit = BlockGasLimitType::ComplexLimitV1 {
            effective_block_gas_limit: 1000000,
            execution_gas_effective_multiplier: 1,
            io_gas_effective_multiplier: 1,
            conflict_penalty_window: 1,
            use_module_publishing_block_conflict: false,
            block_output_limit: Some(100),
            include_user_txn_size_in_block_output: true,
            add_block_limit_outcome_onchain: false,
            use_granular_resource_group_conflicts: false,
        };

        let mut processor = TestProcessor::new(block_gas_limit, None, None, 10);

        processor.accumulate_fee_statement(FeeStatement::zero(), None, Some(10));
        assert_eq!(processor.accumulated_approx_output_size, 10);
        assert!(!processor.should_end_block_parallel());
        processor.accumulate_fee_statement(FeeStatement::zero(), None, Some(50));
        assert_eq!(processor.accumulated_approx_output_size, 60);
        assert!(!processor.should_end_block_parallel());
        processor.accumulate_fee_statement(FeeStatement::zero(), None, Some(40));
        assert_eq!(processor.accumulated_approx_output_size, 100);
        assert!(processor.should_end_block_parallel());
    }

    fn to_map(
        reads: &[InputOutputKey<u64, u32>],
    ) -> FastHashSet<InputOutputKey<KeyType<u64>, u32>> {
        reads
            .iter()
            .map(|key| match key {
                InputOutputKey::Resource(k) => InputOutputKey::Resource(KeyType(*k)),
                InputOutputKey::Group(k, t) => InputOutputKey::Group(KeyType(*k), *t),
                InputOutputKey::DelayedField(i) => InputOutputKey::DelayedField(*i),
            })
            .collect()
    }

    #[test]
    fn test_conflict_limit_coarse_resource_groups() {
        let block_gas_limit = BlockGasLimitType::ComplexLimitV1 {
            effective_block_gas_limit: 1000,
            execution_gas_effective_multiplier: 1,
            io_gas_effective_multiplier: 1,
            conflict_penalty_window: 8,
            use_module_publishing_block_conflict: false,
            block_output_limit: None,
            include_user_txn_size_in_block_output: true,
            add_block_limit_outcome_onchain: false,
            use_granular_resource_group_conflicts: false,
        };

        let mut processor = TestProcessor::new(block_gas_limit, None, None, 10);

        processor.accumulate_fee_statement(
            execution_fee(10),
            Some(ReadWriteSummary::new(
                to_map(&[InputOutputKey::Resource(1)]),
                to_map(&[InputOutputKey::Resource(1)]),
            )),
            None,
        );
        assert_eq!(1, processor.compute_conflict_multiplier(8));
        assert_eq!(processor.accumulated_effective_block_gas, 10);
        assert!(!processor.should_end_block_parallel());
        processor.accumulate_fee_statement(
            execution_fee(10),
            Some(ReadWriteSummary::new(
                to_map(&[InputOutputKey::Resource(1)]),
                to_map(&[InputOutputKey::Group(1, 1)]),
            )),
            None,
        );
        assert_eq!(2, processor.compute_conflict_multiplier(8));
        assert_eq!(processor.accumulated_effective_block_gas, 30);
        assert!(!processor.should_end_block_parallel());
        processor.accumulate_fee_statement(
            execution_fee(10),
            Some(ReadWriteSummary::new(
                to_map(&[InputOutputKey::Group(2, 1)]),
                to_map(&[InputOutputKey::Group(2, 1)]),
            )),
            None,
        );
        assert_eq!(1, processor.compute_conflict_multiplier(8));
        assert_eq!(processor.accumulated_effective_block_gas, 40);
        assert!(!processor.should_end_block_parallel());
        processor.accumulate_fee_statement(
            execution_fee(10),
            Some(ReadWriteSummary::new(
                to_map(&[InputOutputKey::Group(2, 2)]),
                to_map(&[InputOutputKey::Group(2, 2)]),
            )),
            None,
        );
        assert_eq!(2, processor.compute_conflict_multiplier(8));
        assert_eq!(processor.accumulated_effective_block_gas, 60);
        assert!(!processor.should_end_block_parallel());
    }

    #[test]
    fn test_conflict_limit_granular_resource_groups() {
        let block_gas_limit = BlockGasLimitType::ComplexLimitV1 {
            effective_block_gas_limit: 1000,
            execution_gas_effective_multiplier: 1,
            io_gas_effective_multiplier: 1,
            conflict_penalty_window: 8,
            use_module_publishing_block_conflict: false,
            block_output_limit: None,
            include_user_txn_size_in_block_output: true,
            add_block_limit_outcome_onchain: false,
            use_granular_resource_group_conflicts: true,
        };

        let mut processor = TestProcessor::new(block_gas_limit, None, None, 10);

        assert!(!processor.should_end_block_parallel());
        processor.accumulate_fee_statement(
            execution_fee(10),
            Some(ReadWriteSummary::new(
                to_map(&[InputOutputKey::Group(2, 1)]),
                to_map(&[InputOutputKey::Group(2, 1)]),
            )),
            None,
        );
        assert_eq!(1, processor.compute_conflict_multiplier(8));
        assert_eq!(processor.accumulated_effective_block_gas, 10);
        assert!(!processor.should_end_block_parallel());
        processor.accumulate_fee_statement(
            execution_fee(10),
            Some(ReadWriteSummary::new(
                to_map(&[InputOutputKey::Group(2, 2)]),
                to_map(&[InputOutputKey::Group(2, 2)]),
            )),
            None,
        );
        assert_eq!(1, processor.compute_conflict_multiplier(8));
        assert_eq!(processor.accumulated_effective_block_gas, 20);
        assert!(!processor.should_end_block_parallel());
    }
}
