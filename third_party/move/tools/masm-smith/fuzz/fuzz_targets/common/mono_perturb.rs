// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Selects MonoMove configurations for each input, applies their flags to run directives,
//! and identifies differences that a configuration can legitimately cause. A configuration
//! can change the heap size, enable perturbations, or do both.
//!
//! [`Perturbation::cut`] assumes the base run uses the defaults. Call
//! [`source_without_config_flags`] before running an input.

use mono_move_core::{OptPass, PerturbConfig, PerturbRng};
use std::fmt;

/// Fixes every input's configuration to a heap of this many bytes.
pub const HEAP_SIZE_VAR: &str = "MASM_SMITH_DIFF_HEAP_SIZE";
/// Fixes every input's configuration to this perturbation spec.
pub const PERTURB_VAR: &str = "MASM_SMITH_DIFF_PERTURB";
/// The number of configurations drawn per input.
pub const RUNS_VAR: &str = "MASM_SMITH_DIFF_PERTURB_RUNS";
/// Selects the corpus sweep with this many configurations per input.
pub const SWEEP_VAR: &str = "MASM_SMITH_DIFF_SWEEP";

/// Small heap capacities in bytes. Their backing regions fall outside the pool's power-of-two
/// size classes (32 KiB to 4 MiB), even with guard space. Guards multiply the capacity by 5/2
/// before alignment. Only the 16 KiB heap then exceeds 32 KiB, and its region is 40 KiB.
///
/// Ordinary GC frees these regions, so ASan can detect a stale read after collection. Forced
/// GC scrubs and retains the evacuated space for reuse. The smallest heaps can end a comparison
/// early when the perturbed run exhausts its heap.
pub const SMALL_HEAP_SIZES: [usize; 14] = [
    64, 96, 128, 200, 256, 384, 512, 768, 1024, 1536, 2048, 4096, 8192, 16384,
];

/// Maximum configured heap size in bytes, equal to the base run's default. Increasing the heap
/// could let the perturbed run succeed where the base run exhausts memory. [`Perturbation::cut`]
/// only allows that direction when a skipped pass can change heap use.
pub const MAX_HEAP_SIZE: usize = 4 * 1024 * 1024;

const HEAP_SIZE_FLAG: &str = "--heap-size";
const PERTURB_FLAG: &str = "--perturb";
/// The run flags that select a configuration.
const CONFIG_FLAGS: [&str; 2] = [HEAP_SIZE_FLAG, PERTURB_FLAG];

/// What starts each line of a task directive in a transactional test source.
const DIRECTIVE_PREFIX: &str = "//#";

/// Statuses of a stack running out.
const STACK_OVERFLOW_STATUSES: [&str; 2] = ["EXECUTION_STACK_OVERFLOW", "CALL_STACK_OVERFLOW"];

/// The status of an exhausted heap.
const HEAP_EXHAUSTED_STATUS: &str = "MEMORY_LIMIT_EXCEEDED";

/// Seeds are drawn below this bound, which keeps specs short.
const SEED_BOUND: u64 = 1 << 32;

/// Total draw budget is `runs * MAX_DRAWS_PER_RUN`, including duplicate draws.
const MAX_DRAWS_PER_RUN: usize = 64;

/// Separate random streams for per-input draws and sweeps.
const DRAW_STREAM: u64 = 0;
const SWEEP_STREAM: u64 = 1;

/// One perturbation or skipped pass in a [`Perturbation`]. The spec groups all skipped passes
/// under one `skip` key. The configuration stores the heap size separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerturbItem {
    /// Frame poisoning with this seed.
    Poison(u64),
    /// Randomized slot layout with this seed.
    Layout(u64),
    /// A collection before every allocation that may collect.
    Gc,
    /// The specializer skips this pass.
    Skip(OptPass),
    /// New heap objects hold a poison pattern with this seed instead of zeros.
    Heap(u64),
    /// Bytes that die inside a live heap object are overwritten with the poison pattern, seeded
    /// by [`PerturbItem::Heap`] if present, else by 0.
    HeapDead,
    /// Guard bytes follow every heap object and are checked at each collection and at the end of
    /// each top-level call. They take no heap capacity.
    HeapGuard,
}

