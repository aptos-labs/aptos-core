// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Compares V1 with MonoMove (v2), and perturbed v2 runs with the normal v2 run. Reports
//! unexpected differences subject to [`ALLOWED_DIVERGENCES`].
//!
//! Two comparisons, task by task:
//!   - **cross-vm:** V1 and v2 must agree on success or failure, return values, resource writes,
//!     and error details. Gas and GC counts are not compared.
//!   - **perturbed** compares v2's normal run with runs using a small heap, a perturbation spec,
//!     or both. Drawn heaps are at most 16 KiB. Specs can poison frames or heap bytes, randomize
//!     slot layout, force GC, skip specializer passes, or add object guards. [`compare_perturbed`]
//!     defines which fields must agree.
//!
//! A comparison stops early where the runs may legitimately part ways: one side runs out of a
//! resource (for the perturbed arm, one its configuration can move), v2 lacks a feature listed in
//! [`KNOWN_GAPS`] (for the perturbed arm, any feature gap only the perturbed run reports under a
//! configuration that skips a pass), or the difference is allowed. An invariant-violation status,
//! or v2 running out of memory where V1 succeeds, is always a finding.
//!
//! An item of a configuration is a small heap, one perturbation, or one skipped pass (see
//! [`Perturbation::single_items`]). If a run with several items produces a finding, the oracle
//! tries each item alone until one produces a finding at the same task. It reports that finding
//! even if the signature differs. If none matches, it reports the original finding.
//!
//! The configuration flags in an input (`--heap-size`, `--perturb`) are stripped before any run,
//! so every run starts from the default configuration and the oracle alone chooses the perturbed
//! ones. Each input's configuration is drawn from the hash of its text without those flags, with
//! seven kinds of equal weight: a small heap (with `heap-guard` half of the time), `gc`,
//! `poison=<seed>`, `layout=<seed>`, `skip=<pass>`, `heap=<seed>` (with `heap-dead` and with
//! `heap-guard` each half of the time), or the combination
//! `poison=<seed>,layout=<seed>,gc,heap=<seed>,heap-dead,heap-guard`.
//!
//! Environment:
//!   - `MASM_SMITH_DIFF_FINDINGS=<dir>` saves up to [`SAMPLES_PER_SIGNATURE`] findings per
//!     signature and continues fuzzing. Without it, a finding panics. For perturbed findings,
//!     the saved source includes run flags for MonoMove's transactional runner. This target strips
//!     those flags, so replay with the environment settings in the finding's record, such as
//!     `MASM_SMITH_DIFF_PERTURB=layout=7`.
//!   - `MASM_SMITH_DIFF_EXPECT=<signature>`: panic on that signature only, for test-case
//!     reduction.
//!   - `MASM_SMITH_DIFF_PERTURB_RUNS=<n>` compares up to `n` distinct configurations against one
//!     normal run. The default is 1. Zero disables perturbed runs.
//!   - `MASM_SMITH_DIFF_HEAP_SIZE=<bytes>` fixes the perturbed heap size for all inputs, up to the
//!     normal run's 4 MiB default.
//!   - `MASM_SMITH_DIFF_PERTURB=<spec>` fixes the perturbation spec for all inputs. Setting both
//!     a heap size and a spec applies them together. With either setting, `MASM_SMITH_DIFF_PERTURB_RUNS`
//!     must be unset or 1.
//!   - `MASM_SMITH_DIFF_SWEEP=<k>` skips V1 and compares normal v2 with `k` configurations.
//!     Each seeds `poison`, `layout`, and `heap` separately and skips one pass. The passes cycle
//!     from a hash-selected starting point. Any eight consecutive configurations cover all
//!     combinations of `gc`, `heap-dead`, and `heap-guard`. The sweep also reports invariant
//!     violations in normal v2. Leave `MASM_SMITH_DIFF_PERTURB_RUNS`, `MASM_SMITH_DIFF_HEAP_SIZE`,
//!     and `MASM_SMITH_DIFF_PERTURB` unset.
//!   - `MASM_SMITH_STATS=<file>`: append one JSON record per input, with each run's time.
//!
//! The normal run requires an unset or empty `MONO_PERTURB`. When debug assertions are disabled
//! or `UPDATE_BASELINE`, `UPBL`, or `UB` requests a baseline update, the harness ignores explicit
//! `--perturb` specs. In that case the oracle draws only small heaps, announces the restriction
//! for drawn configurations, and rejects `MASM_SMITH_DIFF_PERTURB` and `MASM_SMITH_DIFF_SWEEP`.

use crate::{
    mono_allowlist::{AllowedDivergence, ALLOWED_DIVERGENCES},
    mono_perturb::{
        self, Arm, Cut, Perturbation, Settings, SingleItems, TaskEnd, HEAP_SIZE_VAR, PERTURB_VAR,
        RUNS_VAR, SWEEP_VAR,
    },
    state_feedback, stats,
    vm_oracle::{self, GAS_BUDGET, INVARIANT_STATUS_NAMES, PRIMARY},
};
use masm_smith::{Config, MasmTest};
use mono_move_core::PerturbConfig;
use mono_move_testsuite::perturb::{self, MONO_PERTURB};
use move_transactional_test_runner::vm_test_harness;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fmt,
    path::PathBuf,
    sync::LazyLock,
    time::{Duration, Instant},
};

/// Generator config: `vm_oracle`'s, without the operations v2 does not support.
pub static GEN_CONFIG: LazyLock<Config> = LazyLock::new(|| Config {
    enable_function_value_ops: false,
    enable_type_name_get: false,
    ..vm_oracle::GEN_CONFIG.clone()
});

const CROSS_VM: &str = "cross-vm";
/// Signature label for invariant violations found in the sweep's unperturbed v2 run.
const V2_ONLY: &str = "v2";

/// Statuses for which v2 reports its own message and no sub-status, since it cannot reconstruct
/// V1's.
const MONO_MESSAGE_STATUSES: [&str; 4] = [
    "STRUCT_VARIANT_MISMATCH",
    "FUNCTION_RESOLUTION_FAILURE",
    "CODE_DESERIALIZATION_ERROR",
    "VALUE_SERIALIZATION_ERROR",
];

