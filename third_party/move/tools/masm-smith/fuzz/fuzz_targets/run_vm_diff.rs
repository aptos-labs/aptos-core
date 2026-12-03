// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Fuzz target: runs each test on V1 and on MonoMove and reports where they disagree (see
//! [`mono_oracle`]).
//!
//! Accepts encoded tests (mutated as in `run_vm_mutate`) and transactional Move or assembly
//! source. The oracle strips literal `--heap-size` and `--perturb` run flags before choosing its
//! configurations. To replay a perturbed finding, use the saved source and the recorded
//! environment settings, such as `MASM_SMITH_DIFF_PERTURB=layout=7`.
//!
//! Run with `-max_len` above the default 4096: encoded tests reach several KiB.
//!
//! To sweep a corpus after a campaign, replay it once in the sweep mode, which skips V1 and runs
//! MonoMove under several perturbed configurations per input:
//!
//! ```sh
//! MASM_SMITH_DIFF_SWEEP=8 MASM_SMITH_DIFF_FINDINGS=<dir> MASM_SMITH_STATS=<file> \
//!     cargo fuzz run run_vm_diff <corpus dir> -- -runs=0 -max_len=65536
//! ```
//!
//! The sweep runs v2 unmetered and skips V1, so V1's gas limit cannot bound a task. A libFuzzer
//! `-timeout` stops the entire process. To cover the remaining inputs, set the timed-out input
//! aside and restart, or sweep separate corpus directories in separate processes.

#![no_main]

// The `mono_allowlist` test reads the fields this target does not.
#[allow(dead_code)]
#[path = "common/mono_allowlist.rs"]
mod mono_allowlist;
#[path = "common/mono_oracle.rs"]
mod mono_oracle;
#[path = "common/mono_perturb.rs"]
mod mono_perturb;
#[path = "common/mutation.rs"]
mod mutation;
#[path = "common/state_feedback.rs"]
mod state_feedback;
#[path = "common/stats.rs"]
mod stats;
// Shared with the single-VM targets, which use the parts this target does not.
#[allow(dead_code)]
#[path = "common/vm_oracle.rs"]
mod vm_oracle;

use libfuzzer_sys::{fuzz_crossover, fuzz_mutator, fuzz_target};

fuzz_target!(init: mono_oracle::init(), |data: &[u8]| {
    if let Some(text) = source_text(data) {
        mono_oracle::run_source(text, source_extension(text));
        return;
    }
    let Some(test) = mutation::test_from_input(data, &mono_oracle::GEN_CONFIG) else {
        return;
    };
    mono_oracle::run_test(&test);
});

fuzz_mutator!(|data: &mut [u8], size: usize, max_size: usize, seed: u32| {
    mutation::mutate_input(data, size, max_size, seed, &mono_oracle::GEN_CONFIG)
});

fuzz_crossover!(|data1: &[u8], data2: &[u8], out: &mut [u8], seed: u32| {
    mutation::crossover_inputs(data1, data2, out, seed, &mono_oracle::GEN_CONFIG)
});

/// `data` as a transactional test source, if it is one.
fn source_text(data: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(data).ok()?;
    let directive = text.lines().any(|line| line.starts_with("//#"));
    (text.starts_with("//") && directive).then_some(text)
}

/// The file extension of the source `text`: Move declares modules and scripts with braces,
/// assembly without.
fn source_extension(text: &str) -> &'static str {
    let declares_with_brace = text.lines().map(str::trim).any(|line| {
        (line.starts_with("module ") || line.starts_with("script")) && line.ends_with('{')
    });
    if declares_with_brace {
        "move"
    } else {
        "masm"
    }
}
