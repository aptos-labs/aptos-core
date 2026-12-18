// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Captures per-transaction read/write sets of past blocks (with Block-STM conflict semantics),
//! measures Block-STM execution times, and compares them against oracle schedules computed from
//! the true dependency DAG.

use crate::{
    dag::{Dag, SchedulePolicy, TxnAccesses},
    execution::{execute_workload, local_config},
    state_view::ReadSet,
    workload::Workload,
};
use anyhow::{anyhow, bail};
use aptos_block_executor::{set_read_write_summary_sink, types::InputOutputKey, types::ReadWriteSummary};
use aptos_types::{
    access_path::Path,
    fee_statement::FeeStatement,
    state_store::state_key::{inner::StateKeyInner, StateKey},
    transaction::{Transaction, TransactionBlock, TransactionExecutableRef, TransactionOutput},
};
use aptos_vm::aptos_vm::AptosVMBlockExecutor;
use move_core_types::language_storage::StructTag;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufWriter, Write},
    path::Path as FsPath,
    sync::Arc,
    time::Instant,
};

/// Per-transaction summary captured from the block executor.
struct CapturedSummary {
    fee_statement: FeeStatement,
    reads: Vec<String>,
    writes: Vec<String>,
    num_module_reads: usize,
}

pub struct AnalysisConfig {
    pub concurrency_levels: Vec<usize>,
    pub num_repeats: usize,
    pub skip_timing: bool,
}

/// Interns key strings into indices, shared across blocks so that hot-key statistics can be
/// aggregated.
#[derive(Default)]
struct KeyInterner {
    indices: HashMap<String, usize>,
    keys: Vec<String>,
}

impl KeyInterner {
    fn intern(&mut self, key: &str) -> usize {
        if let Some(idx) = self.indices.get(key) {
            return *idx;
        }
        let idx = self.keys.len();
        self.keys.push(key.to_string());
        self.indices.insert(key.to_string(), idx);
        idx
    }
}

#[derive(Default)]
struct HotKeyStats {
    /// Number of (reader, key) pairs where the key caused a read-after-write dependency.
    conflicts: usize,
    /// Number of blocks where the key caused at least one dependency.
    blocks: usize,
}

#[derive(Default)]
struct Totals {
    seq_us: f64,
    blockstm_us: Vec<f64>,
    lower_bound_us: Vec<f64>,
    list_preset_us: Vec<f64>,
    list_cp_us: Vec<f64>,
    critical_path_us: f64,
    num_txns: usize,
    num_txns_with_deps: usize,
}