/// Statuses of a resource running out.
const EXHAUSTION_STATUSES: [&str; 4] = [
    "OUT_OF_GAS",
    "EXECUTION_STACK_OVERFLOW",
    "CALL_STACK_OVERFLOW",
    "MEMORY_LIMIT_EXCEEDED",
];

/// Prefixes of the error messages v2 reports for a feature it lacks.
const GAP_PREFIXES: [&str; 3] = [
    "unsupported by MonoVM: ",
    "the MonoVM transactional session cannot ",
    "the MonoVM adapter runs unmetered",
];

/// Prefixes of the v2 feature gaps that stop the comparison without a finding.
const KNOWN_GAPS: [&str; 6] = [
    "unsupported by MonoVM: function values are not yet supported",
    "unsupported by MonoVM: reference parameters",
    "unsupported by MonoVM: generic function not instantiated",
    "unsupported by MonoVM: not all types are concrete",
    // Text inputs may still call it.
    "unsupported by MonoVM: Function 0x1::type_name::get is a native and cannot be loaded as code",
    // Only text inputs carry their own gas budgets.
    "the MonoVM adapter runs unmetered",
];

/// Longest status message or error line kept in a signature.
const MAX_KEY_LEN: usize = 120;

/// Findings recorded per signature. A signature can cover distinct bugs, such as two wrong
/// return values.
const SAMPLES_PER_SIGNATURE: usize = 4;

static FINDINGS_DIR: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
    let dir = PathBuf::from(std::env::var_os("MASM_SMITH_DIFF_FINDINGS")?);
    std::fs::create_dir_all(&dir).expect("create the findings directory");
    Some(dir)
});

static EXPECTED_SIGNATURE: LazyLock<Option<String>> =
    LazyLock::new(|| std::env::var("MASM_SMITH_DIFF_EXPECT").ok());

/// The perturbed arm the environment selects. Exits the process with a message on unusable
/// settings.
static ARM: LazyLock<Arm> = LazyLock::new(|| {
    let settings = Settings {
        heap_size: vm_oracle::env_parse(HEAP_SIZE_VAR),
        perturb: std::env::var(PERTURB_VAR).ok(),
        runs: vm_oracle::env_parse(RUNS_VAR),
        sweep: vm_oracle::env_parse(SWEEP_VAR),
        mono_perturb: std::env::var_os(MONO_PERTURB)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_string_lossy().into_owned()),
    };
    match Arm::from_settings(&settings, cannot_perturb) {
        Ok((arm, note)) => {
            if let Some(note) = note {
                eprintln!("mono_oracle: {note}");
            }
            arm
        },
        Err(message) => {
            eprintln!("mono_oracle: {message}");
            std::process::exit(1)
        },
    }
});

/// Checks the environment's settings, before the first input.
pub fn init() {
    LazyLock::force(&ARM);
}

/// Why MonoMove's transactional harness would ignore an explicit `--perturb` in this process, if
/// it would. Asks the harness itself, under the environment the runners see.
fn cannot_perturb() -> Option<String> {
    if !PerturbConfig::AVAILABLE {
        return Some(
            "this binary is built without debug assertions, where MonoMove has no perturbations"
                .to_owned(),
        );
    }
    LazyLock::force(&PRIMARY);
    match perturb::resolve(Some("gc")) {
        Ok(config) if config.gc_before_alloc() => None,
        Ok(_) => Some(
            "MonoMove's transactional harness ignores --perturb in this process (it does while a \
             baseline update is requested: unset UPDATE_BASELINE, UPBL and UB)"
                .to_owned(),
        ),
        Err(err) => Some(format!("MonoMove's transactional harness refuses: {err:#}")),
    }
}

/// Runs a generated test on both VMs and reports any finding.
pub fn run_test(test: &MasmTest) {
    // The runners re-assemble the text, so binary-level recipes cannot be applied here.
    if test.post_process.is_some() {
        return;
    }
    let text = test.render();
    if text.trim().is_empty() {
        return;
    }
    run(&text, "masm", true);
}

/// Runs the transactional test source `text`, whose file extension is `extension`, on both VMs
/// and reports any finding. A source V1's runner rejects is skipped: text inputs need not be
/// well-formed.
pub fn run_source(text: &str, extension: &str) {
    run(text, extension, false);
}

/// Strips input configuration flags before selecting runs. A sweep compares v2 runs only.
/// Otherwise V1 supplies the reference, and a V1 runner error is a finding only for generated tests.
fn run(text: &str, extension: &str, generated: bool) {
    let text = &mono_perturb::source_without_config_flags(text);
    let perturbations = ARM.perturbations(vm_oracle::text_hash("perturb", text));
    if let Arm::Sweep(_) = &*ARM {
        sweep(text, extension, generated, perturbations);
        return;
    }
    let (v1_result, v1_elapsed) =
        timed(|| run_on(Vm::V1, &vm_oracle::with_gas_budget(text), extension));
    let v1_output = match v1_result {
        Ok(output) => output,
        Err(err) if generated => {
            panic!("mono_oracle: the V1 runner returned an error: {err}\n--full--\n{text}")
        },
        Err(_) => return,
    };
    let mut v1_tasks = parse_tasks(&v1_output);
    drop_unchanged_writes(&mut v1_tasks);
    let v1_out_of_gas = v1_tasks
        .iter()
        .position(|task| task.vm_status() == Some("OUT_OF_GAS"));
    // Unmetered, v2 need not stop where V1 ran out of gas.
    let v2_text = match v1_out_of_gas {
        Some(index) => {
            let first_line = v1_tasks[index]
                .first_line
                .expect("task headers name their lines");
            text.lines()
                .take(first_line.saturating_sub(1))
                .map(|line| format!("{line}\n"))
                .collect()
        },
        None => text.to_owned(),
    };
    let (v2_output, v2_elapsed) = timed(|| run_v2(&v2_text, extension));
    let v2_tasks = parse_tasks(&v2_output);
    let perturbed = run_perturbed(perturbations, &v2_text, extension, &v2_tasks);
    state_feedback::record("v1", &v1_output);
    state_feedback::record("v2", &v2_output);

    let cross_vm = compare_cross_vm(&v1_tasks, &v2_tasks, v1_out_of_gas);
    write_stats(
        Checked::CrossVm {
            v1: &v1_tasks,
            comparison: &cross_vm,
            elapsed: v1_elapsed,
        },
        &v2_tasks,
        v2_elapsed,
        &perturbed,
    );
    if let End::Finding { task, signature } = &cross_vm.end {
        let detail = finding_detail(signature, *task, &[
            ("V1", &v1_tasks, &v1_output),
            ("v2", &v2_tasks, &v2_output),
        ]);
        report(signature, &detail, text, extension, None);
    }
    report_perturbed(&perturbed, (&v2_tasks, &v2_output), text, extension);
}