impl PerturbItem {
    /// Position in a canonical spec: `poison`, `layout`, `gc`, each skipped pass in
    /// `OptPass::ALL` order, `heap`, `heap-dead`, `heap-guard`.
    fn rank(self) -> usize {
        let heap = 3 + OptPass::ALL.len();
        match self {
            PerturbItem::Poison(_) => 0,
            PerturbItem::Layout(_) => 1,
            PerturbItem::Gc => 2,
            PerturbItem::Skip(pass) => 3 + pass as usize,
            PerturbItem::Heap(_) => heap,
            PerturbItem::HeapDead => heap + 1,
            PerturbItem::HeapGuard => heap + 2,
        }
    }

    /// Whether this item can affect stack use by changing frame sizes.
    fn changes_frames(self) -> bool {
        match self {
            PerturbItem::Layout(_) | PerturbItem::Skip(_) => true,
            PerturbItem::Poison(_)
            | PerturbItem::Gc
            | PerturbItem::Heap(_)
            | PerturbItem::HeapDead
            | PerturbItem::HeapGuard => false,
        }
    }

    /// Whether this item can change heap use. Skipping a pass may keep a dead pointer
    /// reachable longer or allocate an extra copy.
    fn changes_heap_use(self) -> bool {
        match self {
            PerturbItem::Skip(_) => true,
            PerturbItem::Poison(_)
            | PerturbItem::Layout(_)
            | PerturbItem::Gc
            | PerturbItem::Heap(_)
            | PerturbItem::HeapDead
            | PerturbItem::HeapGuard => false,
        }
    }

    /// Skipping a pass can expose an unsupported type during lowering. For example, skipping
    /// `renumber` retains slots for unused locals whose types would otherwise need no layout.
    fn can_add_feature_gap(self) -> bool {
        match self {
            PerturbItem::Skip(_) => true,
            PerturbItem::Poison(_)
            | PerturbItem::Layout(_)
            | PerturbItem::Gc
            | PerturbItem::Heap(_)
            | PerturbItem::HeapDead
            | PerturbItem::HeapGuard => false,
        }
    }
}

/// The configuration of one perturbed MonoMove run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Perturbation {
    /// The v2 heap's size in bytes, if not the default.
    pub heap_size: Option<usize>,
    /// Sorted by [`PerturbItem::rank`].
    items: Vec<PerturbItem>,
}

impl Perturbation {
    pub fn new(heap_size: Option<usize>, mut items: Vec<PerturbItem>) -> Self {
        items.sort_by_key(|item| item.rank());
        Self { heap_size, items }
    }

    /// Returns the `--perturb` spec in the canonical form printed by `PerturbConfig`, or `None`
    /// if there are no [`PerturbItem`]s. The heap size has its own flag.
    pub fn spec(&self) -> Option<String> {
        let printed = self.spec_items(true);
        (!printed.is_empty()).then(|| printed.join(","))
    }

    /// The configuration without seeds or heap size, such as `poison,layout,gc`, `skip=dce` or
    /// `small-heap`: what a finding's signature names.
    pub fn label(&self) -> String {
        let heap = self.heap_size.map(|_| "small-heap".to_owned());
        heap.into_iter()
            .chain(self.spec_items(false))
            .collect::<Vec<_>>()
            .join(",")
    }