pub fn analyze(
    txn_blocks: Vec<TransactionBlock>,
    inputs: Vec<ReadSet>,
    config: &AnalysisConfig,
    output_dir: &FsPath,
) -> anyhow::Result<()> {
    if txn_blocks.len() != inputs.len() {
        bail!(
            "Number of transaction blocks ({}) does not match the number of inputs ({})",
            txn_blocks.len(),
            inputs.len()
        );
    }
    std::fs::create_dir_all(output_dir)?;
    let mut blocks_csv = BufWriter::new(File::create(output_dir.join("blocks.csv"))?);
    let mut txns_jsonl = BufWriter::new(File::create(output_dir.join("txns.jsonl"))?);

    let levels = &config.concurrency_levels;
    let mut header = vec![
        "block",
        "begin_version",
        "num_txns",
        "num_user_txns",
        "module_publishes",
        "txns_with_deps",
        "num_edges",
        "longest_chain_len",
        "seq_us",
        "critical_path_us",
    ]
    .into_iter()
    .map(String::from)
    .collect::<Vec<_>>();
    for c in levels {
        header.push(format!("blockstm_{c}_us"));
        header.push(format!("lower_bound_{c}_us"));
        header.push(format!("list_preset_{c}_us"));
        header.push(format!("list_cp_{c}_us"));
    }
    writeln!(blocks_csv, "{}", header.join(","))?;

    let capture_executor = AptosVMBlockExecutor::new_with_local_config(local_config(1));
    let timing_executors = if config.skip_timing {
        vec![]
    } else {
        std::iter::once(1)
            .chain(levels.iter().copied())
            .map(|c| {
                (
                    c,
                    AptosVMBlockExecutor::new_with_local_config(local_config(c)),
                )
            })
            .collect::<Vec<_>>()
    };

    let mut interner = KeyInterner::default();
    let mut hot_keys: HashMap<usize, HotKeyStats> = HashMap::new();
    let mut totals = Totals {
        blockstm_us: vec![0.0; levels.len()],
        lower_bound_us: vec![0.0; levels.len()],
        list_preset_us: vec![0.0; levels.len()],
        list_cp_us: vec![0.0; levels.len()],
        ..Totals::default()
    };

    let num_blocks = txn_blocks.len();
    for (block_idx, (txn_block, inputs)) in txn_blocks.into_iter().zip(inputs).enumerate() {
        let start_time = Instant::now();
        let begin_version = txn_block.begin_version;
        let txn_metadata = txn_block
            .transactions
            .iter()
            .map(transaction_metadata)
            .collect::<Vec<_>>();
        let num_user_txns = txn_block
            .transactions
            .iter()
            .filter(|t| matches!(t, Transaction::UserTransaction(_)))
            .count();
        let workload = Workload::from(txn_block);

        // 1. Capture read/write summaries with sequential execution.
        let (outputs, summaries) = capture_summaries(&capture_executor, &workload, &inputs)?;
        if summaries.len() != outputs.len() || outputs.len() != txn_metadata.len() {
            bail!(
                "Block {block_idx}: got {} transactions, {} outputs and {} read/write summaries",
                txn_metadata.len(),
                outputs.len(),
                summaries.len()
            );
        }

        // 2. Measure execution times.
        let mut times = HashMap::new();
        for (c, executor) in &timing_executors {
            times.insert(*c, median_time_us(executor, &workload, &inputs, config.num_repeats));
        }
        // Without timing, weights are in gas units instead of microseconds.
        let seq_us = times.get(&1).copied();

        // 3. Build the DAG, with weights proportional to execution + IO gas.
        let gas = summaries
            .iter()
            .map(|s| {
                (s.fee_statement.execution_gas_used() + s.fee_statement.io_gas_used()) as f64
            })
            .collect::<Vec<_>>();
        let total_gas: f64 = gas.iter().sum();
        let weight_scale = match seq_us {
            Some(seq_us) if total_gas > 0.0 => seq_us / total_gas,
            _ => 1.0,
        };
        let accesses = summaries
            .iter()
            .zip(&outputs)
            .zip(&gas)
            .map(|((s, output), g)| TxnAccesses {
                reads: s.reads.iter().map(|k| interner.intern(k)).collect(),
                writes: s.writes.iter().map(|k| interner.intern(k)).collect(),
                is_barrier: publishes_modules(output),
                weight: if total_gas > 0.0 {
                    g * weight_scale
                } else {
                    seq_us.unwrap_or(1.0) / summaries.len() as f64
                },
            })
            .collect::<Vec<_>>();
        let dag = Dag::build(&accesses);
        for (key, count) in &dag.key_conflicts {
            let stats = hot_keys.entry(*key).or_default();
            stats.conflicts += count;
            stats.blocks += 1;
        }

        // 4. Write per-transaction records.
        for (idx, ((meta, summary), output)) in txn_metadata
            .into_iter()
            .zip(&summaries)
            .zip(&outputs)
            .enumerate()
        {
            let mut record = meta;
            let fee = &summary.fee_statement;
            let deps = dag.deps[idx]
                .iter()
                .map(|d| {
                    json!({
                        "idx": d.txn_idx,
                        "key": d.key.map(|k| interner.keys[k].clone()),
                    })
                })
                .collect::<Vec<_>>();
            let output_writes = output
                .write_set()
                .write_op_iter()
                .map(|(k, _)| state_key_to_string(k))
                .collect::<Vec<_>>();
            let fields = json!({
                "block": block_idx,
                "idx": idx,
                "version": begin_version + idx as u64,
                "status": format!("{:?}", output.status()),
                "gas_used": fee.gas_used(),
                "execution_gas": fee.execution_gas_used(),
                "io_gas": fee.io_gas_used(),
                "storage_fee": fee.storage_fee_used(),
                "reads": summary.reads,
                "num_module_reads": summary.num_module_reads,
                "writes": summary.writes,
                "output_writes": output_writes,
                "publishes_modules": accesses[idx].is_barrier,
                "deps": deps,
            });
            if let (Value::Object(record), Value::Object(fields)) = (&mut record, fields) {
                record.extend(fields);
            }
            writeln!(txns_jsonl, "{}", record)?;
        }

        // 5. Per-block statistics.
        let critical_path = dag.critical_path();
        let mut row = vec![
            block_idx.to_string(),
            begin_version.to_string(),
            dag.num_txns().to_string(),
            num_user_txns.to_string(),
            accesses.iter().filter(|a| a.is_barrier).count().to_string(),
            dag.num_txns_with_deps().to_string(),
            dag.num_edges().to_string(),
            dag.longest_chain_len().to_string(),
            seq_us.map_or_else(String::new, |t| format!("{t:.0}")),
            format!("{critical_path:.0}"),
        ];
        for (i, c) in levels.iter().enumerate() {
            let blockstm = times.get(c).copied();
            let lower_bound = dag.lower_bound(*c);
            let list_preset = dag.list_schedule(*c, SchedulePolicy::PresetOrder);
            let list_cp = dag.list_schedule(*c, SchedulePolicy::CriticalPathFirst);
            row.push(blockstm.map_or_else(String::new, |t| format!("{t:.0}")));
            row.push(format!("{lower_bound:.0}"));
            row.push(format!("{list_preset:.0}"));
            row.push(format!("{list_cp:.0}"));

            totals.blockstm_us[i] += blockstm.unwrap_or(0.0);
            totals.lower_bound_us[i] += lower_bound;
            totals.list_preset_us[i] += list_preset;
            totals.list_cp_us[i] += list_cp;
        }
        writeln!(blocks_csv, "{}", row.join(","))?;
        totals.seq_us += seq_us.unwrap_or(0.0);
        totals.critical_path_us += critical_path;
        totals.num_txns += dag.num_txns();
        totals.num_txns_with_deps += dag.num_txns_with_deps();

        println!(
            "Analyzed block {}/{} ({} txns, {} with dependencies, longest chain {}) in {}ms",
            block_idx + 1,
            num_blocks,
            dag.num_txns(),
            dag.num_txns_with_deps(),
            dag.longest_chain_len(),
            start_time.elapsed().as_millis()
        );
    }
    blocks_csv.flush()?;
    txns_jsonl.flush()?;

    write_hot_keys(&output_dir.join("hot_keys.csv"), &interner, &hot_keys)?;
    print_summary(config, &totals);
    Ok(())
}