/// Runs `text` on v2 normally and under each of `perturbations`, with no V1 run, and reports any
/// finding. A v2 runner error is a finding only for a `generated` test.
fn sweep(text: &str, extension: &str, generated: bool, perturbations: Vec<Perturbation>) {
    let (v2_result, v2_elapsed) = timed(|| run_on(Vm::V2, text, extension));
    let v2_output = match v2_result {
        Ok(output) => output,
        Err(err) if generated => {
            panic!("mono_oracle: the v2 runner returned an error: {err}\n--full--\n{text}")
        },
        Err(_) => return,
    };
    let v2_tasks = parse_tasks(&v2_output);
    let invariant = check_invariant(&v2_tasks);
    // Reported before the perturbed runs, which a timeout or a runner panic can cut short.
    if let End::Finding { task, signature } = &invariant {
        let detail = finding_detail(signature, *task, &[("v2", &v2_tasks, &v2_output)]);
        report(signature, &detail, text, extension, None);
    }
    let perturbed = run_perturbed(perturbations, text, extension, &v2_tasks);
    state_feedback::record("v2", &v2_output);
    write_stats(
        Checked::Invariant(&invariant),
        &v2_tasks,
        v2_elapsed,
        &perturbed,
    );
    report_perturbed(&perturbed, (&v2_tasks, &v2_output), text, extension);
}

/// A run of v2 under a perturbed configuration, compared with the base run.
struct PerturbedRun {
    perturbation: Perturbation,
    /// The source as run: the base run's, with the configuration's flags on its run directives.
    text: String,
    output: String,
    tasks: Vec<Task>,
    comparison: Comparison,
    elapsed: Duration,
}

impl PerturbedRun {
    /// Runs `v2_text` under `perturbation` and compares the output with the base run's `base`
    /// tasks.
    fn new(perturbation: Perturbation, v2_text: &str, extension: &str, base: &[Task]) -> Self {
        let text = perturbation.apply(v2_text);
        let (output, elapsed) = timed(|| run_v2(&text, extension));
        let tasks = parse_tasks(&output);
        let comparison = compare_perturbed(base, &tasks, &perturbation);
        Self {
            perturbation,
            text,
            output,
            tasks,
            comparison,
            elapsed,
        }
    }

    /// The task and signature of the run's finding, if it is one.
    fn finding(&self) -> Option<(usize, &str)> {
        match &self.comparison.end {
            End::Finding { task, signature } => Some((*task, signature)),
            End::Agreed | End::Cut { .. } | End::Allowed { .. } => None,
        }
    }
}

/// One configuration of the perturbed arm.
struct PerturbedArm {
    run: PerturbedRun,
    /// After a finding with multiple items, the oracle tests individual items for a finding at
    /// the same task.
    search: Option<ItemSearch>,
}

/// The outcome and duration of the search for a single item that yields a finding at the same task.
struct ItemSearch {
    result: SingleItems<PerturbedRun>,
    elapsed: Duration,
}

impl PerturbedArm {
    /// Reports the first single-item finding at the original task, or the original run if none matched.
    fn reported(&self) -> &PerturbedRun {
        match self.search.as_ref().map(|search| &search.result) {
            Some(SingleItems::Reproduce(single)) => single,
            Some(SingleItems::FindOther(_) | SingleItems::FindNone) | None => &self.run,
        }
    }
}

/// Compares each perturbed run with `base`. For a finding under multiple items, tries each item
/// alone until one produces a finding at the same task.
fn run_perturbed(
    perturbations: Vec<Perturbation>,
    v2_text: &str,
    extension: &str,
    base: &[Task],
) -> Vec<PerturbedArm> {
    perturbations
        .into_iter()
        .map(|perturbation| {
            let run = PerturbedRun::new(perturbation, v2_text, extension, base);
            let feedback = if run.perturbation.is_small_heap_only() {
                "v2 small heap"
            } else {
                "v2 perturbed"
            };
            state_feedback::record(feedback, &run.output);
            let search = run
                .finding()
                .filter(|_| run.perturbation.item_count() > 1)
                .map(|(task, _)| {
                    let singles = run.perturbation.single_items().into_iter().map(|single| {
                        let single = PerturbedRun::new(single, v2_text, extension, base);
                        let task = single.finding().map(|(task, _)| task);
                        (single, task)
                    });
                    let (result, elapsed) = timed(|| mono_perturb::narrow(task, singles));
                    ItemSearch { result, elapsed }
                });
            PerturbedArm { run, search }
        })
        .collect()
}