    /// The spec's items, with or without their seeds. All skipped passes form one item, in the
    /// place of the first.
    fn spec_items(&self, seeds: bool) -> Vec<String> {
        // With seeds, `poison` and `heap` print seed 0 as the bare key, and `layout` always
        // prints `layout=<seed>`.
        let seeded = |key: &str, seed: u64, bare_zero: bool| {
            if !seeds || (bare_zero && seed == 0) {
                key.to_owned()
            } else {
                format!("{key}={seed}")
            }
        };
        let mut printed = Vec::new();
        let mut skipped = Vec::new();
        for item in &self.items {
            let text = match *item {
                PerturbItem::Poison(seed) => seeded("poison", seed, true),
                PerturbItem::Layout(seed) => seeded("layout", seed, false),
                PerturbItem::Gc => "gc".to_owned(),
                PerturbItem::Skip(pass) => {
                    skipped.push(pass.name());
                    continue;
                },
                PerturbItem::Heap(seed) => seeded("heap", seed, true),
                PerturbItem::HeapDead => "heap-dead".to_owned(),
                PerturbItem::HeapGuard => "heap-guard".to_owned(),
            };
            // Canonical order groups skipped passes together, so one `skip` entry covers them all.
            if !skipped.is_empty() {
                printed.push(format!("skip={}", skipped.join("+")));
                skipped.clear();
            }
            printed.push(text);
        }
        if !skipped.is_empty() {
            printed.push(format!("skip={}", skipped.join("+")));
        }
        printed
    }

    /// The run flags that select this configuration, each with its value.
    pub fn run_flags(&self) -> Vec<(&'static str, String)> {
        let heap = self
            .heap_size
            .map(|size| (HEAP_SIZE_FLAG, size.to_string()));
        heap.into_iter()
            .chain(self.spec().map(|spec| (PERTURB_FLAG, spec)))
            .collect()
    }

    /// Inserts the configuration flags immediately after `run` in every run directive, before
    /// any `--` option terminator. For example, `//# run --verbose -- 0x42::m::f` becomes
    /// `//# run --heap-size 256 --perturb gc --verbose -- 0x42::m::f`. This keeps blank `//#`
    /// lines blank and preserves the line range the runner reports for the task.
    ///
    /// Strip existing configuration flags with [`source_without_config_flags`] before applying.
    pub fn apply(&self, text: &str) -> String {
        let flags: String = self
            .run_flags()
            .iter()
            .map(|(flag, value)| format!(" {flag} {value}"))
            .collect();
        map_run_directives(text, |commands| {
            let run_line = commands
                .iter_mut()
                .find(|command| !command.trim().is_empty())
                .expect("a run directive has a run line");
            let run_end = run_token_end(run_line).expect("the run line is a `run` command");
            run_line.insert_str(run_end, &flags);
        })
    }