/// Executes the block sequentially, capturing per-transaction read/write summaries.
fn capture_summaries(
    executor: &AptosVMBlockExecutor,
    workload: &Workload,
    inputs: &ReadSet,
) -> anyhow::Result<(Vec<TransactionOutput>, Vec<CapturedSummary>)> {
    let captured: Arc<Mutex<Vec<anyhow::Result<CapturedSummary>>>> =
        Arc::new(Mutex::new(Vec::new()));
    set_read_write_summary_sink(Some(Arc::new({
        let captured = captured.clone();
        move |fee_statement, summary| {
            let result = summary
                .downcast_ref::<ReadWriteSummary<StateKey, StructTag>>()
                .map(|summary| summarize(fee_statement, summary))
                .ok_or_else(|| anyhow!("Unexpected read/write summary type"));
            captured.lock().push(result);
        }
    })));
    let outputs = execute_workload(executor, workload, inputs);
    set_read_write_summary_sink(None);

    let summaries = std::mem::take(&mut *captured.lock())
        .into_iter()
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok((outputs, summaries))
}

fn summarize(
    fee_statement: &FeeStatement,
    summary: &ReadWriteSummary<StateKey, StructTag>,
) -> CapturedSummary {
    let mut num_module_reads = 0;
    let mut reads = Vec::with_capacity(summary.reads.len());
    for key in &summary.reads {
        // Module reads only conflict with module publishing, which is modeled as a barrier.
        if let InputOutputKey::Resource(state_key) = key {
            if is_module(state_key) {
                num_module_reads += 1;
                continue;
            }
        }
        reads.push(io_key_to_string(key));
    }
    let mut writes = summary
        .writes
        .iter()
        .map(io_key_to_string)
        .collect::<Vec<_>>();
    reads.sort();
    writes.sort();
    CapturedSummary {
        fee_statement: fee_statement.clone(),
        reads,
        writes,
        num_module_reads,
    }
}