/// Reports the findings of the perturbed arm, against the base run's tasks and output. `text` is
/// the input's source.
fn report_perturbed(
    perturbed: &[PerturbedArm],
    base: (&[Task], &str),
    text: &str,
    extension: &str,
) {
    for arm in perturbed {
        let reported = arm.reported();
        let Some((task, signature)) = reported.finding() else {
            continue;
        };
        let combination = &arm.run.perturbation;
        let heading = match arm.search.as_ref().map(|search| &search.result) {
            None => signature.to_owned(),
            Some(SingleItems::Reproduce(single)) => format!(
                "{signature}\nfound under {combination}; {} alone finds one at the same task",
                single.perturbation
            ),
            Some(SingleItems::FindNone) => {
                format!("{signature}\nfound under {combination}; no single item finds one alone")
            },
            Some(SingleItems::FindOther(other)) => {
                let (other_task, other_signature) =
                    other.finding().expect("the other item's run is a finding");
                format!(
                    "{signature}\nfound under {combination}; no single item finds one at task \
                     {task} alone, but {} alone finds {other_signature} at task {other_task}",
                    other.perturbation
                )
            },
        };
        let perturbation = &reported.perturbation;
        let detail = finding_detail(&heading, task, &[
            ("v2", base.0, base.1),
            (
                &format!("v2 with {perturbation} ({})", perturbation.env_setting()),
                &reported.tasks,
                &reported.output,
            ),
        ]);
        report(signature, &detail, text, extension, Some(&reported.text));
    }
}

/// Runs `action`, returning its result and how long it took.
fn timed<T>(action: impl FnOnce() -> T) -> (T, Duration) {
    let started = Instant::now();
    let result = action();
    (result, started.elapsed())
}

/// Runs `text` on v2 and returns the captured output, which is empty when the text has no task:
/// running out of gas in the first task leaves v2 nothing to run. Panics if the runner returns an
/// error.
fn run_v2(text: &str, extension: &str) -> String {
    if !text
        .lines()
        .any(|line| line.trim_start().starts_with("//#"))
    {
        return String::new();
    }
    run_on(Vm::V2, text, extension).unwrap_or_else(|err| {
        panic!("mono_oracle: the v2 runner returned an error: {err}\n--full--\n{text}")
    })
}

/// Formats the finding heading (including its signature), then each run's output for `task`,
/// followed by each run's full output.
fn finding_detail(heading: &str, task: usize, runs: &[(&str, &[Task], &str)]) -> String {
    let mut detail = heading.to_owned();
    for (name, tasks, _) in runs {
        let raw = tasks
            .get(task)
            .map_or("<missing>", |task| task.raw.as_str());
        detail.push_str(&format!("\n--{name}, task {task}--\n{raw}"));
    }
    for (name, _, output) in runs {
        detail.push_str(&format!("\n--{name}, output--\n{output}"));
    }
    detail
}

#[derive(Clone, Copy)]
enum Vm {
    V1,
    V2,
}

impl fmt::Display for Vm {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Vm::V1 => "V1",
            Vm::V2 => "v2",
        })
    }
}

/// Runs `text` on `vm` under the primary config and returns the captured output, or the
/// runner's error.
fn run_on(vm: Vm, text: &str, extension: &str) -> Result<String, String> {
    let (result, output) = vm_oracle::run_in_temp_file(text, extension, |source, baseline| {
        let config = PRIMARY.config.clone();
        match vm {
            Vm::V1 => vm_test_harness::run_test_with_config_and_baseline(config, source, baseline)
                .map_err(|err| err.to_string()),
            Vm::V2 => mono_move_testsuite::run_transactional_test(config, source, baseline)
                .map_err(|err| err.to_string()),
        }
    });
    result
        .map(|()| output.unwrap_or_else(|| panic!("mono_oracle: the {vm} runner wrote no output")))
}

/// One task's output.
struct Task {
    /// All of the task's lines, header included.
    raw: String,
    /// The header, without the gas budget `vm_oracle` adds and the flags that select a perturbed
    /// configuration.
    header: String,
    /// First line of the task's directive in the source, 1-based.
    first_line: Option<usize>,
    kind: &'static str,
    /// The first error the task reports.
    failure: Option<Failure>,
    /// Lines other than the header, gas used, the GC count and the failure: return values,
    /// resource writes and views.
    lines: Vec<String>,
    gc_count: Option<u64>,
}

impl Task {
    fn vm_status(&self) -> Option<&str> {
        match &self.failure {
            Some(Failure::Vm(error)) => Some(&error.major_status),
            Some(Failure::Gap(_) | Failure::Error(_)) | None => None,
        }
    }

    fn is_exhausted(&self) -> bool {
        self.vm_status()
            .is_some_and(|status| EXHAUSTION_STATUSES.contains(&status))
    }

    fn end(&self) -> TaskEnd<'_> {
        match &self.failure {
            None => TaskEnd::Ok,
            Some(Failure::Vm(error)) => TaskEnd::Status(&error.major_status),
            Some(Failure::Gap(message)) => TaskEnd::Gap(message),
            Some(Failure::Error(_)) => TaskEnd::Error,
        }
    }
}

enum Failure {
    Vm(VmError),
    /// A feature v2 lacks: the error message.
    Gap(String),
    /// Any other error: the error line.
    Error(String),
}

/// A `VMError` as the runners render it, without its execution state.
#[derive(Default)]
struct VmError {
    /// What failed, e.g. `Function execution failed with`.
    context: String,
    message: String,
    major_status: String,
    sub_status: String,
    location: String,
    indices: String,
    offsets: String,
}

/// Splits runner output into tasks.
fn parse_tasks(output: &str) -> Vec<Task> {
    let mut tasks: Vec<Task> = Vec::new();
    // The field of the error record being read, if inside one.
    let mut record_field: Option<&'static str> = None;
    for line in output.lines() {
        if line.starts_with("task ") {
            tasks.push(parse_header(line));
            record_field = None;
            continue;
        }
        let Some(task) = tasks.last_mut() else {
            continue;
        };
        task.raw.push('\n');
        task.raw.push_str(line);
        if let Some(field) = record_field {
            let Some(Failure::Vm(error)) = task.failure.as_mut() else {
                unreachable!("a record field is read only after its record starts");
            };
            record_field = read_record_line(error, field, line);
            continue;
        }
        if line.starts_with("gas used: ") {
            continue;
        }
        if let Some(count) = line.strip_prefix("gc count: ") {
            task.gc_count = Some(count.parse().expect("the GC count is a number"));
            continue;
        }
        let error = line.strip_prefix("Error: ");
        match error {
            Some(message) if task.failure.is_none() => {
                if let Some(context) = message.strip_suffix(" VMError: {") {
                    task.failure = Some(Failure::Vm(VmError {
                        context: context.to_owned(),
                        ..VmError::default()
                    }));
                    record_field = Some("");
                } else if GAP_PREFIXES
                    .iter()
                    .any(|prefix| message.starts_with(prefix))
                {
                    task.failure = Some(Failure::Gap(message.to_owned()));
                } else {
                    task.failure = Some(Failure::Error(message.to_owned()));
                }
            },
            Some(_) | None => task.lines.push(line.to_owned()),
        }
    }
    for task in &mut tasks {
        if let Some(Failure::Vm(error)) = task.failure.as_mut() {
            for value in [
                &mut error.message,
                &mut error.major_status,
                &mut error.sub_status,
                &mut error.location,
                &mut error.indices,
                &mut error.offsets,
            ] {
                if let Some(stripped) = value.strip_suffix(',') {
                    *value = stripped.to_owned();
                }
            }
        }
    }
    tasks
}