    /// The environment settings that fix every input's configuration to this one, such as
    /// `MASM_SMITH_DIFF_HEAP_SIZE=512 MASM_SMITH_DIFF_PERTURB=gc`.
    pub fn env_setting(&self) -> String {
        let heap = self.heap_size.map(|size| format!("{HEAP_SIZE_VAR}={size}"));
        heap.into_iter()
            .chain(self.spec().map(|spec| format!("{PERTURB_VAR}={spec}")))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The number of items, counting a small heap as one.
    pub fn item_count(&self) -> usize {
        self.items.len() + usize::from(self.heap_size.is_some())
    }

    /// Returns each item as a separate configuration, starting with the heap size, then the
    /// spec in canonical order, one entry per skipped pass. Standalone `heap-dead` and
    /// `heap-guard` use seed zero.
    pub fn single_items(&self) -> Vec<Perturbation> {
        let heap = self
            .heap_size
            .map(|size| Perturbation::new(Some(size), Vec::new()));
        heap.into_iter()
            .chain(
                self.items
                    .iter()
                    .map(|item| Perturbation::new(None, vec![*item])),
            )
            .collect()
    }

    /// Whether this is a small heap and nothing else.
    pub fn is_small_heap_only(&self) -> bool {
        self.items.is_empty()
    }

    /// Returns the reason to stop comparing at this task, or `None` to compare it. Equal
    /// [`TaskEnd`] values always proceed to comparison. For different outcomes, three cases
    /// can follow from the configuration alone.
    ///
    /// - `unsupported` applies when a pass was skipped and the perturbed run reports a feature
    ///   gap different from the base outcome, including a different gap. Skipping `renumber`,
    ///   for example, can retain a local whose type MonoMove cannot lay out.
    /// - `stack overflow` applies when either run overflows and `layout` or a skipped pass can
    ///   change frame sizes.
    /// - `heap exhausted` applies when a configured heap exhausts memory in the perturbed run,
    ///   or a skipped pass changes heap use and either run exhausts memory. The configured heap
    ///   cannot exceed [`MAX_HEAP_SIZE`]. The status also covers oversized single allocations,
    ///   which the runner output cannot distinguish from exhaustion.
    ///
    /// Frame poisoning, forced GC, heap poisoning, and guards alone allow none of these cuts.
    pub fn cut(&self, base: TaskEnd, perturbed: TaskEnd) -> Option<Cut> {
        if let TaskEnd::Gap(message) = perturbed {
            if base != perturbed && self.items.iter().any(|item| item.can_add_feature_gap()) {
                return Some(Cut {
                    kind: "unsupported",
                    reason: message.to_owned(),
                });
            }
        }
        if base == perturbed {
            return None;
        }
        let stack_overflow = |end: TaskEnd| match end {
            TaskEnd::Status(status) => STACK_OVERFLOW_STATUSES.contains(&status),
            TaskEnd::Ok | TaskEnd::Gap(_) | TaskEnd::Error => false,
        };
        let heap_exhausted = |end: TaskEnd| end == TaskEnd::Status(HEAP_EXHAUSTED_STATUS);
        let changes_frames = self.items.iter().any(|item| item.changes_frames());
        let changes_heap_use = self.items.iter().any(|item| item.changes_heap_use());
        let kind = if (stack_overflow(base) || stack_overflow(perturbed)) && changes_frames {
            "stack overflow"
        } else if (heap_exhausted(perturbed) && (self.heap_size.is_some() || changes_heap_use))
            || (heap_exhausted(base) && changes_heap_use)
        {
            "heap exhausted"
        } else {
            return None;
        };
        Some(Cut {
            kind,
            reason: format!("{base} vs {perturbed}"),
        })
    }
}

/// For example `a 512-byte heap and --perturb gc`.
impl fmt::Display for Perturbation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let heap = self.heap_size.map(|size| format!("a {size}-byte heap"));
        let spec = self.spec().map(|spec| format!("{PERTURB_FLAG} {spec}"));
        formatter.write_str(
            &heap
                .into_iter()
                .chain(spec)
                .collect::<Vec<_>>()
                .join(" and "),
        )
    }
}

/// How a run ended a task, as far as [`Perturbation::cut`] needs to know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskEnd<'a> {
    Ok,
    /// A VM error with this major status.
    Status(&'a str),
    /// A feature v2 lacks, with its message.
    Gap(&'a str),
    /// Any other error.
    Error,
}

impl fmt::Display for TaskEnd<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            TaskEnd::Ok => "ok",
            TaskEnd::Status(status) => status,
            TaskEnd::Gap(_) => "gap",
            TaskEnd::Error => "error",
        })
    }
}

/// Why a comparison stopped without a verdict.
#[derive(Debug, PartialEq, Eq)]
pub struct Cut {
    pub kind: &'static str,
    pub reason: String,
}

/// The result of testing items individually after a combined run produces a finding.
#[derive(Debug, PartialEq, Eq)]
pub enum SingleItems<T> {
    /// The first single-item run with a finding at the original task.
    Reproduce(T),
    /// The first single-item run with a finding elsewhere. None had a finding at the original task.
    FindOther(T),
    /// No single-item run produced a finding.
    FindNone,
}