fn median_time_us(
    executor: &AptosVMBlockExecutor,
    workload: &Workload,
    inputs: &ReadSet,
    num_repeats: usize,
) -> f64 {
    // Warm-up run, so that caches (e.g., modules) are populated.
    execute_workload(executor, workload, inputs);
    let mut times = (0..num_repeats.max(1))
        .map(|_| {
            let start = Instant::now();
            execute_workload(executor, workload, inputs);
            start.elapsed().as_micros() as f64
        })
        .collect::<Vec<_>>();
    times.sort_by(f64::total_cmp);
    times[times.len() / 2]
}

fn is_module(state_key: &StateKey) -> bool {
    match state_key.inner() {
        StateKeyInner::AccessPath(ap) => matches!(ap.get_path(), Path::Code(_)),
        StateKeyInner::TableItem { .. }
        | StateKeyInner::Raw(_)
        | StateKeyInner::TradingNative(_) => false,
    }
}

fn publishes_modules(output: &TransactionOutput) -> bool {
    output
        .write_set()
        .write_op_iter()
        .any(|(k, _)| is_module(k))
}

/// Human-readable, stable (across blocks) representation of a state key.
pub(crate) fn state_key_to_string(state_key: &StateKey) -> String {
    match state_key.inner() {
        StateKeyInner::AccessPath(ap) => match ap.get_path() {
            Path::Code(module_id) => format!("code:{}", module_id.short_str_lossless()),
            Path::Resource(tag) => format!(
                "res:{}:{}",
                ap.address.to_hex_literal(),
                tag.to_canonical_string()
            ),
            Path::ResourceGroup(tag) => format!(
                "group:{}:{}",
                ap.address.to_hex_literal(),
                tag.to_canonical_string()
            ),
        },
        StateKeyInner::TableItem { handle, key } => {
            format!("table:{}:{}", handle.0.to_hex_literal(), hex::encode(key))
        },
        StateKeyInner::Raw(bytes) => format!("raw:{}", hex::encode(bytes)),
        StateKeyInner::TradingNative(key) => format!("trading:{:?}", key),
    }
}

fn io_key_to_string(key: &InputOutputKey<StateKey, StructTag>) -> String {
    match key {
        InputOutputKey::Resource(state_key) => state_key_to_string(state_key),
        InputOutputKey::Group(state_key, tag) => format!(
            "{}/{}",
            state_key_to_string(state_key),
            tag.to_canonical_string()
        ),
        // Delayed field identifiers are only meaningful within a block.
        InputOutputKey::DelayedField(id) => format!("delayed_field:{}", id.as_u64()),
    }
}