/// Removes the writes that store a resource's current bytes back, given every task's writes in
/// order. Tests start with no resources, so earlier tasks' writes determine each current value.
fn drop_unchanged_writes(tasks: &mut [Task]) {
    let mut current: BTreeMap<(String, String), String> = BTreeMap::new();
    for task in tasks {
        task.lines.retain(|line| {
            let Some(("modify", address, tag, value)) = parse_write(line) else {
                return true;
            };
            current
                .get(&(address.to_owned(), tag.to_owned()))
                .is_none_or(|existing| existing != value)
        });
        for line in &task.lines {
            let Some((kind, address, tag, value)) = parse_write(line) else {
                continue;
            };
            let key = (address.to_owned(), tag.to_owned());
            if kind == "delete" {
                current.remove(&key);
            } else {
                current.insert(key, value.to_owned());
            }
        }
    }
}

/// Splits `write <kind> <address> <struct tag> <hex value>` into its parts. A struct tag may
/// contain spaces; a deletion has an empty value.
fn parse_write(line: &str) -> Option<(&str, &str, &str, &str)> {
    let (kind, rest) = line.strip_prefix("write ")?.split_once(' ')?;
    let (address, rest) = rest.split_once(' ')?;
    let (tag, value) = rest.rsplit_once(' ')?;
    Some((kind, address, tag, value))
}

/// Parses `task <n> lines <first>-<last>: <command>`.
fn parse_header(line: &str) -> Task {
    let header = mono_perturb::header_without_config_flags(
        &line.replace(&format!(" --gas-budget {GAS_BUDGET}"), ""),
    );
    let first_line = line
        .split_once(" lines ")
        .and_then(|(_, range)| range.split('-').next())
        .and_then(|first| first.parse().ok());
    let command = header
        .split_once(": ")
        .map_or("", |(_, command)| command.trim());
    let kind = if command.starts_with("publish") {
        "publish"
    } else if command.starts_with("run") && command.contains(" [script") {
        "script"
    } else if command.starts_with("run") {
        "call"
    } else {
        "other"
    };
    Task {
        raw: line.to_owned(),
        header,
        first_line,
        kind,
        failure: None,
        lines: Vec::new(),
        gc_count: None,
    }
}