/// Selects the first single-item run with a finding at `task`, stopping the iterator there.
/// If none matches, retains the first run with a finding elsewhere, if any. Each input pairs
/// a run with its finding's task index, or `None` for a run without a finding.
pub fn narrow<T>(
    task: usize,
    runs: impl IntoIterator<Item = (T, Option<usize>)>,
) -> SingleItems<T> {
    let mut other = None;
    for (run, finding) in runs {
        match finding {
            Some(found) if found == task => return SingleItems::Reproduce(run),
            Some(_) => {
                other.get_or_insert(run);
            },
            None => {},
        }
    }
    match other {
        Some(run) => SingleItems::FindOther(run),
        None => SingleItems::FindNone,
    }
}

/// `header`, a task header in the runners' output, without the configuration flags and their
/// values.
pub fn header_without_config_flags(header: &str) -> String {
    strip_config_flags(header, &mut false)
}

/// Strips literal `--heap-size` and `--perturb` options and their values from run directives.
/// Other lines are copied byte for byte. Flags generated later by Tera template expansion
/// are outside this rewrite.
pub fn source_without_config_flags(text: &str) -> String {
    map_run_directives(text, |commands| {
        // Whether a line ended with a flag, so that the next line starts with its value.
        let mut pending = false;
        for command in commands {
            *command = strip_config_flags(command, &mut pending);
        }
    })
}

/// Applies `edit` to the command text after `//#` in each run directive. The runner joins
/// consecutive `//#` lines into a task. The first non-blank command must start with the
/// `run` token. Any line without `//#` as its prefix after indentation ends the group,
/// including a whitespace-only line.
///
/// Preserves directive prefixes, original line endings, and all lines outside run directives.
fn map_run_directives(text: &str, mut edit: impl FnMut(&mut [String])) -> String {
    let mut out = String::with_capacity(text.len());
    // The current directive: each line's text through its `//#` and line ending, and its command.
    let mut frames: Vec<(&str, &str)> = Vec::new();
    let mut commands: Vec<String> = Vec::new();
    for (line, ending) in text.split_inclusive('\n').map(split_line_ending) {
        match line.trim_start().strip_prefix(DIRECTIVE_PREFIX) {
            Some(command) => {
                frames.push((&line[..line.len() - command.len()], ending));
                commands.push(command.to_owned());
            },
            None => {
                end_directive(&mut out, &mut frames, &mut commands, &mut edit);
                out.push_str(line);
                out.push_str(ending);
            },
        }
    }
    end_directive(&mut out, &mut frames, &mut commands, &mut edit);
    out
}

/// Writes the directive whose lines are `frames` and `commands` to `out`, with `edit` applied to
/// the commands if it is a run directive (see [`map_run_directives`]), and empties both.
fn end_directive(
    out: &mut String,
    frames: &mut Vec<(&str, &str)>,
    commands: &mut Vec<String>,
    edit: &mut impl FnMut(&mut [String]),
) {
    let run_line = commands.iter().find(|command| !command.trim().is_empty());
    if run_line.is_some_and(|command| run_token_end(command).is_some()) {
        edit(commands.as_mut_slice());
    }
    for ((prefix, ending), command) in frames.drain(..).zip(commands.drain(..)) {
        out.push_str(prefix);
        out.push_str(&command);
        out.push_str(ending);
    }
}

/// The byte offset just past the `run` token that starts `command`, if `command` is a `run`
/// command.
fn run_token_end(command: &str) -> Option<usize> {
    let rest = command.trim_start().strip_prefix("run")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| command.len() - rest.len())
}

/// `line` split into its content and its line ending: `\n`, `\r\n` or none.
fn split_line_ending(line: &str) -> (&str, &str) {
    let content = line
        .strip_suffix('\n')
        .map_or(line, |rest| rest.strip_suffix('\r').unwrap_or(rest));
    line.split_at(content.len())
}