/// Extracts features of a transaction that are known before execution.
fn transaction_metadata(txn: &Transaction) -> Value {
    let mut meta = json!({ "kind": txn.type_name() });
    if let Transaction::UserTransaction(signed_txn) = txn {
        meta["sender"] = json!(signed_txn.sender().to_hex_literal());
        meta["fee_payer"] = json!(signed_txn
            .authenticator_ref()
            .fee_payer_address()
            .map(|a| a.to_hex_literal()));
        meta["multisig_address"] = json!(signed_txn.multisig_address().map(|a| a.to_hex_literal()));
        match signed_txn.executable_ref() {
            Ok(TransactionExecutableRef::EntryFunction(entry_function)) => {
                meta["entry_function"] = json!(format!(
                    "{}::{}",
                    entry_function.module().short_str_lossless(),
                    entry_function.function()
                ));
                meta["ty_args"] = json!(entry_function
                    .ty_args()
                    .iter()
                    .map(|t| t.to_canonical_string())
                    .collect::<Vec<_>>());
                meta["args"] = json!(entry_function
                    .args()
                    .iter()
                    .map(hex::encode)
                    .collect::<Vec<_>>());
            },
            Ok(TransactionExecutableRef::Script(_)) => {
                meta["entry_function"] = json!("<script>");
            },
            Ok(TransactionExecutableRef::Empty) => {
                meta["entry_function"] = json!("<empty>");
            },
            Ok(TransactionExecutableRef::Encrypted) => {
                meta["entry_function"] = json!("<encrypted>");
            },
            Err(_) => {
                meta["entry_function"] = json!("<unknown>");
            },
        }
    }
    meta
}

fn write_hot_keys(
    path: &FsPath,
    interner: &KeyInterner,
    hot_keys: &HashMap<usize, HotKeyStats>,
) -> anyhow::Result<()> {
    let mut sorted = hot_keys.iter().collect::<Vec<_>>();
    sorted.sort_by(|a, b| b.1.conflicts.cmp(&a.1.conflicts));
    let mut file = BufWriter::new(File::create(path)?);
    writeln!(file, "key,conflicts,blocks")?;
    for (key, stats) in &sorted {
        writeln!(
            file,
            "\"{}\",{},{}",
            interner.keys[**key], stats.conflicts, stats.blocks
        )?;
    }
    file.flush()?;

    println!("\nTop keys causing read-after-write dependencies (conflicts, blocks):");
    for (key, stats) in sorted.iter().take(15) {
        println!(
            "  {:>8} {:>6}  {}",
            stats.conflicts, stats.blocks, interner.keys[**key]
        );
    }
    Ok(())
}

fn print_summary(config: &AnalysisConfig, totals: &Totals) {
    println!(
        "\n{} txns, {:.1}% with at least one dependency",
        totals.num_txns,
        100.0 * totals.num_txns_with_deps as f64 / totals.num_txns.max(1) as f64
    );
    if config.skip_timing {
        println!("Timing skipped: DAG weights are in gas units.");
        return;
    }
    println!(
        "Sequential: {:.0}us, critical path: {:.0}us (max possible speedup {:.1}x)",
        totals.seq_us,
        totals.critical_path_us,
        totals.seq_us / totals.critical_path_us.max(1.0)
    );
    println!(
        "threads, blockstm (us), lower bound (us), oracle preset order (us), oracle critical path \
         first (us), blockstm / oracle preset order"
    );
    for (i, c) in config.concurrency_levels.iter().enumerate() {
        println!(
            "{c}, {:.0}, {:.0}, {:.0}, {:.0}, {:.2}",
            totals.blockstm_us[i],
            totals.lower_bound_us[i],
            totals.list_preset_us[i],
            totals.list_cp_us[i],
            totals.blockstm_us[i] / totals.list_preset_us[i].max(1.0)
        );
    }
}