/// Adds one line of an error record to `error`, given the field the previous line was in (empty
/// for the record's first line), and returns the field the next line continues, or `None` once
/// the record ends. A message may span several lines.
fn read_record_line(error: &mut VmError, field: &'static str, line: &str) -> Option<&'static str> {
    if line == "}" {
        return None;
    }
    const FIELDS: [&str; 7] = [
        "message",
        "major_status",
        "sub_status",
        "location",
        "indices",
        "offsets",
        "exec_state",
    ];
    let started = FIELDS.iter().find_map(|name| {
        line.strip_prefix("    ")
            .and_then(|rest| rest.strip_prefix(name))
            .and_then(|rest| rest.strip_prefix(": "))
            .map(|value| (*name, value))
    });
    let (field, value, continued) = match started {
        Some((name, value)) => (name, value, false),
        None => (field, line, true),
    };
    let slot = match field {
        "message" => &mut error.message,
        "major_status" => &mut error.major_status,
        "sub_status" => &mut error.sub_status,
        "location" => &mut error.location,
        "indices" => &mut error.indices,
        "offsets" => &mut error.offsets,
        // Execution state is never compared.
        "exec_state" => return Some(field),
        other => panic!("mono_oracle: unexpected line `{line}` in error record field `{other}`"),
    };
    if continued {
        slot.push('\n');
    }
    slot.push_str(value);
    Some(field)
}

/// How the comparison of two outputs ended.
enum End {
    Agreed,
    /// The comparison stopped at `task` with no verdict on the remaining tasks.
    Cut {
        task: usize,
        kind: &'static str,
        reason: String,
    },
    Allowed {
        task: usize,
        divergence: &'static AllowedDivergence,
    },
    Finding {
        task: usize,
        signature: String,
    },
}

struct Comparison {
    /// Number of leading tasks on which the two sides agree, at most the end's task.
    compared: usize,
    end: End,
}

/// What comparing one task's two outputs found.
enum Verdict {
    Agree,
    Cut {
        kind: &'static str,
        reason: String,
    },
    /// The VMs diverge; the first differing field.
    Differ(&'static str),
}

/// Fields that are findings even when their signature is allowed.
const NEVER_ALLOWED: [&str; 5] = [
    "v1-invariant",
    "v2-invariant",
    "return values",
    "writes",
    "output",
];

fn is_invariant(task: Option<&Task>) -> bool {
    task.and_then(Task::vm_status)
        .is_some_and(|status| INVARIANT_STATUS_NAMES.contains(status))
}

/// Compares V1's and v2's outputs. An invariant-violation status on either VM is a finding at
/// any task, even past a cut: verified code must never reach one.
fn compare_cross_vm(v1: &[Task], v2: &[Task], v1_out_of_gas: Option<usize>) -> Comparison {
    let comparison = compare_tasks(v1, v2, v1_out_of_gas);
    let invariant = (0..v1.len().max(v2.len())).find_map(|index| {
        let (left, right) = (v1.get(index), v2.get(index));
        let field = if is_invariant(left) {
            "v1-invariant"
        } else if is_invariant(right) {
            "v2-invariant"
        } else {
            return None;
        };
        Some((index, divergence_end(CROSS_VM, index, left, right, field)))
    });
    match invariant {
        Some((task, end)) => Comparison {
            compared: comparison.compared.min(task),
            end,
        },
        None => comparison,
    }
}

/// Checks v2's normal run alone, for the sweep, which has no cross-vm comparison to catch
/// invariant violations. An invariant-violation status at any task is a finding, with the
/// signature `v2|<task kind>|missing|<status>|v2-invariant`.
fn check_invariant(v2: &[Task]) -> End {
    match v2.iter().position(|task| is_invariant(Some(task))) {
        Some(task) => divergence_end(V2_ONLY, task, None, v2.get(task), "v2-invariant"),
        None => End::Agreed,
    }
}

/// Compares V1's and v2's tasks in order, up to the task where V1 ran out of gas, and ends at the
/// first difference or cut.
fn compare_tasks(v1: &[Task], v2: &[Task], v1_out_of_gas: Option<usize>) -> Comparison {
    let limit = v1_out_of_gas.unwrap_or(v1.len());
    for (index, left) in v1.iter().enumerate().take(limit) {
        let right = v2.get(index);
        let verdict = match right {
            Some(right) => compare_task(left, right),
            None => Verdict::Differ("task count"),
        };
        let end = match verdict {
            Verdict::Agree => continue,
            Verdict::Cut { kind, reason } => End::Cut {
                task: index,
                kind,
                reason,
            },
            Verdict::Differ(field) => divergence_end(CROSS_VM, index, Some(left), right, field),
        };
        return Comparison {
            compared: index,
            end,
        };
    }
    let end = match v1_out_of_gas {
        Some(task) => End::Cut {
            task,
            kind: "v1 out of gas",
            reason: String::new(),
        },
        None if v2.len() > v1.len() => {
            divergence_end(CROSS_VM, v1.len(), None, v2.get(v1.len()), "task count")
        },
        None => End::Agreed,
    };
    Comparison {
        compared: limit,
        end,
    }
}

/// Compares normalized v2 tasks in order until the first difference or [`Perturbation::cut`].
/// The comparison excludes the preamble, gas used, GC counts, VM error execution state, and
/// injected gas-budget and configuration flags in task headers.
///
/// First checks every perturbed task for an invariant-violation status different from the base
/// status at that task, including tasks beyond a cut. The cross-VM comparison or the sweep's
/// [`check_invariant`] covers a violation already present in the base run.
fn compare_perturbed(base: &[Task], perturbed: &[Task], perturbation: &Perturbation) -> Comparison {
    let arm = perturbation.label();
    let new_invariant = |index: &usize| {
        let base_status = base.get(*index).and_then(Task::vm_status);
        let perturbed_status = perturbed.get(*index).and_then(Task::vm_status);
        is_invariant(perturbed.get(*index)) && base_status != perturbed_status
    };
    if let Some(task) = (0..perturbed.len()).find(new_invariant) {
        return Comparison {
            compared: task,
            end: divergence_end(
                &arm,
                task,
                base.get(task),
                perturbed.get(task),
                "v2-invariant",
            ),
        };
    }
    for index in 0..base.len().max(perturbed.len()) {
        let (Some(left), Some(right)) = (base.get(index), perturbed.get(index)) else {
            return Comparison {
                compared: index,
                end: divergence_end(
                    &arm,
                    index,
                    base.get(index),
                    perturbed.get(index),
                    "task count",
                ),
            };
        };
        if let Some(Cut { kind, reason }) = perturbation.cut(left.end(), right.end()) {
            return Comparison {
                compared: index,
                end: End::Cut {
                    task: index,
                    kind,
                    reason,
                },
            };
        }
        if let Some(field) = same_vm_difference(left, right) {
            return Comparison {
                compared: index,
                end: divergence_end(&arm, index, Some(left), Some(right), field),
            };
        }
    }
    Comparison {
        compared: base.len(),
        end: End::Agreed,
    }
}

/// The first field in which two runs of a task on v2 differ.
fn same_vm_difference(left: &Task, right: &Task) -> Option<&'static str> {
    if left.header != right.header {
        return Some("header");
    }
    outcome_difference(left, right, false)
}

/// The first field in which two tasks' failures or output lines differ. `cross_vm` relaxes the
/// VM error comparison as [`vm_error_difference`] describes.
fn outcome_difference(left: &Task, right: &Task, cross_vm: bool) -> Option<&'static str> {
    let failure_difference = match (&left.failure, &right.failure) {
        (None, Some(_)) | (Some(_), None) => Some("outcome"),
        (None, None) => None,
        (Some(Failure::Vm(left)), Some(Failure::Vm(right))) => {
            vm_error_difference(left, right, cross_vm)
        },
        (Some(Failure::Gap(left)), Some(Failure::Gap(right)))
        | (Some(Failure::Error(left)), Some(Failure::Error(right)))
            if left == right =>
        {
            None
        },
        (
            Some(Failure::Vm(_) | Failure::Gap(_) | Failure::Error(_)),
            Some(Failure::Vm(_) | Failure::Gap(_) | Failure::Error(_)),
        ) => Some("error"),
    };
    failure_difference.or_else(|| lines_difference(&left.lines, &right.lines))
}

/// Ends a comparison at a difference in `field`, as allowed or as a finding. The signature is
/// `arm|task kind|left status|right status|field`. The arm is `cross-vm` with V1 on the left and
/// v2 on the right, `v2` for the sweep's check of v2 alone with `missing` on the left, or a
/// perturbed configuration's label (such as `small-heap`, `poison,layout,gc` or `skip=dce`) with
/// v2's base run on the left and its perturbed run on the right.
fn divergence_end(
    arm: &str,
    task: usize,
    left: Option<&Task>,
    right: Option<&Task>,
    field: &'static str,
) -> End {
    let kind = left.or(right).map_or("other", |task| task.kind);
    let signature = format!(
        "{arm}|{kind}|{}|{}|{field}",
        status_key(left),
        status_key(right)
    );
    let allowed = ALLOWED_DIVERGENCES
        .iter()
        .find(|divergence| divergence.matches(&signature));
    match allowed {
        Some(divergence) if !NEVER_ALLOWED.contains(&field) => End::Allowed { task, divergence },
        Some(_) | None => End::Finding { task, signature },
    }
}