/// Removes configuration options in `--flag=value` or `--flag value` form. Tokens are
/// separated by ASCII whitespace. Retained tokens keep their preceding whitespace.
/// `pending` carries across directive lines when a flag's value is still due. The next
/// token consumes it, even if blank directive lines intervene.
fn strip_config_flags(command: &str, pending: &mut bool) -> String {
    let mut out = String::with_capacity(command.len());
    let mut rest = command;
    loop {
        let token_start = rest
            .find(|ch: char| !ch.is_ascii_whitespace())
            .unwrap_or(rest.len());
        let (space, after) = rest.split_at(token_start);
        if after.is_empty() {
            out.push_str(space);
            return out;
        }
        let token_end = after
            .find(|ch: char| ch.is_ascii_whitespace())
            .unwrap_or(after.len());
        let (token, remaining) = after.split_at(token_end);
        let dropped = if std::mem::take(pending) {
            true
        } else if CONFIG_FLAGS.contains(&token) {
            *pending = true;
            true
        } else {
            CONFIG_FLAGS.iter().any(|flag| {
                token
                    .strip_prefix(flag)
                    .is_some_and(|value| value.starts_with('='))
            })
        };
        if !dropped {
            out.push_str(space);
            out.push_str(token);
        }
        rest = remaining;
    }
}

/// Which configurations each input runs under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arm {
    /// `runs` distinct configurations drawn from the input's hash, small-heap ones only unless
    /// `perturb`.
    Drawn { runs: usize, perturb: bool },
    /// The same configuration for every input.
    Fixed(Perturbation),
    /// The corpus sweep: no V1 run, and this many configurations per input, which step through
    /// the passes and the combinations of `gc`, `heap-dead` and `heap-guard`.
    Sweep(usize),
}

/// The environment's settings for the perturbed arm.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub heap_size: Option<usize>,
    pub perturb: Option<String>,
    pub runs: Option<usize>,
    pub sweep: Option<usize>,
    /// `MONO_PERTURB`, if set and not empty.
    pub mono_perturb: Option<String>,
}

/// Kinds of drawn configuration, drawn with equal weight.
#[derive(Clone, Copy)]
enum Drawn {
    /// Small heap with an optional guard (50% probability when perturbation is available).
    /// Guard bytes are excluded from logical capacity, preserving allocation and GC thresholds.
    SmallHeap,
    Gc,
    Poison,
    Layout,
    /// `poison`, `layout`, `gc`, `heap`, `heap-dead` and `heap-guard` together.
    Combination,
    Skip,
    /// `heap`, with `heap-dead` half of the time and `heap-guard` half of the time.
    Heap,
}

impl Drawn {
    const ALL: [Drawn; 7] = [
        Drawn::SmallHeap,
        Drawn::Gc,
        Drawn::Poison,
        Drawn::Layout,
        Drawn::Combination,
        Drawn::Skip,
        Drawn::Heap,
    ];
}

