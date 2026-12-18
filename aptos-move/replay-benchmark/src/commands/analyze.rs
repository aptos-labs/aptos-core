// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    analysis::{analyze, AnalysisConfig},
    commands::init_logger_and_metrics,
    state_view::ReadSet,
};
use anyhow::anyhow;
use aptos_logger::Level;
use aptos_types::transaction::TransactionBlock;
use aptos_vm_environment::prod_configs::set_layout_caches;
use clap::Parser;
use std::path::PathBuf;
use tokio::fs;

#[derive(Parser)]
#[command(
    about = "Captures per-transaction read/write sets of saved blocks, measures Block-STM, and \
             compares it against oracle schedules computed from the true dependency DAG"
)]
pub struct AnalyzeCommand {
    #[clap(long, default_value_t = Level::Error)]
    log_level: Level,

    #[clap(long, help = "File where blocks of transactions are saved")]
    transactions_file: String,

    #[clap(long, help = "File where the input states are saved")]
    inputs_file: String,

    #[clap(
        long,
        help = "Directory where blocks.csv, txns.jsonl and hot_keys.csv are written"
    )]
    output_dir: String,

    #[clap(
        long,
        num_args = 1..,
        value_delimiter = ' ',
        default_values_t = [4, 8],
        help = "List of space-separated concurrency levels to measure Block-STM and to compute \
                oracle schedules for. Sequential execution is always measured."
    )]
    concurrency_levels: Vec<usize>,

    #[clap(
        long,
        default_value_t = 5,
        help = "Number of times to execute each block (after a warm-up run). Median is reported"
    )]
    num_repeats: usize,

    #[clap(
        long,
        default_value_t = false,
        help = "If set, only read/write sets and DAGs are computed (weights are in gas units)"
    )]
    skip_timing: bool,
}

impl AnalyzeCommand {
    pub async fn analyze(self) -> anyhow::Result<()> {
        init_logger_and_metrics(self.log_level);

        let txn_blocks_bytes = fs::read(PathBuf::from(&self.transactions_file)).await?;
        let txn_blocks: Vec<TransactionBlock> = bcs::from_bytes(&txn_blocks_bytes)
            .map_err(|err| anyhow!("Error when deserializing blocks of transactions: {:?}", err))?;

        let inputs_bytes = fs::read(PathBuf::from(&self.inputs_file)).await?;
        let inputs: Vec<ReadSet> = bcs::from_bytes(&inputs_bytes)
            .map_err(|err| anyhow!("Error when deserializing inputs: {:?}", err))?;

        set_layout_caches(true);
        let config = AnalysisConfig {
            concurrency_levels: self.concurrency_levels,
            num_repeats: self.num_repeats,
            skip_timing: self.skip_timing,
        };
        let output_dir = PathBuf::from(self.output_dir);
        tokio::task::spawn_blocking(move || analyze(txn_blocks, inputs, &config, &output_dir))
            .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_tool() {
        use clap::CommandFactory;
        AnalyzeCommand::command().debug_assert();
    }
}