fn compare_task(v1: &Task, v2: &Task) -> Verdict {
    if v1.header != v2.header {
        return Verdict::Differ("header");
    }
    if let Some(Failure::Gap(message)) = &v2.failure {
        return if KNOWN_GAPS.iter().any(|gap| message.starts_with(gap)) {
            Verdict::Cut {
                kind: "unsupported",
                reason: message.clone(),
            }
        } else {
            Verdict::Differ("unsupported")
        };
    }
    match (v1.is_exhausted(), v2.is_exhausted()) {
        // Neither commits anything.
        (true, true) => return Verdict::Agree,
        // Generated programs allocate far less than v2's heap holds, so running out of it where
        // V1 succeeds suggests memory that is never reclaimed.
        (false, true)
            if v1.failure.is_none() && v2.vm_status() == Some("MEMORY_LIMIT_EXCEEDED") =>
        {
            return Verdict::Differ("exhaustion")
        },
        (true, false) | (false, true) => {
            return Verdict::Cut {
                kind: "exhaustion",
                reason: format!("{} vs {}", status_key(Some(v1)), status_key(Some(v2))),
            }
        },
        (false, false) => {},
    }
    match outcome_difference(v1, v2, true) {
        Some(field) => Verdict::Differ(field),
        None => Verdict::Agree,
    }
}

/// The kind of the first line that differs between two tasks' output lines.
fn lines_difference(left: &[String], right: &[String]) -> Option<&'static str> {
    let count = left.len().max(right.len());
    let (left, right) = (0..count)
        .map(|index| (left.get(index), right.get(index)))
        .find(|(left, right)| left != right)?;
    let either_starts_with = |prefix: &str| {
        [left, right]
            .into_iter()
            .flatten()
            .any(|line| line.starts_with(prefix))
    };
    Some(
        if either_starts_with("return values: ") {
            "return values"
        } else if either_starts_with("write ") {
            "writes"
        } else {
            "output"
        },
    )
}

/// The first field in which two VM errors differ. Under `cross_vm`, `v2` may omit a native abort's
/// code offset, and for [`MONO_MESSAGE_STATUSES`] its message and sub-status are not compared.
fn vm_error_difference(v1: &VmError, v2: &VmError, cross_vm: bool) -> Option<&'static str> {
    let mono_message = cross_vm && MONO_MESSAGE_STATUSES.contains(&v2.major_status.as_str());
    // v2 records no instruction for an abort raised by a native, which lives in the stdlib.
    let native_abort = cross_vm
        && v2.major_status == "ABORTED"
        && v2.offsets == "[]"
        && v2.location.starts_with("0x1::");
    if v1.context != v2.context {
        Some("context")
    } else if v1.major_status != v2.major_status {
        Some("major_status")
    } else if !mono_message && v1.sub_status != v2.sub_status {
        Some("sub_status")
    } else if v1.location != v2.location {
        Some("location")
    } else if v1.indices != v2.indices {
        Some("indices")
    } else if !native_abort && v1.offsets != v2.offsets {
        Some("offsets")
    } else if !mono_message && v1.message != v2.message {
        Some("message")
    } else {
        None
    }
}

/// A task's outcome as it appears in a signature.
fn status_key(task: Option<&Task>) -> String {
    let Some(task) = task else {
        return "missing".to_owned();
    };
    match &task.failure {
        None => "ok".to_owned(),
        // The status alone does not identify the failure.
        Some(Failure::Vm(error))
            if error.major_status == "UNKNOWN_RUNTIME_STATUS"
                || INVARIANT_STATUS_NAMES.contains(&error.major_status) =>
        {
            format!("{}({})", error.major_status, mask(&error.message))
        },
        Some(Failure::Vm(error)) => error.major_status.clone(),
        Some(Failure::Gap(message)) => format!("gap({})", mask(message)),
        Some(Failure::Error(message)) => format!("error({})", mask(message)),
    }
}

/// `text` with numbers and addresses replaced, so it names a class of failures, and without the
/// signature's field separator.
fn mask(text: &str) -> String {
    let mut masked = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '0' && chars.peek() == Some(&'x') {
            chars.next();
            while chars.next_if(char::is_ascii_hexdigit).is_some() {}
            masked.push_str("0x_");
        } else if ch.is_ascii_digit() {
            while chars.next_if(char::is_ascii_digit).is_some() {}
            masked.push('#');
        } else if ch == '|' || ch == '\n' {
            masked.push(' ');
        } else {
            masked.push(ch);
        }
    }
    masked.chars().take(MAX_KEY_LEN).collect()
}