impl Arm {
    /// Selects the arm and an optional startup note. `cannot_perturb` supplies the reason the
    /// harness would ignore `--perturb`, if any. Rejects a non-empty `MONO_PERTURB`, conflicting
    /// settings, out-of-range values, empty or invalid perturbations, and modes that require
    /// unavailable perturbations.
    pub fn from_settings(
        settings: &Settings,
        cannot_perturb: impl FnOnce() -> Option<String>,
    ) -> Result<(Arm, Option<String>), String> {
        if let Some(spec) = &settings.mono_perturb {
            return Err(format!(
                "MONO_PERTURB={spec:?} is set, so the normal MonoMove run that perturbed runs are \
                 compared with would be perturbed too. Unset it; {PERTURB_VAR} fixes the \
                 perturbed runs' configuration."
            ));
        }
        let cannot_perturb = cannot_perturb();
        let needs_perturbation = |setting: &str| match &cannot_perturb {
            Some(reason) => Err(format!(
                "{setting} needs MonoMove perturbation, but {reason}"
            )),
            None => Ok(()),
        };
        if let Some(count) = settings.sweep {
            let others = [
                (HEAP_SIZE_VAR, settings.heap_size.is_some()),
                (PERTURB_VAR, settings.perturb.is_some()),
                (RUNS_VAR, settings.runs.is_some()),
            ];
            if let Some((name, _)) = others.into_iter().find(|(_, set)| *set) {
                return Err(format!(
                    "{SWEEP_VAR} chooses its own configurations, so {name} must be unset"
                ));
            }
            needs_perturbation(SWEEP_VAR)?;
            return Ok((Arm::Sweep(count), None));
        }
        let items = match &settings.perturb {
            Some(spec) => {
                needs_perturbation(PERTURB_VAR)?;
                Some(parse_items(spec)?)
            },
            None => None,
        };
        if items.is_some() || settings.heap_size.is_some() {
            if let Some(runs) = settings.runs.filter(|runs| *runs != 1) {
                return Err(format!(
                    "{RUNS_VAR}={runs} draws configurations, so it cannot be combined with a \
                     configuration fixed by {HEAP_SIZE_VAR} or {PERTURB_VAR}"
                ));
            }
            if let Some(size) = settings.heap_size.filter(|size| *size > MAX_HEAP_SIZE) {
                return Err(format!(
                    "{HEAP_SIZE_VAR}={size} exceeds MonoMove's default heap of {MAX_HEAP_SIZE} \
                     bytes, which the normal run has: the comparison assumes a perturbed run's \
                     heap is never larger than the normal run's"
                ));
            }
            let perturbation = Perturbation::new(settings.heap_size, items.unwrap_or_default());
            return Ok((Arm::Fixed(perturbation), None));
        }
        let runs = settings.runs.unwrap_or(1);
        let note = match &cannot_perturb {
            Some(reason) if runs > SMALL_HEAP_SIZES.len() => {
                return Err(format!(
                    "{RUNS_VAR}={runs} exceeds the {} distinct small-heap configurations, the only \
                     ones available because {reason}",
                    SMALL_HEAP_SIZES.len()
                ))
            },
            Some(reason) => Some(format!(
                "{reason}, so an explicit --perturb would be ignored: perturbed runs use small-heap \
                 configurations only"
            )),
            None => None,
        };
        let perturb = cannot_perturb.is_none();
        Ok((Arm::Drawn { runs, perturb }, note))
    }

    /// The configurations of the input whose hash is `hash`.
    pub fn perturbations(&self, hash: u64) -> Vec<Perturbation> {
        match self {
            Arm::Drawn { runs, perturb } => draw(hash, *runs, *perturb),
            Arm::Fixed(perturbation) => vec![perturbation.clone()],
            Arm::Sweep(count) => sweep(hash, *count),
        }
    }
}

/// Parses `PERTURB_VAR` into [`PerturbItem`]s, one per perturbation or skipped pass.
/// Rejects invalid specs and specs that enable nothing.
fn parse_items(spec: &str) -> Result<Vec<PerturbItem>, String> {
    let config =
        PerturbConfig::parse(spec).map_err(|err| format!("{PERTURB_VAR}={spec:?}: {err}"))?;
    let mut items: Vec<PerturbItem> = [
        config.poison_seed().map(PerturbItem::Poison),
        config.layout_seed().map(PerturbItem::Layout),
        config.gc_before_alloc().then_some(PerturbItem::Gc),
        config.heap_seed().map(PerturbItem::Heap),
        config.heap_dead().then_some(PerturbItem::HeapDead),
        config.heap_guard().then_some(PerturbItem::HeapGuard),
    ]
    .into_iter()
    .flatten()
    .collect();
    items.extend(config.skipped_passes().map(PerturbItem::Skip));
    if items.is_empty() {
        return Err(format!("{PERTURB_VAR}={spec:?} turns no perturbation on"));
    }
    Ok(items)
}