/// Records or raises the finding `signature`, as the environment selects. `text` is the source
/// without configuration flags, as the base run ran it. `perturbed`, for a perturbed finding, is
/// the source with the configuration's flags on its run directives, saved next to the source as
/// `<name>.<sample>.perturbed.<extension>`.
fn report(signature: &str, detail: &str, text: &str, extension: &str, perturbed: Option<&str>) {
    if let Some(expected) = EXPECTED_SIGNATURE.as_ref() {
        if expected == signature {
            panic!("mono_oracle: {detail}\n--full--\n{text}");
        }
        return;
    }
    let Some(dir) = FINDINGS_DIR.as_ref() else {
        panic!("mono_oracle: {detail}\n--full--\n{text}");
    };
    let name = format!("{:016x}", vm_oracle::text_hash("finding", signature));
    // Every file is complete under a private name before a sample is claimed, so a fuzzer that
    // dies midway leaves no empty record behind.
    let stage = |suffix: &str, contents: &str| {
        let path = dir.join(format!(".{name}.{}.{suffix}", std::process::id()));
        std::fs::write(&path, contents).expect("stage the finding");
        (path, suffix.to_owned())
    };
    let (staged_record, _) = stage("txt", &format!("{detail}\n--source--\n{text}"));
    let staged_sources: Vec<_> = std::iter::once(stage(extension, text))
        .chain(perturbed.map(|perturbed| stage(&format!("perturbed.{extension}"), perturbed)))
        .collect();
    for sample in 0..SAMPLES_PER_SIGNATURE {
        // Linking fails when the name exists, so each sample is claimed by one fuzzer.
        match std::fs::hard_link(&staged_record, dir.join(format!("{name}.{sample}.txt"))) {
            Ok(()) => {
                for (staged, suffix) in &staged_sources {
                    std::fs::rename(staged, dir.join(format!("{name}.{sample}.{suffix}")))
                        .expect("publish the finding's source");
                }
                break;
            },
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {},
            Err(err) => panic!(
                "mono_oracle: cannot record a finding in {}: {err}",
                dir.display()
            ),
        }
    }
    let _ = std::fs::remove_file(&staged_record);
    for (staged, _) in &staged_sources {
        let _ = std::fs::remove_file(staged);
    }
}

/// What an input's stats record shows besides v2's runs.
enum Checked<'a> {
    /// The cross-vm comparison, with V1's tasks and run time.
    CrossVm {
        v1: &'a [Task],
        comparison: &'a Comparison,
        elapsed: Duration,
    },
    /// The corpus sweep's check of v2's normal run alone (see [`check_invariant`]).
    Invariant(&'a End),
}

/// Appends the stats record of an input to the `MASM_SMITH_STATS` file, if set. Its `end`,
/// `task` and `detail` describe the cross-vm comparison, or in the sweep the check of v2's normal
/// run alone.
fn write_stats(checked: Checked, v2: &[Task], v2_elapsed: Duration, perturbed: &[PerturbedArm]) {
    let Some(path) = stats::STATS_PATH.as_ref() else {
        return;
    };
    let perturbed_json: Vec<Value> = perturbed.iter().map(arm_json).collect();
    let record = match checked {
        Checked::CrossVm {
            v1,
            comparison,
            elapsed,
        } => {
            let (end, task, detail) = end_json(&comparison.end);
            // The first small-heap-only run is also recorded under `small_heap`.
            let small_heap = perturbed
                .iter()
                .zip(&perturbed_json)
                .find(|(arm, _)| arm.run.perturbation.is_small_heap_only());
            json!({
                "mode": "diff",
                "tasks": v1.len(),
                "compared": comparison.compared,
                "end": end,
                "task": task,
                "detail": detail,
                "gc_counts": gc_counts(v2),
                "v1": statuses(v1),
                "v2": statuses(v2),
                "small_heap": small_heap.map(|(_, json)| json),
                "perturbed": perturbed_json,
                "micros": {
                    "v1": micros(elapsed),
                    "v2": micros(v2_elapsed),
                    "small_heap": small_heap.map(|(arm, _)| micros(arm.run.elapsed)),
                },
            })
        },
        Checked::Invariant(invariant) => {
            let (end, task, detail) = end_json(invariant);
            json!({
                "mode": "sweep",
                "tasks": v2.len(),
                "end": end,
                "task": task,
                "detail": detail,
                "gc_counts": gc_counts(v2),
                "v2": statuses(v2),
                "perturbed": perturbed_json,
                "micros": { "v2": micros(v2_elapsed) },
            })
        },
    };
    stats::append_stats(path, &record);
}

/// Records one perturbed run. `kind` omits seeds and heap size, as in the finding signature.
/// For a multi-item finding, `single_item` records the search time in `micros` and its outcome.
///
/// - `same task` identifies the first item that produced a finding at the original task. Its
///   finding replaces the original, even if the signatures differ.
/// - `other task` identifies the first item that produced a finding elsewhere. None produced a
///   finding at the original task, so the original finding stands.
/// - `none` means no item produced a finding on its own.
fn arm_json(arm: &PerturbedArm) -> Value {
    let run = &arm.run;
    let (end, task, detail) = end_json(&run.comparison.end);
    let mut json = json!({
        "kind": run.perturbation.label(),
        "spec": run.perturbation.spec(),
        "heap_size": run.perturbation.heap_size,
        "compared": run.comparison.compared,
        "end": end,
        "task": task,
        "detail": detail,
        "gc_counts": gc_counts(&run.tasks),
        "statuses": statuses(&run.tasks),
        "micros": micros(run.elapsed),
    });
    if let Some(search) = &arm.search {
        let (outcome, single) = match &search.result {
            SingleItems::Reproduce(single) => ("same task", Some(single)),
            SingleItems::FindOther(single) => ("other task", Some(single)),
            SingleItems::FindNone => ("none", None),
        };
        json["single_item"] = json!({
            "outcome": outcome,
            "item": single.map(|single| {
                let (_, task, detail) = end_json(&single.comparison.end);
                json!({
                    "kind": single.perturbation.label(),
                    "spec": single.perturbation.spec(),
                    "heap_size": single.perturbation.heap_size,
                    "task": task,
                    "detail": detail,
                })
            }),
            "micros": micros(search.elapsed),
        });
    }
    json
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

fn statuses(tasks: &[Task]) -> Vec<String> {
    tasks.iter().map(|task| status_key(Some(task))).collect()
}

fn gc_counts(tasks: &[Task]) -> Vec<u64> {
    tasks.iter().filter_map(|task| task.gc_count).collect()
}

/// How a comparison ended, as the stats record shows it: the kind of end, its task, and its detail.
fn end_json(end: &End) -> (&'static str, Option<usize>, serde_json::Value) {
    match end {
        End::Agreed => ("agreed", None, json!(null)),
        End::Cut { task, kind, reason } => (
            "cut",
            Some(*task),
            json!({ "kind": kind, "reason": reason }),
        ),
        End::Allowed { task, divergence } => ("allowed", Some(*task), json!(divergence.signature)),
        End::Finding { task, signature } => ("finding", Some(*task), json!(signature)),
    }
}