/// Draws up to `runs` distinct configurations using the input hash. Duplicate candidates count
/// toward the budget of `runs * MAX_DRAWS_PER_RUN`. Increasing `runs` preserves the prefix.
fn draw(hash: u64, runs: usize, perturb: bool) -> Vec<Perturbation> {
    let mut rng = PerturbRng::new(hash, DRAW_STREAM);
    let mut drawn: Vec<Perturbation> = Vec::with_capacity(runs);
    for _ in 0..runs.saturating_mul(MAX_DRAWS_PER_RUN) {
        if drawn.len() == runs {
            break;
        }
        let kind = if perturb {
            Drawn::ALL[pick(&mut rng, Drawn::ALL.len())]
        } else {
            Drawn::SmallHeap
        };
        let candidate = match kind {
            Drawn::SmallHeap => {
                let size = SMALL_HEAP_SIZES[pick(&mut rng, SMALL_HEAP_SIZES.len())];
                let guard = perturb && coin(&mut rng);
                Perturbation::new(
                    Some(size),
                    guard
                        .then_some(PerturbItem::HeapGuard)
                        .into_iter()
                        .collect(),
                )
            },
            Drawn::Gc => Perturbation::new(None, vec![PerturbItem::Gc]),
            Drawn::Poison => Perturbation::new(None, vec![PerturbItem::Poison(seed(&mut rng))]),
            Drawn::Layout => Perturbation::new(None, vec![PerturbItem::Layout(seed(&mut rng))]),
            Drawn::Combination => Perturbation::new(None, vec![
                PerturbItem::Poison(seed(&mut rng)),
                PerturbItem::Layout(seed(&mut rng)),
                PerturbItem::Gc,
                PerturbItem::Heap(seed(&mut rng)),
                PerturbItem::HeapDead,
                PerturbItem::HeapGuard,
            ]),
            Drawn::Skip => Perturbation::new(None, vec![PerturbItem::Skip(
                OptPass::ALL[pick(&mut rng, OptPass::ALL.len())],
            )]),
            Drawn::Heap => {
                let mut items = vec![PerturbItem::Heap(seed(&mut rng))];
                items.extend(coin(&mut rng).then_some(PerturbItem::HeapDead));
                items.extend(coin(&mut rng).then_some(PerturbItem::HeapGuard));
                Perturbation::new(None, items)
            },
        };
        if !drawn.contains(&candidate) {
            drawn.push(candidate);
        }
    }
    drawn
}

/// Builds `count` configurations with separate seeds for `poison`, `layout`, and `heap`.
/// Each skips one pass, cycling through [`OptPass::ALL`] from a hash-selected starting point.
/// The three low bits of the index select `gc`, `heap-dead`, and `heap-guard` respectively,
/// covering every combination in eight consecutive configurations.
fn sweep(hash: u64, count: usize) -> Vec<Perturbation> {
    let mut rng = PerturbRng::new(hash, SWEEP_STREAM);
    let first_pass = pick(&mut rng, OptPass::ALL.len());
    (0..count)
        .map(|index| {
            let pass = OptPass::ALL[(first_pass + index % OptPass::ALL.len()) % OptPass::ALL.len()];
            let mut items = vec![
                PerturbItem::Poison(seed(&mut rng)),
                PerturbItem::Layout(seed(&mut rng)),
                PerturbItem::Skip(pass),
                PerturbItem::Heap(seed(&mut rng)),
            ];
            let bits = [
                PerturbItem::Gc,
                PerturbItem::HeapDead,
                PerturbItem::HeapGuard,
            ];
            items.extend(
                bits.into_iter()
                    .enumerate()
                    .filter(|(bit, _)| (index >> bit) & 1 == 1)
                    .map(|(_, item)| item),
            );
            Perturbation::new(None, items)
        })
        .collect()
}

/// A fair coin.
fn coin(rng: &mut PerturbRng) -> bool {
    rng.below(2) == 1
}

/// A uniformly drawn index below `len`.
fn pick(rng: &mut PerturbRng, len: usize) -> usize {
    let bound = u64::try_from(len).expect("a length fits in u64");
    usize::try_from(rng.below(bound)).expect("an index below a length fits in usize")
}

fn seed(rng: &mut PerturbRng) -> u64 {
    rng.below(SEED_BOUND)
}
