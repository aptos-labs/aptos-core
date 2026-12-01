// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Wrapper around the boogie program. Allows to call boogie and analyze the output.

// DEBUG
// use backtrace::Backtrace;
use crate::{
    boogie_helpers,
    boogie_helpers::{
        boogie_closure_pack_name, boogie_fun_param_name, boogie_inst_suffix,
        boogie_struct_field_name, boogie_struct_name,
    },
    options::{BoogieOptions, VectorTheory},
    prover_task_runner::{BoogieTaskOutput, ProverTaskRunner, RunBoogieWithSeeds},
    split_outcomes::{
        classify_printed_failures, trace_start_line, CheckOutcome, PrintedFailure, PrintedKind,
        ProcedureOutcome, ProgramLines, SplitProcedures, SplitReport,
    },
    timeout_analysis::{cleanup_artifacts, normalize_vc_id, render_notes, RawTimeoutAnalysis},
};
use anyhow::anyhow;
use codespan::{ByteIndex, ColumnIndex, LineIndex, Location, Span};
use codespan_reporting::diagnostic::{Diagnostic, Label};
use itertools::Itertools;
use log::{debug, info, warn};
use move_binary_format::file_format::FunctionDefinitionIndex;
use move_core_types::function::ClosureMask;
use move_model::{
    ast::TempIndex,
    code_writer::CodeWriter,
    model::{
        FunId, GlobalEnv, Loc, ModuleId, NodeId, QualifiedId, QualifiedInstId, StructEnv, StructId,
    },
    pragmas::INTRINSIC_TYPE_MAP,
    symbol::Symbol,
    ty::{PrimitiveType, Type},
};
use move_prover_bytecode_pipeline::mono_analysis;
use move_stackless_bytecode::function_target_pipeline::{FunctionTargetsHolder, FunctionVariant};
use num::BigInt;
use once_cell::sync::Lazy;
use pretty::RcDoc;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    num::ParseIntError,
    option::Option::None,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Notify;

/// A type alias for the way how we use crate `pretty`'s document type. `pretty` is a
/// Wadler-style pretty printer. Our simple usage doesn't require any lifetime management.
type PrettyDoc = RcDoc<'static, ()>;

// -----------------------------------------------
// # Boogie Wrapper

/// Source entity a function value in a counterexample originated from.
enum FunValueSource {
    /// A closure packing the given function with the given capture mask.
    Closure(QualifiedInstId<FunId>, ClosureMask),
    /// The value of a function-typed parameter of a verification target.
    Parameter(QualifiedInstId<FunId>, Symbol),
    /// The value held by a function-typed struct field.
    StructField(QualifiedInstId<StructId>, Symbol),
}

/// Resolve a function-type datatype constructor to the source entity it was
/// generated for. The Boogie backend derives these constructors from the
/// monomorphization registries, so regenerating the names from the same
/// registries is exact, unlike parsing the mangled name back.
fn resolve_fun_value_ctor(env: &GlobalEnv, ctor: &str) -> Option<FunValueSource> {
    let info = mono_analysis::get_info(env);
    for closures in info.fun_infos.values() {
        for closure in closures {
            if boogie_closure_pack_name(env, &closure.fun, closure.mask) == ctor {
                return Some(FunValueSource::Closure(closure.fun.clone(), closure.mask));
            }
        }
    }
    for params in info.fun_param_infos.values() {
        for param in params {
            if boogie_fun_param_name(env, &param.fun, param.param_sym) == ctor {
                return Some(FunValueSource::Parameter(
                    param.fun.clone(),
                    param.param_sym,
                ));
            }
        }
    }
    for fields in info.fun_struct_field_infos.values() {
        for field in fields {
            if boogie_struct_field_name(env, &field.struct_id, field.field_sym) == ctor {
                return Some(FunValueSource::StructField(
                    field.struct_id.clone(),
                    field.field_sym,
                ));
            }
        }
    }
    None
}

/// Represents the boogie wrapper.
pub struct BoogieWrapper<'env> {
    pub env: &'env GlobalEnv,
    pub targets: &'env FunctionTargetsHolder,
    pub writer: &'env CodeWriter,
    pub options: &'env BoogieOptions,
}

/// One Boogie job of the pipeline.
pub struct BoogieJobSpec {
    pub boogie_file: String,
    /// Process deadline after acquiring a process permit; zero for none.
    pub process_timeout_secs: u64,
    /// The solver timeout of the verification root.
    pub vc_timeout_secs: usize,
    /// Delay before the fallback seed starts.
    pub seed_handoff_after: Option<Duration>,
    /// Absolute deadline for all seeds of the job.
    pub process_deadline: Option<Instant>,
    /// The procedures that Boogie checks one assertion at a time.
    pub split_procedures: SplitProcedures,
}

/// Output of a boogie run.
pub struct BoogieOutput {
    /// All errors which could be parsed from the output.
    pub errors: Vec<BoogieError>,

    /// Full output as a string.
    pub all_output: String,

    /// Whether the run has split procedures and a refutation: a failed check of a split
    /// procedure that is not an inconsistency check, or a kept assertion failure.
    pub has_split_refutation: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoogieRunStatus {
    Ok,
    Timeout,
    Errors,
}

impl BoogieRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Timeout => "timeout",
            Self::Errors => "errors",
        }
    }
}

/// Kind of boogie error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoogieErrorKind {
    Assertion,
    Inconclusive,
    Inconsistency,
    Internal,
}

impl BoogieErrorKind {
    fn is_from_verification(self) -> bool {
        use BoogieErrorKind::*;
        matches!(self, Assertion)
    }
}

/// A boogie error.
pub struct BoogieError {
    pub kind: BoogieErrorKind,
    pub loc: Loc,
    pub message: String,
    pub notes: Vec<String>,
    pub execution_trace: Vec<TraceEntry>,
    pub model: Option<Model>,
}

/// A trace entry.
pub enum TraceEntry {
    AtLocation(Loc),
    Temporary(QualifiedId<FunId>, TempIndex, ModelValue),
    Result(QualifiedId<FunId>, usize, ModelValue),
    Abort(QualifiedId<FunId>, ModelValue),
    Exp(NodeId, ModelValue),
    SubExp(NodeId, ModelValue),
    GlobalMem(NodeId, ModelValue),
    InfoLine(String),
}

// Error message matching
pub(crate) static VERIFICATION_DIAG_STARTS: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?m)^assert_failed\((?P<args>[^)]*)\): (?P<msg>.*)$").unwrap());

static INCONCLUSIVE_DIAG_STARTS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?mi)^.*\((?P<line>\d+),(?P<col>\d+)\).*Verification(?P<str>.*)(inconclusive|out of resource|timed out).*$")
        .unwrap()
});

static TIMEOUT_PROCEDURE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)Verification of (?P<procedure>\S+).*?(?:inconclusive|out of resource|timed out)",
    )
    .unwrap()
});

/// A located Boogie error without an `assert_failed` message.
pub(crate) static UNTAGGED_ERROR: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?m)^\S+\((?P<line>\d+),(?P<col>\d+)\): Error: (?P<msg>.*)$").unwrap()
});

/// What Boogie prints for an untagged assertion it could not prove, as opposed to an untagged
/// error that rejects the program.
pub(crate) const UNPROVED_ASSERTION: &str = "could not be proved";

/// Where an untagged error was printed, to match it with the check in Boogie's report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UntaggedFailure {
    /// The Boogie position of the failed condition, where the report puts the check. It is
    /// not unique to a procedure: a condition of an inlined procedure is at the callee.
    position: (u32, u32),
    /// The Boogie line where the error's trace starts, in the procedure it was found in.
    trace_start: Option<u32>,
    has_model: bool,
    /// Whether it is an assertion Boogie could not prove (`UNPROVED_ASSERTION`), as opposed to
    /// an error that rejects the program.
    unproved: bool,
}

impl UntaggedFailure {
    /// The split procedure the failure was found in, if known.
    pub(crate) fn procedure<'a>(
        &self,
        report: &SplitReport,
        lines: &'a ProgramLines,
    ) -> Option<&'a str> {
        self.trace_start
            .and_then(|line| lines.procedure_at(line))
            .filter(|procedure| report.procedures.contains_key(*procedure))
    }

    /// Whether this is the failure Boogie prints, an unproved assertion without a model, for a
    /// check of split `procedure` that ran out of time or was undecided: every check of the
    /// procedure at its position that is not valid is one. Such a check gets its own
    /// diagnostic, except in an inconsistency procedure, whose timeouts are not reported.
    pub(crate) fn is_echo(&self, report: &SplitReport, procedure: Option<&str>) -> bool {
        let (Some(procedure), Some(outcomes)) = (procedure, &report.outcomes) else {
            return false;
        };
        let Some(outcome) = outcomes.get(procedure) else {
            return false;
        };
        let mut undecided = outcome
            .checks
            .iter()
            .filter(|check| {
                check.outcome != CheckOutcome::Valid && check.assertions.contains(&self.position)
            })
            .map(|check| check.outcome.is_undecided())
            .peekable();
        self.unproved
            && !self.has_model
            && undecided.peek().is_some()
            && undecided.all(|undecided| undecided)
    }
}

/// The untagged errors in `out`, in the order of `extract_untagged_errors`.
pub(crate) fn untagged_failures(out: &str) -> Vec<UntaggedFailure> {
    UNTAGGED_ERROR
        .captures_iter(out)
        .map(|found| {
            let end = found.get(0).unwrap().end();
            let text = &out[end..error_text_end(out, end)];
            UntaggedFailure {
                position: (
                    found["line"].parse().unwrap_or(0),
                    found["col"].parse().unwrap_or(0),
                ),
                trace_start: trace_start_line(text),
                has_model: text.contains("*** MODEL"),
                unproved: found["msg"].contains(UNPROVED_ASSERTION),
            }
        })
        .collect()
}

/// Where the text of an error printed by Boogie ends: at the start of the next error after
/// `at`, tagged or untagged, or at the end of the output. An error's trace and model lie
/// before this point.
pub(crate) fn error_text_end(out: &str, at: usize) -> usize {
    let tagged = VERIFICATION_DIAG_STARTS
        .find(&out[at..])
        .map_or(out.len(), |found| at + found.start());
    // An untagged error is looked for only before the next tagged one, so that the
    // output is not read to its end for every error.
    UNTAGGED_ERROR
        .find(&out[at..tagged])
        .map_or(tagged, |found| at + found.start())
}

static ERROR_COUNT: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?m)^Boogie program verifier finished with .*?(\d+) errors?").unwrap()
});

const INCONCLUSIVE: &str = "verification inconclusive";

/// A failed check of a split procedure for which Boogie printed no counterexample.
const SPLIT_FAILED: &str =
    "verification failed: this condition does not hold; no counterexample was returned";

/// As `SPLIT_FAILED`, for a check of several conditions, reported at the first.
const SPLIT_FAILED_CONDITIONS: &str = "verification failed: one of the conditions checked \
    together with this one does not hold; no counterexample was returned";

/// The message of an `assert_failed(..): message` tag.
fn tag_message(tag: &str) -> Option<&str> {
    tag.split_once("): ").map(|(_, message)| message)
}

/// Whether two locations denote the same source text, ignoring where it was inlined from:
/// the source map and the printed tags of a condition in an inlined body may differ there.
fn same_place(a: &Loc, b: &Loc) -> bool {
    a.file_id() == b.file_id() && a.span() == b.span()
}

static INCONSISTENCY_DIAG_STARTS: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?m)^inconsistency_detected\((?P<args>[^)]*)\)").unwrap());

impl BoogieWrapper<'_> {
    /// Removes the replay captures written for timeout analysis, unless the
    /// user asked for the artifacts to be kept.
    fn cleanup_timeout_artifacts(&self, boogie_file: &str) {
        if self.options.timeout_analysis && !self.options.keep_artifacts {
            cleanup_artifacts(boogie_file);
        }
    }

    fn make_boogie_task(options: &BoogieOptions, spec: BoogieJobSpec) -> RunBoogieWithSeeds {
        let BoogieJobSpec {
            boogie_file,
            process_timeout_secs,
            vc_timeout_secs,
            seed_handoff_after,
            process_deadline,
            split_procedures,
        } = spec;
        let mut options = options.clone();
        options.proc_cores = 1;
        if options.z3_trace_file.is_some() {
            options.z3_trace_file = Some(
                Path::new(&boogie_file)
                    .with_extension("z3.trace")
                    .to_string_lossy()
                    .to_string(),
            );
        }
        let prefer_primary = options.stable_test_output;
        RunBoogieWithSeeds {
            options,
            boogie_file,
            prefer_primary,
            process_timeout_secs,
            vc_timeout_secs,
            process_deadline,
            seed_handoff_after,
            primary_started: Arc::new(Notify::new()),
            split_procedures,
        }
    }

    fn boogie_seed_plan(options: &BoogieOptions) -> (usize, bool) {
        // A separate Boogie process loses the solver warm state established by
        // preceding VCs. Retry a soft timeout once with the next seed, but do
        // not duplicate Boogie's frontend work for successful roots.
        if options.num_instances == 1 && options.seed_handoff_ratio > 0.0 {
            (2, false)
        } else {
            (options.num_instances, options.sequential_task)
        }
    }

    /// Generate bounded Boogie work and consume each result as it completes.
    pub fn run_boogie_pipeline<M, E, P, C>(
        options: &BoogieOptions,
        job_count: usize,
        mut produce: P,
        consume: C,
    ) -> Result<(), E>
    where
        P: FnMut(usize) -> Result<(BoogieJobSpec, M), E>,
        C: FnMut(usize, M, usize, std::io::Result<BoogieTaskOutput>, Duration) -> Result<(), E>,
    {
        // Preserve root-ordered diagnostics in snapshot tests.
        let process_limit = if options.stable_test_output {
            1
        } else {
            options.proc_cores
        };
        let (num_instances, sequential) = Self::boogie_seed_plan(options);
        ProverTaskRunner::run_task_pipeline(
            job_count,
            num_instances,
            sequential,
            0,
            process_limit,
            |index| {
                let (spec, metadata) = produce(index)?;
                Ok((Self::make_boogie_task(options, spec), metadata))
            },
            consume,
        )
    }

    /// Calls boogie on the given file. On success, returns a struct representing the analyzed
    /// output of boogie.
    pub fn call_boogie(
        &self,
        boogie_file: &str,
        split_procedures: SplitProcedures,
    ) -> anyhow::Result<BoogieOutput> {
        info!("running solver");
        let task = RunBoogieWithSeeds {
            options: self.options.clone(),
            boogie_file: boogie_file.to_string(),
            prefer_primary: false,
            process_timeout_secs: 0,
            vc_timeout_secs: self.options.vc_timeout,
            process_deadline: None,
            seed_handoff_after: self.options.seed_handoff_after(self.options.vc_timeout),
            primary_started: Arc::new(Notify::new()),
            split_procedures,
        };
        // When running on complicated formulas(especially those with quantifiers), SMT solvers
        // can suffer from the so-called butterfly effect, where minor changes such as using
        // different random seeds cause significant instabilities in verification times.
        // Thus by running multiple instances of Boogie with different random seeds, we can
        // potentially alleviate the instability.
        let (num_instances, sequential) = Self::boogie_seed_plan(self.options);
        let (seed, output_res) = ProverTaskRunner::run_tasks(
            task,
            num_instances,
            sequential,
            self.options.hard_timeout_secs,
        );
        self.analyze_boogie_result(boogie_file, seed, output_res)
    }

    /// Analyze one raw result returned by the bounded process queue.
    pub fn analyze_boogie_result(
        &self,
        boogie_file: &str,
        seed: usize,
        output_res: std::io::Result<BoogieTaskOutput>,
    ) -> anyhow::Result<BoogieOutput> {
        let args = self.options.get_boogie_command(boogie_file)?;
        debug!("command line: {}", args.iter().join(" "));
        let output = match output_res {
            Err(err) => {
                if err.kind() == std::io::ErrorKind::TimedOut {
                    let err = BoogieError {
                        kind: BoogieErrorKind::Inconclusive,
                        loc: self.env.unknown_loc(),
                        message: format!(
                            "Boogie execution exceeded hard timeout of {}s",
                            self.options.hard_timeout_secs
                        ),
                        notes: vec![],
                        execution_trace: vec![],
                        model: None,
                    };
                    return Ok(BoogieOutput {
                        errors: vec![err],
                        all_output: "".to_string(),
                        has_split_refutation: false,
                    });
                } else {
                    panic!("cannot execute boogie `{:?}`: {}", args, err)
                }
            },
            Ok(out) => out,
        };
        let BoogieTaskOutput {
            output,
            timeout_analysis,
            split_report,
            printed,
            ..
        } = output;
        if self.options.num_instances > 1 {
            debug!("Boogie instance with seed {} finished first", seed);
        }

        debug!("analyzing boogie output");
        let out = String::from_utf8_lossy(&output.stdout).to_string();
        let err = String::from_utf8_lossy(&output.stderr).to_string();
        // Boogie prints a few ad-hoc error messages (with exit code 0!), so we have
        // no chance to catch an error until we recognize one of those patterns.
        if out
            .trim()
            .starts_with("Fatal Error: ProverException: Cannot find specified prover")
        {
            return Err(anyhow!(
                "The configured prover `{}` could not be found{}",
                if self.options.use_cvc5 {
                    &self.options.cvc5_exe
                } else {
                    &self.options.z3_exe
                },
                if self.options.use_cvc5 {
                    " (--use-cvc5 is set)"
                } else {
                    ""
                }
            ));
        }
        if !output.status.success() {
            // Exit here with raw output.
            return Err(anyhow!(
                "Boogie error ({}): {}\n\nstderr:\n{}",
                output.status,
                out,
                err
            ));
        }
        if out.trim().starts_with("Unable to monomorphize") {
            return Err(anyhow!("Boogie error: {}\n\nstderr:\n{}", out, err));
        }
        // Boogie output contains the string "errors detected in" whenever parsing,
        // resolution, or type checking errors are discovered.
        if out.contains("errors detected in") {
            return Err(anyhow!(
                "[internal] boogie exited with compilation errors:\n{}",
                out
            ));
        }
        if out.contains("Prover error:") {
            return Err(anyhow!(
                "[internal] boogie exited with prover errors:\n{}",
                out
            ));
        }
        let mut errors = self.extract_errors(
            &out,
            &timeout_analysis,
            boogie_file,
            split_report.as_ref(),
            printed.as_deref(),
        );
        if self.options.stable_test_output {
            // Boogie can emit independent assertion failures in a different
            // order even with one solver core and a fixed seed. Diagnostics
            // are logically unordered, so canonicalize them for baselines.
            canonicalize_errors(&mut errors);
        }
        let has_split_refutation = Self::has_split_refutation(split_report.as_ref(), &errors);
        Ok(BoogieOutput {
            errors,
            all_output: out,
            has_split_refutation,
        })
    }

    /// Calls boogie and analyzes output. Returns whether the run has split procedures and a
    /// refutation, which makes the run an error even beside timeouts.
    pub fn call_boogie_and_verify_output(
        &self,
        boogie_file: &str,
        split_procedures: SplitProcedures,
    ) -> anyhow::Result<bool> {
        let BoogieOutput {
            errors,
            all_output,
            has_split_refutation,
        } = match self.call_boogie(boogie_file, split_procedures) {
            Ok(output) => output,
            Err(err) => {
                self.cleanup_timeout_artifacts(boogie_file);
                return Err(err);
            },
        };
        self.verify_output(boogie_file, errors, all_output)?;
        Ok(has_split_refutation)
    }

    /// Whether a run with split procedures has a refutation: a failed check of a split
    /// procedure, or an assertion failure kept after the failures Boogie printed for
    /// timed-out checks were dropped, in any procedure. Always false without split procedures.
    fn has_split_refutation(split_report: Option<&SplitReport>, errors: &[BoogieError]) -> bool {
        split_report.is_some_and(|report| {
            report.has_failed_check()
                || errors
                    .iter()
                    .any(|error| error.kind == BoogieErrorKind::Assertion)
        })
    }

    /// The status of a run: timeout if it has a timeout or an inconclusive result, unless the
    /// run has split procedures and a refutation, which makes it an error as a printed
    /// counterexample does without splitting.
    fn run_status(errors: &[BoogieError], has_split_refutation: bool) -> BoogieRunStatus {
        if has_split_refutation {
            BoogieRunStatus::Errors
        } else if errors
            .iter()
            .any(|error| error.kind == BoogieErrorKind::Inconclusive)
        {
            BoogieRunStatus::Timeout
        } else if errors.is_empty() {
            BoogieRunStatus::Ok
        } else {
            BoogieRunStatus::Errors
        }
    }

    /// Analyze and report one result returned by the bounded process queue.
    pub fn analyze_and_verify_output(
        &self,
        boogie_file: &str,
        seed: usize,
        output_res: std::io::Result<BoogieTaskOutput>,
    ) -> anyhow::Result<BoogieRunStatus> {
        let BoogieOutput {
            errors,
            all_output,
            has_split_refutation,
        } = match self.analyze_boogie_result(boogie_file, seed, output_res) {
            Ok(output) => output,
            Err(err) => {
                self.cleanup_timeout_artifacts(boogie_file);
                return Err(err);
            },
        };
        let status = Self::run_status(&errors, has_split_refutation);
        self.verify_output(boogie_file, errors, all_output)?;
        Ok(status)
    }

    fn verify_output(
        &self,
        boogie_file: &str,
        errors: Vec<BoogieError>,
        all_output: String,
    ) -> anyhow::Result<()> {
        let boogie_log_file = self.options.get_boogie_log_file(boogie_file);
        let log_file_existed = std::path::Path::new(&boogie_log_file).exists();
        debug!("writing boogie log to {}", boogie_log_file);
        fs::write(&boogie_log_file, all_output)?;

        for error in &errors {
            self.add_error(error);
        }

        self.cleanup_timeout_artifacts(boogie_file);

        if !log_file_existed && !self.options.keep_artifacts {
            std::fs::remove_file(boogie_log_file).unwrap_or_default();
        }

        Ok(())
    }

    /// Helper to add a boogie error as a codespan Diagnostic.
    fn add_error(&self, error: &BoogieError) {
        // Create the error
        let label = Label::primary(error.loc.file_id(), error.loc.span());
        let mut diag = Diagnostic::error()
            .with_message(error.message.clone())
            .with_labels(vec![label]);

        // Now add trace diagnostics.
        if error.kind.is_from_verification() && !error.execution_trace.is_empty() {
            let mut display = vec![];
            let mut last_loc = self.env.unknown_loc();
            let mut abort_in_progress = None;
            let print_loc = |loc: &Loc, last_loc: &mut Loc, display: &mut Vec<String>| {
                let info = if let Some(fun) = self.env.get_enclosing_function(loc) {
                    let spec_suffix = if let Some(spec_loc) = &fun.get_spec().loc {
                        if spec_loc.is_enclosing(loc) {
                            " (spec)"
                        } else {
                            ""
                        }
                    } else {
                        ""
                    };
                    format!(
                        ": {}{}",
                        fun.get_name().display(self.env.symbol_pool()),
                        spec_suffix
                    )
                } else {
                    "".to_string()
                };
                // Brute-force filter out "at" entries which look alike. This is cheaper than
                // avoiding producing them, because of the step of converting locations to line
                // numbers.
                let display_str =
                    format!("    {}{}", loc.display_file_name_and_line(self.env), info);
                if (display.is_empty() || display[display.len() - 1] != display_str)
                    && !display_str.contains("<internal>")
                {
                    display.push(display_str);
                }
                *last_loc = loc.clone();
            };

            let mut subexp_map = BTreeMap::new();
            let mut global_mem_map = BTreeMap::new();
            for entry in &error.execution_trace {
                use TraceEntry::*;
                if abort_in_progress.is_some() && !matches!(entry, Exp(..)) {
                    // Once abort happened, only allow expression traces.
                    continue;
                }
                match entry {
                    AtLocation(loc) => {
                        if loc != &last_loc {
                            print_loc(loc, &mut last_loc, &mut display);
                        }
                    },
                    Temporary(fun, idx, value) if error.model.is_some() => {
                        let fun_env = self.env.get_function(*fun);
                        let fun_target = self
                            .targets
                            .get_target(&fun_env, &FunctionVariant::Baseline);
                        if *idx < fun_target.get_local_count() {
                            let var_name = fun_target
                                .get_local_name(*idx)
                                .display(self.env.symbol_pool())
                                .to_string();
                            let var_name =
                                if self.options.stable_test_output && var_name.contains('$') {
                                    // Redact the name.
                                    // TODO(wrwg): There is some non-determinism in how the Move compiler
                                    //   generates temporaries resulting from if-expressions. They also
                                    //   happen with the assert-builtin, which the compilers maps to an if.
                                    //   We should fix those in the Move compiler instead of working around her.
                                    "<redacted>".to_string()
                                } else {
                                    var_name
                                };
                            let ty = fun_target.get_local_type(*idx);
                            let pretty =
                                value.pretty_or_raw(self, error.model.as_ref().unwrap(), ty);
                            display.extend(self.make_trace_entry(var_name, pretty));
                        }
                    },
                    Result(fun, idx, value) if error.model.is_some() => {
                        let fun_env = self.env.get_function(*fun);
                        let fun_target = self
                            .targets
                            .get_target(&fun_env, &FunctionVariant::Baseline);
                        let n = fun_target.get_return_count();
                        if *idx < n {
                            let var_name = if n > 1 {
                                format!("result_{}", idx.saturating_add(1))
                            } else {
                                "result".to_string()
                            };
                            let ty = fun_target.get_return_type(*idx);
                            let pretty =
                                value.pretty_or_raw(self, error.model.as_ref().unwrap(), &ty);
                            display.extend(self.make_trace_entry(var_name, pretty));
                        }
                    },
                    Abort(_, value) => {
                        display.push("        ABORTED".to_string());
                        abort_in_progress = Some((last_loc.clone(), value));
                    },
                    Exp(node_id, value) => {
                        let loc = self.env.get_node_loc(*node_id);
                        if loc != last_loc {
                            print_loc(&loc, &mut last_loc, &mut display);
                        }
                        let ty = self.env.get_node_type(*node_id);
                        let value = value.pretty_or_raw(self, error.model.as_ref().unwrap(), &ty);
                        let exp_str = self.get_abbreviated_source(*node_id);
                        display.extend(self.make_trace_entry(exp_str, value));
                    },
                    SubExp(node_id, value) => {
                        let exp_loc = self.env.get_node_loc(*node_id);
                        if error.loc.is_enclosing(&exp_loc) {
                            // This sub-expression trace is related to the error, remember it.
                            // Notice that if a sub-expression with the same denotation appears
                            // twice we take the latest one. This treatment depends on that the
                            // sub-exp instrumentation in model/spec_translator does not decent
                            // in old expressions; rather it displays the old as an atomic value.
                            // Hence we can assume denotational and semantic equivalence.
                            let loc = self.env.get_node_loc(*node_id);
                            let denotation = self.env.get_source(&loc).unwrap_or("??");
                            subexp_map.insert(denotation.to_string(), (*node_id, value.clone()));
                        }
                    },
                    GlobalMem(node_id, ModelValue::List(elems)) => {
                        // The bytecode track_global_memory takes the form
                        // "($Memory_107864 |T@[Int]Bool!val!2| |T@[Int]$1.DiemTimestamp.CurrentTimeMicroseconds!val!0|)"
                        // so the extracted list has three values where elems[2] is the reference to the model
                        // of the corresponding global memory array while elems[1] is the reference to the array to denote
                        // whether the memory exists
                        if elems.len() == 3 {
                            if let ModelValue::Literal(s) = &elems[2] {
                                global_mem_map.insert(
                                    global_memory_struct_name(s).to_string(),
                                    (*node_id, elems[1].clone(), elems[2].clone()),
                                );
                            }
                        }
                    },
                    InfoLine(info_line) => {
                        // information that should be displayed to the user
                        display.push(format!("    {}", info_line));
                    },
                    _ => {},
                }
            }
            if let Some((abort_loc, value)) = abort_in_progress {
                let code = if let Some(c) = value.extract_i128() {
                    if c == -1 {
                        " with execution failure".to_string()
                    } else {
                        format!(" with code 0x{:X}", c)
                    }
                } else {
                    "".to_string()
                };
                diag = diag.with_labels(vec![Label::secondary(
                    abort_loc.file_id(),
                    abort_loc.span(),
                )
                .with_message(format!("abort happened here{}", code))]);
            }

            // Inject information about sub-expressions of this failure
            if !subexp_map.is_empty() {
                let mut trace_display = std::mem::take(&mut display);
                display.push("Related Bindings: ".to_string());
                for (denotation, (id, value)) in subexp_map {
                    let ty = self.env.get_node_type(id);
                    let pretty = value.pretty_or_raw(self, error.model.as_ref().unwrap(), &ty);
                    display.extend(self.make_trace_entry(denotation, pretty));
                }
                display.push("Execution Trace:".to_string());
                display.append(&mut trace_display)
            }

            // Inject information about the global memory of the function where this failure happens
            if !global_mem_map.is_empty() {
                let mut trace_display = std::mem::take(&mut display);
                display.push("Related Global Memory: ".to_string());
                // Extract the domain information from the model
                // Each memory slot has a corresponding domain flag
                // Print the slot when the flag is set to true
                let domain_info = extract_domain(error.model.as_ref().unwrap());
                for (struct_name_str, (id, domain_value, mem_value)) in global_mem_map {
                    let ty = self.env.get_node_type(id);
                    let pretty = mem_value
                        .pretty_mem(
                            self,
                            &domain_value,
                            &domain_info,
                            error.model.as_ref().unwrap(),
                            &ty,
                        )
                        .unwrap();
                    display.extend(self.make_mem_entry(struct_name_str, pretty));
                }
                display.append(&mut trace_display)
            }

            display.dedup();
            diag = diag.with_notes(display);
        }
        if !error.notes.is_empty() {
            diag = diag.with_notes(error.notes.clone());
        }
        self.env.add_diag(diag);
    }

    fn get_abbreviated_source(&self, node_id: NodeId) -> String {
        let loc = self.env.get_node_loc(node_id);
        let res = if let Ok(src) = self.env.get_source(&loc) {
            let src = src.lines().map(|s| s.trim()).join(" ");
            let l = src.len();
            if l > 70 {
                format!("{} ..", &src[0..67])
            } else {
                src
            }
        } else {
            loc.display(self.env).to_string()
        };
        format!("`{}`", res)
    }

    fn make_trace_entry(&self, var_name: String, value: PrettyDoc) -> Vec<String> {
        self.render(
            PrettyDoc::text(var_name)
                .append(PrettyDoc::space())
                .append(PrettyDoc::text("="))
                .append(PrettyDoc::line().append(value).nest(2).group()),
        )
        .lines()
        .map(|s| "        ".to_string() + s)
        .collect()
    }

    fn make_mem_entry(&self, var_name: String, value: PrettyDoc) -> Vec<String> {
        self.render(
            PrettyDoc::text("Resource name: ".to_string() + &var_name)
                .append(PrettyDoc::space())
                .append(PrettyDoc::line().append(PrettyDoc::text("Values: ")))
                .append(PrettyDoc::line().append(value).nest(2).group()),
        )
        .lines()
        .map(|s| "        ".to_string() + s)
        .collect()
    }

    /// Renders the doc.
    fn render(&self, doc: PrettyDoc) -> String {
        let mut lines = vec![];
        doc.render(70, &mut lines).unwrap();
        String::from_utf8_lossy(&lines).to_string()
    }

    /// Extracts verification errors from Boogie output.
    fn extract_verification_errors(&self, out: &str) -> Vec<BoogieError> {
        let mut errors = vec![];
        let mut at = 0;
        while let Some(cap) = VERIFICATION_DIAG_STARTS.captures(&out[at..]) {
            let inbetween = out[at..at + cap.get(0).unwrap().start()].trim();
            at = usize::saturating_add(at, cap.get(0).unwrap().end());
            let msg = cap.name("msg").unwrap().as_str();

            // Filter diags that we know and will be processed later (e.g., inconclusive).
            // Other unknown diags will be reported as unexpected boogie output.
            if !inbetween.is_empty()
                && !INCONCLUSIVE_DIAG_STARTS.is_match(inbetween)
                && !INCONSISTENCY_DIAG_STARTS.is_match(inbetween)
                && !UNTAGGED_ERROR.is_match(inbetween)
            {
                // This is unexpected text and we report it as an internal error
                errors.push(BoogieError {
                    kind: BoogieErrorKind::Internal,
                    loc: self.env.unknown_loc(),
                    message: format!(
                        "unexpected boogie output: `{} ..`",
                        &inbetween[0..inbetween.len().min(70)]
                    ),
                    notes: vec![],
                    execution_trace: vec![],
                    model: None,
                })
            }

            let args = cap.name("args").unwrap().as_str();
            let loc = self.report_error(self.extract_loc(args), self.env.unknown_loc());
            // A failure printed without an augmented trace or a model must not take those of
            // the next error.
            let out = &out[..error_text_end(out, at)];
            let plain_trace = self.extract_execution_trace(out, &mut at);
            let mut execution_trace = self.extract_augmented_trace(out, &mut at);
            let mut model = Model::new(self);
            if execution_trace.is_empty() {
                execution_trace.push(TraceEntry::InfoLine(format!(
                    "Boogie does not return any augmented executed trace. \
                    See the plain trace below:\n{}",
                    plain_trace.join("\n")
                )))
            } else {
                self.extract_model(&mut model, out, &mut at);
            }

            if msg != "expected to fail" {
                // Only add this if it is not a negative test. We still needed to parse it.
                errors.push(BoogieError {
                    kind: BoogieErrorKind::Assertion,
                    loc,
                    message: msg.to_string(),
                    notes: vec![],
                    execution_trace,
                    model: if model.is_empty() { None } else { Some(model) },
                });
            }
        }
        errors
    }

    /// Reports Boogie errors without an `assert_failed` message: a call past the inlining depth,
    /// or a rejection of the generated code. Each is located at the last source position of its
    /// trace.
    /// Any error still unaccounted for in Boogie's summary is reported without a location.
    /// Returns with each error where it was printed if it is a failed assertion.
    fn extract_untagged_errors(
        &self,
        out: &str,
    ) -> (Vec<BoogieError>, Vec<Option<UntaggedFailure>>) {
        const HINT: &str = "this is usually a recursive call, direct or through function \
            values, to a function that is not opaque (mark it `pragma opaque` and give it a \
            specification)";
        let mut errors = vec![];
        let mut failures = vec![];
        for (untagged, failure) in UNTAGGED_ERROR
            .captures_iter(out)
            .zip(untagged_failures(out))
        {
            let boogie_msg = untagged["msg"].trim();
            let mut at = untagged.get(0).unwrap().end();
            let out = &out[..error_text_end(out, at)];
            self.extract_execution_trace(out, &mut at);
            let execution_trace = self.extract_augmented_trace(out, &mut at);
            let loc = execution_trace
                .iter()
                .rev()
                .find_map(|entry| match entry {
                    TraceEntry::AtLocation(loc) => Some(loc.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| self.env.unknown_loc());
            // An assertion without a message is the inlining-depth check; any other untagged
            // error means Boogie rejected the encoding.
            let (kind, message) = if boogie_msg.contains(UNPROVED_ASSERTION) {
                (
                    BoogieErrorKind::Assertion,
                    format!("verification failed: {}; {}", boogie_msg, HINT),
                )
            } else {
                (
                    BoogieErrorKind::Internal,
                    format!("boogie rejected the generated code: {}", boogie_msg),
                )
            };
            failures.push((kind == BoogieErrorKind::Assertion).then_some(failure));
            errors.push(BoogieError {
                kind,
                loc,
                message,
                notes: vec![],
                execution_trace,
                model: None,
            });
        }
        let reported: usize = ERROR_COUNT
            .captures(out)
            .and_then(|cap| cap[1].parse().ok())
            .unwrap_or(0);
        let extracted = VERIFICATION_DIAG_STARTS.find_iter(out).count() + errors.len();
        if reported > extracted {
            errors.push(BoogieError {
                kind: BoogieErrorKind::Internal,
                loc: self.env.unknown_loc(),
                message: format!(
                    "boogie reported {} error(s) that could not be extracted",
                    reported - extracted
                ),
                notes: vec![],
                execution_trace: vec![],
                model: None,
            });
            failures.push(None);
        }
        (errors, failures)
    }

    fn report_error<A>(&self, res: Result<A, ModelParseError>, default: A) -> A {
        match res {
            Ok(a) => a,
            Err(ModelParseError(s)) => {
                warn!("[boogie model] {}", s);
                default
            },
        }
    }

    /// Extracts the model.
    fn extract_model(&self, model: &mut Model, out: &str, at: &mut usize) {
        static MODEL_REGION: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r"(?m)^\*\*\* MODEL$(?P<mod>(?s:.)*?^\*\*\* END_MODEL$)").unwrap()
        });

        if let Some(cap) = MODEL_REGION.captures(&out[*at..]) {
            *at = usize::saturating_add(*at, cap.get(0).unwrap().end());

            // Cuts out the state info block which is not used currently.
            let re = Regex::new(r"(?m)\*\*\* STATE(?s:.)*?\*\*\* END_STATE\n").unwrap();
            let remnant = re.replace(cap.name("mod").unwrap().as_str(), "");

            match model.parse(self, remnant.as_ref()) {
                Ok(_) => {},
                Err(parse_error) => {
                    let context_module = self
                        .env
                        .symbol_pool()
                        .string(self.env.get_modules().last().unwrap().get_name().name());
                    warn!(
                        "[boogie model] failed to parse boogie model (module context `{}`): {}",
                        context_module, parse_error.0
                    );
                },
            }
        }
    }

    /// Extracts the plain execution trace.
    fn extract_execution_trace(&self, out: &str, at: &mut usize) -> Vec<String> {
        static TRACE_START: Lazy<Regex> =
            Lazy::new(|| Regex::new(r"(?m)^Execution trace:\s*$").unwrap());
        static TRACE_ENTRY: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r"^\s+(?P<name>[^(]+)\((?P<args>[^)]*)\): (?P<value>.*)\n").unwrap()
        });
        let mut result = vec![];
        if let Some(m) = TRACE_START.find(&out[*at..]) {
            *at = usize::saturating_add(*at, m.end());
            while let Some(cap) = TRACE_ENTRY.captures(&out[*at..]) {
                *at = usize::saturating_add(*at, cap.get(0).unwrap().end());
                let name = cap.name("name").unwrap().as_str();
                let args = cap.name("args").unwrap().as_str();
                let value = cap.name("value").unwrap().as_str();
                result.push(format!("{}({}): {}", name, args, value))
            }
        }
        result
    }

    /// Extracts augmented execution trace.
    fn extract_augmented_trace(&self, out: &str, at: &mut usize) -> Vec<TraceEntry> {
        static TRACE_START: Lazy<Regex> =
            Lazy::new(|| Regex::new(r"(?m)^Augmented execution trace:\s*$").unwrap());
        static TRACE_ENTRY: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r"^\s*\$(?P<name>[a-zA-Z_]+)\((?P<args>[^)]*)\)(:(?P<value>.*))?\n").unwrap()
        });
        let mut result = vec![];
        if let Some(m) = TRACE_START.find(&out[*at..]) {
            *at = usize::saturating_add(*at, m.end());
            while let Some(cap) = TRACE_ENTRY.captures(&out[*at..]) {
                *at = usize::saturating_add(*at, cap.get(0).unwrap().end());
                let name = cap.name("name").unwrap().as_str();
                let args = cap.name("args").unwrap().as_str();
                let value = cap.name("value").map(|m| m.as_str());
                match self.extract_augmented_entry(name, args, value) {
                    Ok(entry) => {
                        result.push(entry);
                    },
                    Err(parse_error) => {
                        let context_module = self
                            .env
                            .symbol_pool()
                            .string(self.env.get_modules().last().unwrap().get_name().name());
                        warn!(
                            "[boogie model] failed to parse augmented execution trace (module context `{}`): {}",
                            context_module, parse_error.0
                        );
                    },
                }
            }
        }
        result
    }

    fn extract_augmented_entry(
        &self,
        name: &str,
        args: &str,
        value: Option<&str>,
    ) -> Result<TraceEntry, ModelParseError> {
        match name {
            "at" => Ok(TraceEntry::AtLocation(self.extract_loc(args)?)),
            "track_local" => {
                let (fun, idx) = self.extract_fun_and_index(args)?;
                let value = self.extract_value(value)?;
                Ok(TraceEntry::Temporary(fun, idx, value))
            },
            "track_return" => {
                let (fun, idx) = self.extract_fun_and_index(args)?;
                let value = self.extract_value(value)?;
                Ok(TraceEntry::Result(fun, idx, value))
            },
            "track_abort" => {
                let fun = self.extract_fun(args)?;
                let value = self.extract_value(value)?;
                Ok(TraceEntry::Abort(fun, value))
            },
            "track_exp" => {
                let node_id = self.extract_node_id(args)?;
                let value = self.extract_value(value)?;
                Ok(TraceEntry::Exp(node_id, value))
            },
            "track_exp_sub" => {
                let node_id = self.extract_node_id(args)?;
                let value = self.extract_value(value)?;
                Ok(TraceEntry::SubExp(node_id, value))
            },
            "track_global_mem" => {
                let node_id = self.extract_node_id(args)?;
                let value = self.extract_value(value)?;
                Ok(TraceEntry::GlobalMem(node_id, value))
            },
            "info" => match value {
                Some(info_line) => Ok(TraceEntry::InfoLine(info_line.trim().to_string())),
                None => Ok(TraceEntry::InfoLine("".to_string())),
            },
            _ => Err(ModelParseError::new(&format!(
                "unrecognized augmented trace entry `{}`",
                name
            ))),
        }
    }

    fn extract_node_id(&self, args: &str) -> Result<NodeId, ModelParseError> {
        let index = args.parse::<usize>()?;
        self.env
            .index_to_node_id(index)
            .ok_or_else(|| ModelParseError::new("undefined node id"))
    }

    fn extract_loc(&self, args: &str) -> Result<Loc, ModelParseError> {
        let elems = args.split(',').collect_vec();
        if elems.len() == 3 {
            let file_idx = elems[0].parse::<u16>()?;
            let start = elems[1].parse::<u32>()?;
            let end = elems[2].parse::<u32>()?;
            let file_id = self.env.file_idx_to_id(file_idx);
            let loc = Loc::new(file_id, Span::new(start, end));
            Ok(loc)
        } else {
            Err(ModelParseError("invalid location triple".to_string()))
        }
    }

    fn extract_fun(&self, args: &str) -> Result<QualifiedId<FunId>, ModelParseError> {
        let elems = args.split(',').collect_vec();
        if elems.len() == 2 {
            let module_idx = elems[0].parse::<usize>()?;
            index_range_check(self.env.get_module_count())(module_idx)?;
            let module_env = self.env.get_module(ModuleId::new(module_idx));
            let fun_idx = elems[1].parse::<u16>()?;
            if let Some(fun_id) =
                module_env.try_get_function_id(FunctionDefinitionIndex::new(fun_idx))
            {
                return Ok(module_env.get_id().qualified(fun_id));
            }
        }
        Err(ModelParseError("invalid function id".to_string()))
    }

    fn extract_fun_and_index(
        &self,
        args: &str,
    ) -> Result<(QualifiedId<FunId>, usize), ModelParseError> {
        let elems = args.split(',').collect_vec();
        if elems.len() == 3 {
            let fun = self.extract_fun(&elems[0..2].join(","))?;
            let idx = elems[2].parse::<usize>()?;
            return Ok((fun, idx));
        }
        Err(ModelParseError("invalid function id and index".to_string()))
    }

    fn extract_value(&self, value: Option<&str>) -> Result<ModelValue, ModelParseError> {
        let input = value.unwrap_or("");
        if !input.is_empty() {
            let mut parser = ModelParser { input, at: 0 };
            parser.parse_value()
        } else {
            Ok(ModelValue::error())
        }
    }

    /// Extracts inconclusive (timeout) errors, except those of the `skipped` procedures.
    fn extract_inconclusive_errors(
        &self,
        out: &str,
        timeout_analysis: &[RawTimeoutAnalysis],
        boogie_file: &str,
        skipped: &BTreeSet<String>,
    ) -> Vec<BoogieError> {
        INCONCLUSIVE_DIAG_STARTS
            .captures_iter(out)
            .filter_map(|cap| {
                let str = cap.name("str").unwrap().as_str();
                let msg = cap.get(0).unwrap().as_str();
                let procedure = TIMEOUT_PROCEDURE
                    .captures(msg)
                    .and_then(|capture| capture.name("procedure"))
                    .map(|procedure| normalize_vc_id(procedure.as_str()));
                if str.contains("$verify_inconsistency") {
                    // Masks the timeout from the negative test for the inconsistency checking, and
                    // skips the error report of this instance.
                    None
                } else if procedure
                    .as_ref()
                    .is_some_and(|procedure| skipped.contains(procedure))
                {
                    None
                } else {
                    let line = cap.name("line").unwrap().as_str();
                    let col = cap.name("col").unwrap().as_str();
                    let lower_msg = msg.to_ascii_lowercase();
                    let loc = self
                        .get_loc_from_pos(make_position(line, col))
                        .unwrap_or_else(|| self.env.unknown_loc());
                    Some(BoogieError {
                        kind: BoogieErrorKind::Inconclusive,
                        loc,
                        message: if lower_msg.contains("out of resource")
                            || lower_msg.contains("timed out")
                        {
                            self.timeout_message()
                        } else {
                            INCONCLUSIVE.to_string()
                        },
                        notes: if self.options.timeout_analysis {
                            render_notes(
                                timeout_analysis,
                                procedure.as_deref(),
                                self.env,
                                self.writer,
                                boogie_file,
                                self.options.stable_test_output,
                            )
                        } else {
                            vec![]
                        },
                        execution_trace: vec![],
                        model: None,
                    })
                }
            })
            .collect_vec()
    }

    /// Extracts inconsistency errors.
    fn extract_inconsistency_errors(&self, out: &str) -> Vec<BoogieError> {
        INCONSISTENCY_DIAG_STARTS
            .captures_iter(out)
            .map(|cap| {
                let args = cap.name("args").unwrap().as_str();
                let loc = self.report_error(self.extract_loc(args), self.env.unknown_loc());
                BoogieError {
                    kind: BoogieErrorKind::Inconsistency,
                    loc,
                    message: "there is an inconsistent assumption in the function, which may allow any post-condition (including false) to be proven".to_string(),
                    notes: vec![],
                    execution_trace: vec![],
                    model: None,
                }
            })
            .collect_vec()
    }

    /// Extracts all errors from Boogie's output and, for procedures checked one assertion at a
    /// time, from Boogie's report on them.
    fn extract_errors(
        &self,
        out: &str,
        timeout_analysis: &[RawTimeoutAnalysis],
        boogie_file: &str,
        split_report: Option<&SplitReport>,
        printed: Option<&[PrintedFailure]>,
    ) -> Vec<BoogieError> {
        let mut errors = self.extract_verification_errors(out);
        let program = split_report.map(|_| self.writer.process_result(|text| text.to_string()));
        let lines = program.as_deref().map(ProgramLines::new);
        // Classified by the run unless it could not read the Boogie file; this is its text.
        let classified_here;
        let classified = match (split_report, printed, &program) {
            (Some(report), None, Some(program)) => {
                classified_here = classify_printed_failures(report, program, out);
                &classified_here
            },
            _ => printed.unwrap_or_default(),
        };
        let printed = Self::line_up(classified, &errors);
        let (untagged, untagged_at) = self.extract_untagged_errors(out);
        errors.extend(untagged);
        self.add_inconclusive_errors(
            out,
            timeout_analysis,
            boogie_file,
            split_report.zip(lines.as_ref()),
            &printed,
            &untagged_at,
            &mut errors,
        );
        errors.extend(self.extract_inconsistency_errors(out));
        errors
    }

    /// The `printed` failures that are reported, lined up with the `errors` read from Boogie's
    /// output, which come in the same order. None if they do not line up: then no printed
    /// failure is taken for that of a timed-out check, and none is placed in a procedure.
    fn line_up<'a>(
        printed: &'a [PrintedFailure],
        errors: &[BoogieError],
    ) -> Vec<&'a PrintedFailure> {
        let reported = printed
            .iter()
            .filter(|failure| !failure.is_expected_to_fail())
            .collect_vec();
        let lined_up = reported.len() == errors.len()
            && reported.iter().zip(errors).all(|(failure, error)| {
                error.kind == BoogieErrorKind::Assertion
                    && tag_message(&failure.tag) == Some(error.message.as_str())
            });
        if lined_up {
            reported
        } else {
            vec![]
        }
    }

    /// Adds the timeouts and inconclusive results to the `errors` extracted from Boogie's
    /// output, with the split report and the lines of the program if the run has split
    /// procedures. The first errors are the `printed` failures, lined up; the last ones are
    /// the untagged errors, with `untagged_at` where each was printed if it is a failure.
    fn add_inconclusive_errors(
        &self,
        out: &str,
        timeout_analysis: &[RawTimeoutAnalysis],
        boogie_file: &str,
        split: Option<(&SplitReport, &ProgramLines)>,
        printed: &[&PrintedFailure],
        untagged_at: &[Option<UntaggedFailure>],
        errors: &mut Vec<BoogieError>,
    ) {
        let split_report = split.map(|(report, _)| report);
        let reported = match split {
            Some((report, lines)) => self.add_split_check_errors(
                report,
                lines,
                timeout_analysis,
                boogie_file,
                printed,
                untagged_at,
                errors,
            ),
            None => BTreeSet::new(),
        };
        // A printed timeout is replaced only where the report's checks gave diagnostics.
        errors.extend(self.extract_inconclusive_errors(
            out,
            timeout_analysis,
            boogie_file,
            &reported,
        ));
        if let Some(report) = split_report {
            self.add_split_procedure_errors(report, &reported, errors);
        }
    }

    fn timeout_message(&self) -> String {
        format!(
            "verification out of resources/timeout (timeout set to {}s)",
            self.options.vc_timeout
        )
    }

    /// Reports the checks of split procedures that are not valid. Boogie prints a check that
    /// runs out of time or is undecided as a failed assertion without a model, or prints
    /// nothing for it when another check of the procedure failed; such a check is reported
    /// as a timeout or as inconclusive instead. A failed check that Boogie printed no error for
    /// is reported as not verified. Checks of inconsistency procedures are not reported, as
    /// their timeouts are not. Returns the procedures that got a diagnostic here.
    fn add_split_check_errors(
        &self,
        report: &SplitReport,
        lines: &ProgramLines,
        timeout_analysis: &[RawTimeoutAnalysis],
        boogie_file: &str,
        printed: &[&PrintedFailure],
        untagged_at: &[Option<UntaggedFailure>],
        errors: &mut Vec<BoogieError>,
    ) -> BTreeSet<String> {
        // The `printed` failure of a timed-out or undecided check is dropped. Every check that
        // is not valid then has exactly one diagnostic.
        let Some(outcomes) = &report.outcomes else {
            return BTreeSet::new();
        };
        // (check, procedure, location of the condition, message of the condition, position of
        // the condition in the Boogie file, outcome)
        let mut checks = vec![];
        for (procedure, outcome) in outcomes {
            let procedure_loc = &report.procedures[procedure].loc;
            for check in &outcome.checks {
                if check.outcome == CheckOutcome::Valid {
                    continue;
                }
                let id = checks.len();
                if check.assertions.is_empty() {
                    checks.push((
                        id,
                        procedure,
                        procedure_loc.clone(),
                        None,
                        None,
                        check.outcome,
                    ));
                }
                for &(line, col) in &check.assertions {
                    let loc = lines
                        .line_start(line)
                        .and_then(|start| {
                            self.writer
                                .get_source_location(ByteIndex((start + col as usize) as u32))
                        })
                        .unwrap_or_else(|| procedure_loc.clone());
                    // The message is not in the source map; it is in the assertion's tag.
                    let message = lines
                        .assertion_tag(line)
                        .and_then(|tag| tag_message(&tag).map(str::to_string));
                    checks.push((
                        id,
                        procedure,
                        loc,
                        message,
                        Some((line, col)),
                        check.outcome,
                    ));
                }
            }
        }
        let first_untagged = errors.len().saturating_sub(untagged_at.len());
        // The procedures (if known) and positions of the untagged failures that are kept.
        let mut kept_untagged = vec![];
        // A printed error's procedure is unknown for untagged errors and when not lined up.
        let mut kept_procedures = vec![];
        for (index, error) in std::mem::take(errors).into_iter().enumerate() {
            let failure = printed.get(index);
            if failure.is_some_and(|failure| failure.kind == PrintedKind::TimeoutEcho) {
                continue;
            }
            if let Some(Some(untagged)) = index
                .checked_sub(first_untagged)
                .and_then(|i| untagged_at.get(i))
            {
                let procedure = untagged.procedure(report, lines);
                if untagged.is_echo(report, procedure) {
                    continue;
                }
                kept_untagged.push((procedure, untagged.position));
            }
            kept_procedures.push(failure.and_then(|failure| failure.procedure.clone()));
            errors.push(error);
        }
        let printed = errors.len();
        // A failed check is reported if a printed error of its procedure, or of an unknown one,
        // has the condition of one of its assertions.
        let reported_checks =
            checks
                .iter()
                .filter(|(_, procedure, loc, message, position, outcome)| {
                    *outcome == CheckOutcome::Invalid
                        && match message {
                            Some(message) => errors.iter().zip(&kept_procedures).any(
                                |(error, error_procedure)| {
                                    error_procedure.as_ref().is_none_or(|p| p == *procedure)
                                        && same_place(&error.loc, loc)
                                        && &error.message == message
                                },
                            ),
                            None => kept_untagged.iter().any(|(untagged_procedure, at)| {
                                *position == Some(*at)
                                    && untagged_procedure.is_none_or(|p| p == procedure.as_str())
                            }),
                        }
                })
                .map(|(id, ..)| *id)
                .collect::<BTreeSet<_>>();
        let mut reported = BTreeSet::new();
        let mut notes_of = BTreeSet::new();
        // A failed check with several conditions (a loop invariant's two cases, say) is reported
        // once, at its first condition: which one fails is not known.
        let mut conditions_of: BTreeMap<usize, usize> = BTreeMap::new();
        for (id, ..) in &checks {
            *conditions_of.entry(*id).or_default() += 1;
        }
        let mut failed_reported = BTreeSet::new();
        for (id, procedure, loc, _, _, outcome) in checks {
            if report.procedures[procedure].inconsistency {
                continue;
            }
            let (kind, diagnostic) = match outcome {
                CheckOutcome::Valid => continue,
                CheckOutcome::Invalid if reported_checks.contains(&id) => continue,
                CheckOutcome::Invalid if !failed_reported.insert(id) => continue,
                CheckOutcome::Invalid if conditions_of[&id] > 1 => (
                    BoogieErrorKind::Assertion,
                    SPLIT_FAILED_CONDITIONS.to_string(),
                ),
                CheckOutcome::Invalid => (BoogieErrorKind::Assertion, SPLIT_FAILED.to_string()),
                CheckOutcome::Inconclusive => {
                    (BoogieErrorKind::Inconclusive, INCONCLUSIVE.to_string())
                },
                CheckOutcome::OutOfResources => {
                    (BoogieErrorKind::Inconclusive, self.timeout_message())
                },
            };
            reported.insert(procedure.clone());
            if errors[printed..]
                .iter()
                .any(|error| same_place(&error.loc, &loc) && error.message == diagnostic)
            {
                continue;
            }
            // The timeout analysis replays the procedure's timed-out checks together, so its notes
            // go with the first of them only.
            let notes = if outcome == CheckOutcome::OutOfResources
                && self.options.timeout_analysis
                && notes_of.insert(procedure)
            {
                render_notes(
                    timeout_analysis,
                    Some(&normalize_vc_id(procedure)),
                    self.env,
                    self.writer,
                    boogie_file,
                    self.options.stable_test_output,
                )
            } else {
                vec![]
            };
            errors.push(BoogieError {
                kind,
                loc,
                message: diagnostic,
                notes,
                execution_trace: vec![],
                model: None,
            });
        }
        reported
    }

    /// Invariant: a split procedure is accepted only if its outcome is correct and every
    /// check is valid. Reports a procedure whose outcome is not correct and that has no
    /// diagnostic from its checks and no failed check, at the procedure.
    fn add_split_procedure_errors(
        &self,
        report: &SplitReport,
        reported: &BTreeSet<String>,
        errors: &mut Vec<BoogieError>,
    ) {
        for (procedure, outcome) in report.outcomes.iter().flatten() {
            let split = &report.procedures[procedure];
            if split.inconsistency
                || outcome.outcome == ProcedureOutcome::Correct
                || reported.contains(procedure)
                || outcome
                    .checks
                    .iter()
                    .any(|check| check.outcome != CheckOutcome::Valid)
            {
                continue;
            }
            let message = match outcome.outcome {
                ProcedureOutcome::OutOfResources => self.timeout_message(),
                _ => INCONCLUSIVE.to_string(),
            };
            if errors.iter().any(|error| {
                error.kind == BoogieErrorKind::Inconclusive
                    && same_place(&error.loc, &split.loc)
                    && error.message == message
            }) {
                continue;
            }
            errors.push(BoogieError {
                kind: BoogieErrorKind::Inconclusive,
                loc: split.loc.clone(),
                message,
                notes: vec![],
                execution_trace: vec![],
                model: None,
            });
        }
    }

    /// Gets the code byte index and source location (if available) from a target line/column
    /// position.
    fn get_loc_from_pos(&self, pos: Location) -> Option<Loc> {
        let index = self
            .writer
            .get_output_byte_index(pos.line, pos.column)
            .unwrap_or(ByteIndex(0));
        self.writer.get_source_location(index)
    }
}

fn canonicalize_errors(errors: &mut [BoogieError]) {
    errors.sort_by(|left, right| {
        left.loc
            .cmp(&right.loc)
            .then_with(|| left.message.cmp(&right.message))
    });
}

/// Creates a position (line/column pair) from strings which are known to consist only of digits.
fn make_position(line_str: &str, col_str: &str) -> Location {
    // This will crash on overflow.
    let mut line = line_str.parse::<u32>().unwrap();
    let col = col_str.parse::<u32>().unwrap();
    if line > 0 {
        line = u32::saturating_sub(line, 1);
    }
    Location::new(LineIndex(line), ColumnIndex(col))
}

/// Take the qualified struct name out of a global-memory model literal. It runs
/// from the first name separator to the model-value marker, so
/// `|T@[Int]$1.DiemTimestamp.CurrentTimeMicroseconds!val!0|` yields
/// `DiemTimestamp.CurrentTimeMicroseconds`, dropping the leading address
/// component. This is display-only, so fall back to the whole literal rather
/// than failing when either marker is absent or out of order.
fn global_memory_struct_name(literal: &str) -> &str {
    match (literal.find('.'), literal.find('!')) {
        (Some(dot), Some(bang)) if dot < bang => &literal[dot + 1..bang],
        _ => literal,
    }
}

fn deduct_table_name(map_key: &str) -> Option<String> {
    // The generic representation of map keys is `|T@[Int]<X>!val!0` where `<X>` is the
    // vector element type.
    let i = map_key.find(']')?;
    let j = map_key.find('!')?;
    let suffix = &map_key[i + 1..j];
    Some(format!("Select__T@[Int]{}_", suffix))
}

fn deduct_update_table_name(map_key: &str) -> Option<String> {
    let i = map_key.find(']')?;
    let j = map_key.find('!')?;
    let suffix = &map_key[i + 1..j];
    Some(format!("Store__T@[Int]{}_", suffix))
}

/// Transpose the domain map in the model by aggregating values in it by the key into a standalone map
fn create_domain_map(
    model_map: &BTreeMap<ModelValue, ModelValue>,
    update_map_opt: Option<&BTreeMap<ModelValue, ModelValue>>,
) -> Option<(
    BTreeMap<ModelValue, BTreeMap<usize, bool>>,
    Option<ModelValue>,
    bool,
)> {
    let mut map: BTreeMap<ModelValue, BTreeMap<usize, bool>> = BTreeMap::new();

    let mut default_domain = None;

    let mut insert_map = |elems: &Vec<ModelValue>, val: &ModelValue| -> Option<()> {
        map.entry(elems[0].clone()).or_default();
        map.get_mut(&elems[0])
            .unwrap()
            .insert(elems[1].extract_number()?, extract_bool(val)?);
        Some(())
    };

    // Each entry in model_map takes the form:
    // key: |T@[Int]Bool!val!3| 153
    // value: true
    // elems[1] is the index of the array
    // value represents whether the memory indexed by elems[1] exists
    let mut default = false;
    for (key, value) in model_map {
        if let ModelValue::List(elems) = key {
            if elems.len() == 2 {
                insert_map(elems, value);
            }
        } else if let ModelValue::Literal(_) = key {
            default = extract_bool(value)?;
        }
    }

    // Each entry in update_map takes the form:
    // |T@[Int]Bool!val!2| 0 true -> |T@[Int]Bool!val!3|
    // else -> |T@[Int]Bool!val!3|
    if let Some(update_map) = update_map_opt {
        for (key, value) in update_map {
            if let ModelValue::List(elems) = key {
                if elems.len() == 3 {
                    insert_map(elems, &elems[2]);
                }
            } else {
                default_domain = Some(value.clone());
            }
        }
    }

    // map: mapping from memory slot to the domain flag
    // default_domain: used when the slot is not in the domain map, extracted from the update_map
    // default: default value in the domain map
    Some((map, default_domain, default))
}

/// Extract domain from the model
fn extract_domain(
    model: &Model,
) -> Option<(
    BTreeMap<ModelValue, BTreeMap<usize, bool>>,
    Option<ModelValue>,
    bool,
)> {
    let domain_table_name = "]Bool!".to_string();

    // Retrieve the domain map in the model
    let domain_map = model
        .vars
        .get(&ModelValue::literal(&deduct_table_name(
            &domain_table_name,
        )?))?
        .extract_map()?;

    // Retrieve update of the domain map in the model
    let domain_update_map_opt = model
        .vars
        .get(&ModelValue::literal(&deduct_update_table_name(
            &domain_table_name,
        )?))
        .and_then(|update_map| update_map.extract_map());

    create_domain_map(domain_map, domain_update_map_opt)
}

/// extract boolean value from ModelValue
fn extract_bool(value: &ModelValue) -> Option<bool> {
    let bool_value = value.extract_literal()?;
    if bool_value == "true" {
        Some(true)
    } else if bool_value == "false" {
        Some(false)
    } else {
        None
    }
}

// -----------------------------------------------
// # Boogie Model Analysis

/// Represents a boogie model.
#[derive(Debug)]
pub struct Model {
    vars: BTreeMap<ModelValue, ModelValue>,
    vector_theory: VectorTheory,
}

impl Model {
    /// Create a new model.
    fn new(wrapper: &BoogieWrapper<'_>) -> Self {
        Model {
            vars: Default::default(),
            vector_theory: wrapper.options.vector_theory,
        }
    }

    fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }

    /// Parses the given string into a model. The string is expected to end with MODULE_END_MARKER.
    fn parse(&mut self, _wrapper: &BoogieWrapper<'_>, input: &str) -> Result<(), ModelParseError> {
        let mut model_parser = ModelParser { input, at: 0 };
        model_parser
            .parse_map()
            .and_then(|m| {
                model_parser.expect(MODEL_END_MARKER)?;
                Ok(m)
            })
            .and_then(|m| match m {
                ModelValue::Map(vars) => {
                    self.vars.extend(vars);
                    Ok(())
                },
                _ => Err(ModelParseError("expected ModelValue::Map".to_string())),
            })
    }
}

/// Represents a model value.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ModelValue {
    Literal(String),
    List(Vec<ModelValue>),
    Map(BTreeMap<ModelValue, ModelValue>),
}

/// Represents a spare representation of a model value vector.
#[derive(Debug)]
pub struct ModelValueVector {
    /// The size of the vector.
    size: usize,
    /// Those indices 0..size which have a value appear here.
    values: BTreeMap<usize, ModelValue>,
    /// Others in this range have assigned this value.
    default: ModelValue,
}

#[derive(Debug)]
pub struct ModelValueTable {
    /// The known keys. This might be more than we know a value for.
    keys: BTreeSet<usize>,
    /// The known value assignments
    values: BTreeMap<usize, ModelValue>,
    /// Whether the table is open, i.e. has more entries than the model determined.
    open: bool,
}

impl ModelValue {
    /// Makes a literal from a str.
    fn literal(s: &str) -> ModelValue {
        ModelValue::Literal(s.to_string())
    }

    // Makes an error value.
    fn error() -> ModelValue {
        ModelValue::List(vec![ModelValue::literal("Error")])
    }

    /// Extracts a vector from its representation.
    ///
    /// If the representation uses arrays it is defined by `(Vec* map_key size)`. The function
    /// follows indirections in the model. We find the array map at `Select_[$int]$Value`.
    /// This has e.g. the form
    /// ```model
    ///   Select_[$int]$Value -> {
    ///      |T@[Int]Value!val!1| 0 -> (Integer 2)
    ///      |T@[Int]Value!val!1| 22 -> (Integer 2)
    ///      else -> (Integer 0)
    ///    }
    /// ```
    /// If the value array is represented by a sequence instead, there are no indirections.
    /// It has the form
    /// ```(seq.++ (seq.unit (Integer 0)) (seq.unit (Integer 1)))```
    /// or
    /// ```(as seq.empty (Seq T@$Value))```
    /// depending on whether it is an empty or nonempty sequence, respectively.
    fn extract_vector(&self, model: &Model, _elem_ty: &Type) -> Option<ModelValueVector> {
        if matches!(model.vector_theory, VectorTheory::SmtSeq) {
            // Implementation of vectors using sequences
            let mut values = BTreeMap::new();
            if let Some(elems) = self.extract_list("as") {
                if elems.is_empty() {
                    return None;
                }
            } else if let Some(elem) = self.extract_seq_unit() {
                values.insert(0, elem);
            } else if let Some(elems) = self.extract_list("seq.++") {
                for (i, e) in elems.iter().enumerate() {
                    values.insert(i, e.extract_seq_unit()?);
                }
            } else {
                return None;
            };
            Some(ModelValueVector {
                size: values.len(),
                values,
                default: ModelValue::error(),
            })
        } else {
            // Implementation of vectors using arrays
            let args = self.extract_list_ctor_prefix("Vec_")?;
            if args.len() != 2 {
                return None;
            }
            let size = args[1].extract_number()?;
            let map_key = &args[0];
            let value_array_map = model
                .vars
                .get(&ModelValue::literal(&deduct_table_name(
                    map_key.extract_literal()?,
                )?))?
                .extract_map()?;
            let mut values = BTreeMap::new();
            let mut default = ModelValue::error();
            for (key, value) in value_array_map {
                if let ModelValue::List(elems) = key {
                    if elems.len() == 2 && &elems[0] == map_key {
                        if let Some(idx) = elems[1].extract_number() {
                            values.insert(idx, value.clone());
                        }
                    }
                } else if key == &ModelValue::literal("else") {
                    default = value.clone();
                }
            }
            Some(ModelValueVector {
                size,
                values,
                default,
            })
        }
    }

    /// Extracts a table from a model value.
    fn extract_table(
        &self,
        model: &Model,
        _key_ty: &Type,
        _val_ty: &Type,
    ) -> Option<ModelValueTable> {
        let args = self.extract_list_ctor_prefix("Table_")?;
        if args.len() != 3 {
            return None;
        }
        let (val_map, _val_default) = args[0].extract_select_int_map(model)?;
        let (dom_map, dom_default) = args[1].extract_select_int_map(model)?;
        let size = args[2].extract_number()?;
        let key_exists_by_default = extract_bool(&dom_default).unwrap_or(false);
        let mut keys = BTreeSet::new();
        let mut values = BTreeMap::new();
        for (key, exists) in dom_map {
            if extract_bool(&exists).unwrap_or(false) {
                keys.insert(key);
            }
        }
        for (key, value) in val_map {
            if key_exists_by_default {
                keys.insert(key);
            }
            if keys.contains(&key) {
                values.insert(key, value);
            }
        }
        let open = values.len() < size;
        Some(ModelValueTable { keys, values, open })
    }

    /// Extract memory content from the model
    fn extract_mem_vector(
        &self,
        model: &Model,
        domain: &ModelValue,
        domain_info_opt: &Option<(
            BTreeMap<ModelValue, BTreeMap<usize, bool>>,
            Option<ModelValue>,
            bool,
        )>,
    ) -> Option<ModelValueVector> {
        let mut size = 0;
        let domain_info = (*domain_info_opt).as_ref()?;
        let domain_idx_map = &domain_info.0;
        let default_domain_model_opt = &domain_info.1;
        let default_domain_flag = domain_info.2;

        let value_array_map = model
            .vars
            .get(&ModelValue::literal(&deduct_table_name(
                self.extract_literal()?,
            )?))?
            .extract_map()?;

        // In the model, the Store_ represents the update of that map
        let value_update_map_opt = model
            .vars
            .get(&ModelValue::literal(&deduct_update_table_name(
                self.extract_literal()?,
            )?))
            .and_then(|update_map| update_map.extract_map());

        let mut domain_exists_map_opt = domain_idx_map.get(domain);
        if domain_exists_map_opt.is_none() {
            if let Some(default_domain_model) = default_domain_model_opt {
                domain_exists_map_opt = domain_idx_map.get(default_domain_model);
            }
        }

        let mut values = BTreeMap::new();
        let mut default = ModelValue::error();

        let mut insert_values = |elem_opt: &ModelValue, new_value: &ModelValue| {
            if let Some(idx) = elem_opt.extract_number() {
                if let Some(domain_exists_map) = domain_exists_map_opt {
                    let mut flag = default_domain_flag;
                    if let Some(domain_exists_value) = domain_exists_map.get(&idx) {
                        flag = *domain_exists_value;
                    }
                    if flag {
                        // Only print the memory locations in the domain
                        values.insert(idx, new_value.clone());
                        size += 1;
                    }
                }
            }
        };

        // Each entry in value_array_map takes the form:
        // key: |T@[Int]$1.Bug7.BallotCounter!val!0| 0
        // value: ($1.Bug7.BallotCounter 18446744073709522257)
        // elems[1] is index to represent the instance of the memory
        for (key, value) in value_array_map {
            if let ModelValue::List(elems) = key {
                if elems.len() == 2 && &elems[0] == self {
                    insert_values(&elems[1], value);
                }
            } else if key == &ModelValue::literal("else") {
                // Currently, we assume existence of default memory locations print out the value.
                if default_domain_flag {
                    default = value.clone();
                }
            }
        }

        // Traverse the update map to obtain the updated value
        if let Some(value_update_map) = value_update_map_opt {
            for up_k in value_update_map.keys() {
                if let ModelValue::List(elems) = up_k {
                    // We only consider the case
                    // Where elems has three elements: Array symbol, position, updated value
                    if elems.len() == 3 && &elems[0] == self {
                        insert_values(&elems[1], &elems[2]);
                    }
                }
            }
        }

        Some(ModelValueVector {
            size,
            values,
            default,
        })
    }

    fn extract_seq_unit(&self) -> Option<ModelValue> {
        self.extract_list("seq.unit").and_then(|elems| {
            if elems.is_empty() {
                None
            } else {
                Some(elems[0].clone())
            }
        })
    }

    /// Extracts a $Select map with self the variable in the model.
    fn extract_select_int_map(
        &self,
        model: &Model,
    ) -> Option<(BTreeMap<usize, ModelValue>, ModelValue)> {
        let map = model
            .vars
            .get(&ModelValue::literal(&deduct_table_name(
                self.extract_literal()?,
            )?))?
            .extract_map()?;
        let mut values = BTreeMap::new();
        let mut default = Self::error();
        for (key, value) in map {
            if let ModelValue::List(elems) = key {
                if elems.len() == 2 && &elems[0] == self {
                    if let Some(idx) = elems[1].extract_number() {
                        values.insert(idx, value.clone());
                    }
                }
            } else if key == &ModelValue::literal("else") {
                default = value.clone();
            }
        }
        Some((values, default))
    }

    /// Extract a reverse mapping of values encoded by integers.
    fn extract_encoding_map(&self) -> Option<BTreeMap<usize, ModelValue>> {
        let mut res = BTreeMap::new();
        for (key, val) in self.extract_map()? {
            if key != &ModelValue::literal("else") {
                res.insert(val.extract_number()?, key.clone());
            }
        }
        Some(res)
    }

    fn extract_map(&self) -> Option<&BTreeMap<ModelValue, ModelValue>> {
        if let ModelValue::Map(map) = self {
            Some(map)
        } else {
            None
        }
    }

    /// Extract the arguments of a list of the form `(<ctor> element...)`.
    fn extract_list(&self, ctor: &str) -> Option<&[ModelValue]> {
        if let ModelValue::List(elems) = self {
            if !elems.is_empty() && elems[0] == ModelValue::literal(ctor) {
                return Some(&elems[1..]);
            }
        }
        None
    }

    /// Extract the arguments of a list of the form `(<ctor> element...)`.
    fn extract_list_ctor_prefix(&self, ctor_prefix: &str) -> Option<&[ModelValue]> {
        if let ModelValue::List(elems) = self {
            if !elems.is_empty() && elems[0].extract_literal()?.starts_with(ctor_prefix) {
                return Some(&elems[1..]);
            }
        }
        None
    }

    /// Extract the constructor name and arguments of a datatype value.
    /// Boogie quotes a generated constructor name with `|`; the name is
    /// returned unquoted.
    fn extract_ctor_name_and_list(&self) -> Option<(String, &[ModelValue])> {
        if let ModelValue::List(elems) = self {
            let literal = elems.first()?.extract_literal()?;
            let name = literal
                .strip_prefix('|')
                .and_then(|rest| rest.strip_suffix('|'))
                .unwrap_or(literal);
            return Some((name.to_string(), &elems[1..]));
        }
        None
    }

    /// Extract a $Value box value.
    fn extract_box(&self) -> &ModelValue {
        if let ModelValue::List(elems) = self {
            if elems.len() == 2 {
                return &elems[1];
            }
        }
        self
    }

    /// Extract a number from a literal.
    fn extract_number(&self) -> Option<usize> {
        self.extract_literal()?.parse::<usize>().ok()
    }

    /// Extract a i128 from a literal.
    fn extract_i128(&self) -> Option<i128> {
        if let Some(value) = self.extract_list("-").and_then(|values| {
            if values.len() == 1 {
                values[0].extract_i128().map(i128::saturating_neg)
            } else {
                None
            }
        }) {
            Some(value)
        } else {
            self.extract_literal()?.parse::<i128>().ok()
        }
    }

    /// Extract a literal.
    fn extract_literal(&self) -> Option<&String> {
        if let ModelValue::Literal(s) = self {
            Some(s)
        } else {
            None
        }
    }

    /// Pretty prints the given model value which has given type. If printing fails, falls
    /// back to print the debug value.
    pub fn pretty_or_raw(&self, wrapper: &BoogieWrapper, model: &Model, ty: &Type) -> PrettyDoc {
        if wrapper.options.stable_test_output {
            return PrettyDoc::text("<redacted>");
        }
        self.pretty(wrapper, model, ty).unwrap_or_else(|| {
            // Print the raw debug value.
            PrettyDoc::text(format!("<? {:?}>", self))
        })
    }

    /// Pretty prints a function value.
    ///
    /// A function type is encoded as a Boogie datatype whose variants the
    /// backend derives from the monomorphization registries: a closure over a
    /// named function, the value of a function-typed parameter, or the value
    /// stored in a function-typed struct field. Resolving the constructor
    /// through those same registries names the source entity exactly, rather
    /// than reversing the mangled Boogie name.
    fn pretty_fun_value(&self, wrapper: &BoogieWrapper, model: &Model, ty: &Type) -> PrettyDoc {
        let env = wrapper.env;
        let unknown = || {
            PrettyDoc::text(format!(
                "<some `{}`>",
                ty.display(&env.get_type_display_ctx())
            ))
        };
        let Some((ctor, args)) = self.extract_ctor_name_and_list() else {
            return unknown();
        };
        match resolve_fun_value_ctor(env, &ctor) {
            Some(FunValueSource::Closure(fun, mask)) => {
                let fun_env = env.get_function(fun.to_qualified_id());
                let params = fun_env.get_parameters();
                // The captured arguments are the masked parameters, in order.
                let captured = params
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask.is_captured(*i))
                    .zip(args)
                    .map(|((_, param), value)| {
                        PrettyDoc::text(format!("{} = ", param.0.display(env.symbol_pool())))
                            .append(value.pretty_or_raw(
                                wrapper,
                                model,
                                &param.1.instantiate(&fun.inst),
                            ))
                    })
                    .collect_vec();
                let name = PrettyDoc::text(fun_env.get_full_name_str());
                if captured.is_empty() {
                    name
                } else {
                    name.append(PrettyDoc::text("(captured "))
                        .append(PrettyDoc::intersperse(captured, PrettyDoc::text(", ")))
                        .append(PrettyDoc::text(")"))
                }
            },
            Some(FunValueSource::Parameter(fun, param)) => PrettyDoc::text(format!(
                "<value of function parameter `{}` of `{}`>",
                param.display(env.symbol_pool()),
                env.get_function(fun.to_qualified_id()).get_full_name_str()
            )),
            Some(FunValueSource::StructField(struct_id, field)) => {
                // The single argument distinguishes the struct instances a
                // field value came from; it is not a captured value.
                let instance = args
                    .first()
                    .and_then(|value| value.extract_literal())
                    .map(|value| format!(" #{}", value))
                    .unwrap_or_default();
                PrettyDoc::text(format!(
                    "<value of function field `{}.{}`{}>",
                    env.get_struct_qid(struct_id.to_qualified_id())
                        .get_full_name_str(),
                    field.display(env.symbol_pool()),
                    instance
                ))
            },
            None => unknown(),
        }
    }

    /// Pretty prints the given model value which has given type.
    pub fn pretty(&self, wrapper: &BoogieWrapper, model: &Model, ty: &Type) -> Option<PrettyDoc> {
        if self.extract_list("Error").is_some() {
            // This is an undefined value
            return Some(PrettyDoc::text("<undef>"));
        }
        match ty {
            Type::Primitive(PrimitiveType::U8) => Some(PrettyDoc::text(format!(
                "{}u8",
                self.extract_literal().and_then(|s| s.parse::<u8>().ok())?
            ))),
            Type::Primitive(PrimitiveType::U64) => Some(PrettyDoc::text(
                self.extract_literal()
                    .and_then(|s| s.parse::<u64>().ok())?
                    .to_string(),
            )),
            Type::Primitive(PrimitiveType::U128) => Some(PrettyDoc::text(format!(
                "{}u128",
                self.extract_literal()
                    .and_then(|s| s.parse::<u128>().ok())?
            ))),
            Type::Primitive(PrimitiveType::Num) => Some(PrettyDoc::text(format!(
                "{}num",
                self.extract_literal()
                    .and_then(|s| s.parse::<i128>().ok())?
            ))),
            Type::Primitive(PrimitiveType::Bool) => Some(PrettyDoc::text(
                self.extract_literal()
                    .and_then(|s| s.parse::<bool>().ok())?
                    .to_string(),
            )),
            Type::Primitive(PrimitiveType::Address) => {
                let addr = BigInt::parse_bytes(&self.extract_literal()?.clone().into_bytes(), 10)?;
                Some(PrettyDoc::text(format!("0x{}", addr.to_str_radix(16))))
            },
            Type::Primitive(PrimitiveType::Signer) => {
                let l = self.extract_list("$signer")?;
                let addr = BigInt::parse_bytes(&l[0].extract_literal()?.clone().into_bytes(), 10)?;
                Some(PrettyDoc::text(format!(
                    "signer{{0x{}}}",
                    addr.to_str_radix(16)
                )))
            },
            Type::Vector(param) => self.pretty_vector(wrapper, model, param),
            Type::Struct(module_id, struct_id, params) => {
                let struct_env = wrapper.env.get_struct_qid(module_id.qualified(*struct_id));
                if struct_env.is_intrinsic_of(INTRINSIC_TYPE_MAP) {
                    // Ghost-bearing intrinsic maps are carrier datatypes:
                    // unwrap the raw table and render the ghosts after the
                    // entries.
                    let ghost_fields = struct_env.get_ghost_fields().collect_vec();
                    if ghost_fields.is_empty() {
                        self.pretty_table(wrapper, model, &params[0], &params[1])
                    } else {
                        // The value's own constructor name disambiguates the
                        // bv twin, so try both carrier names.
                        let carrier_name = boogie_struct_name(&struct_env, params, false);
                        let carrier_name_bv = boogie_struct_name(&struct_env, params, true);
                        let args = self
                            .extract_list(&carrier_name)
                            .or_else(|| self.extract_list(&format!("|{}|", carrier_name)))
                            .or_else(|| self.extract_list(&carrier_name_bv))
                            .or_else(|| self.extract_list(&format!("|{}|", carrier_name_bv)))?;
                        let mut doc = args
                            .first()?
                            .pretty_table(wrapper, model, &params[0], &params[1])?;
                        for (i, f) in ghost_fields.iter().enumerate() {
                            let ty = f.get_type().instantiate(params);
                            let default = ModelValue::error();
                            let v = args.get(1 + i).unwrap_or(&default);
                            doc = doc
                                .append(PrettyDoc::text(format!(
                                    " ghost {} = ",
                                    f.get_name().display(struct_env.symbol_pool())
                                )))
                                .append(v.pretty_or_raw(wrapper, model, &ty));
                        }
                        Some(doc)
                    }
                } else {
                    self.pretty_struct(wrapper, model, &struct_env, params)
                }
            },
            Type::Reference(_, bt) => {
                Some(PrettyDoc::text("&").append(self.pretty(wrapper, model, bt)?))
            },
            Type::TypeParameter(_) => {
                // The value of a generic cannot be easily displayed because we do not know the
                // actual type unless we parse it out from the model (via the type value parameter)
                // and convert into a Type. However, since the value is parametric and cannot
                // effect the verification outcome, we may not have much need for seeing it.
                Some(PrettyDoc::text("<generic>"))
            },
            Type::Fun(..) => Some(self.pretty_fun_value(wrapper, model, ty)),
            Type::Tuple(_)
            | Type::Primitive(_)
            | Type::TypeDomain(_)
            | Type::ResourceDomain(_, _, _)
            | Type::StateDomain
            | Type::Error
            | Type::Var(_) => None,
        }
    }

    /// Pretty prints the body of a struct or vector, enclosed in braces.
    pub fn pretty_vec_or_struct_body(entries: Vec<PrettyDoc>) -> PrettyDoc {
        PrettyDoc::text("{")
            .append(
                PrettyDoc::line_()
                    .append(PrettyDoc::intersperse(
                        entries,
                        PrettyDoc::text(",").append(PrettyDoc::line()),
                    ))
                    .nest(2)
                    .group(),
            )
            .append(PrettyDoc::text("}"))
    }

    /// Pretty prints a vector.
    pub fn pretty_vector(
        &self,
        wrapper: &BoogieWrapper,
        model: &Model,
        param: &Type,
    ) -> Option<PrettyDoc> {
        let values = self.extract_vector(model, param)?;
        let mut entries = vec![];
        let mut next = 0;
        let mut sparse = false;
        for idx in values.values.keys().sorted() {
            if *idx >= values.size {
                // outside of domain, ignore.
                continue;
            }
            let mut p = values
                .values
                .get(idx)?
                .extract_box()
                .pretty_or_raw(wrapper, model, param);
            if *idx > next {
                p = PrettyDoc::text(format!("{}: ", idx)).append(p);
                sparse = true;
            }
            next = usize::saturating_add(*idx, 1);
            entries.push(p);
        }
        if next < values.size || sparse {
            let default = values
                .default
                .extract_box()
                .pretty(wrapper, model, param)
                .unwrap_or_else(|| PrettyDoc::text("undef"));
            entries.insert(0, PrettyDoc::text(format!("(size): {}", values.size)));
            entries.push(PrettyDoc::text("default: ").append(default));
        }
        Some(PrettyDoc::text("vector").append(Self::pretty_vec_or_struct_body(entries)))
    }

    /// Pretty prints a struct.
    pub fn pretty_struct(
        &self,
        wrapper: &BoogieWrapper,
        model: &Model,
        struct_env: &StructEnv,
        inst: &[Type],
    ) -> Option<PrettyDoc> {
        let struct_name = &boogie_struct_name(struct_env, inst, false);
        let mut ctor_name = struct_env
            .get_name()
            .display(struct_env.symbol_pool())
            .to_string();
        let entries = if struct_env.is_intrinsic() {
            let mut rep = self.extract_literal()?.to_string();
            if rep.starts_with("T@") {
                if let Some(i) = rep.rfind('!') {
                    rep = format!("#{}", &rep[i + 1..])
                }
            }
            vec![PrettyDoc::text(rep)]
        } else {
            let mut variant = None;
            let mut values: &[ModelValue] = &[];
            if struct_env.has_variants() {
                // Probe which of the variants we are looking at
                for vari in struct_env.get_variants() {
                    let variant_name =
                        boogie_helpers::boogie_struct_variant_name(struct_env, inst, vari);
                    if let Some(vals) = self
                        .extract_list(&variant_name)
                        // It appears sometimes keys are represented without, sometimes with enclosing
                        // bars?
                        .or_else(|| self.extract_list(&format!("|{}|", variant_name)))
                    {
                        variant = Some(vari);
                        values = vals;
                        ctor_name =
                            format!("{}::{}", ctor_name, vari.display(struct_env.symbol_pool()));
                        break;
                    }
                }
            } else {
                values = self
                    .extract_list(struct_name)
                    .or_else(|| self.extract_list(&format!("|{}|", struct_name)))?;
            }
            struct_env
                .get_fields_optional_variant(variant)
                .enumerate()
                .map(|(i, f)| {
                    let ty = f.get_type().instantiate(inst);
                    let default = ModelValue::error();
                    let v = values.get(i).unwrap_or(&default);
                    let vp = v
                        .pretty(wrapper, model, &ty)
                        .unwrap_or_else(|| default.pretty_or_raw(wrapper, model, &ty));
                    PrettyDoc::text(format!(
                        "{}",
                        f.get_name().display(struct_env.symbol_pool())
                    ))
                    .append(PrettyDoc::text(" ="))
                    .append(PrettyDoc::line().append(vp).nest(2).group())
                })
                .collect_vec()
        };
        Some(
            PrettyDoc::text(format!(
                "{}::{}",
                struct_env
                    .module_env
                    .get_name()
                    .name()
                    .display(struct_env.symbol_pool()),
                ctor_name
            ))
            .append(Self::pretty_vec_or_struct_body(entries)),
        )
    }

    /// Pretty prints a table.
    pub fn pretty_table(
        &self,
        wrapper: &BoogieWrapper,
        model: &Model,
        key_ty: &Type,
        val_ty: &Type,
    ) -> Option<PrettyDoc> {
        // Compute the encoding map. Table keys are encoded as ints, and this finds the
        // function table of $EncodeKey and turns into a map from int to encoded ModelValue.
        let encoding_key = format!(
            "$EncodeKey{}",
            boogie_inst_suffix(wrapper.env, std::slice::from_ref(key_ty), &[])
        );
        let encoding_map = model
            .vars
            .get(&ModelValue::literal(&encoding_key))?
            .extract_encoding_map()?;
        // Build the entries to display
        let ModelValueTable { keys, values, open } = self.extract_table(model, key_ty, val_ty)?;
        let mut entries = vec![];
        for key in keys {
            let key_rep = if let Some(k) = encoding_map.get(&key) {
                k.pretty_or_raw(wrapper, model, key_ty)
            } else {
                PrettyDoc::text("?")
            };
            let val_rep = if let Some(val) = values.get(&key) {
                val.pretty_or_raw(wrapper, model, val_ty)
            } else {
                PrettyDoc::text("?")
            };
            entries.push(key_rep.append(PrettyDoc::text(": ")).append(val_rep))
        }
        if open {
            // Append a marker to indicate this table is open ended.
            entries.push(PrettyDoc::text(".."));
        }
        Some(PrettyDoc::text("Table").append(Self::pretty_vec_or_struct_body(entries)))
    }

    /// Pretty prints the global memory
    pub fn pretty_mem(
        &self,
        wrapper: &BoogieWrapper,
        domain: &ModelValue,
        domain_info_opt: &Option<(
            BTreeMap<ModelValue, BTreeMap<usize, bool>>,
            Option<ModelValue>,
            bool,
        )>,
        model: &Model,
        param: &Type,
    ) -> Option<PrettyDoc> {
        let values = self.extract_mem_vector(model, domain, domain_info_opt)?;
        let mut entries = vec![];
        for idx in values.values.keys().sorted() {
            let mut p = values.values.get(idx)?.pretty_or_raw(wrapper, model, param);
            let addr_prefix = if wrapper.options.stable_test_output {
                "Address(<redacted>): ".to_string()
            } else {
                format!("Address({}): ", idx)
            };
            p = PrettyDoc::text(addr_prefix).append(p);
            entries.push(p);
        }
        let default = if values.default == ModelValue::error() {
            PrettyDoc::text("empty")
        } else {
            values
                .default
                .pretty(wrapper, model, param)
                .unwrap_or_else(|| PrettyDoc::text("undef"))
        };
        entries.push(PrettyDoc::text("Default: ").append(default));
        Some(Self::pretty_vec_or_struct_body(entries))
    }
}

#[allow(dead_code)]
/// Represents an expression descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct ExpDescriptor {
    node_id: NodeId,
}

/// Represents parser for a boogie model.
struct ModelParser<'s> {
    input: &'s str,
    at: usize,
}

/// Represents error resulting from model parsing.
struct ModelParseError(String);

impl ModelParseError {
    fn new(s: &str) -> Self {
        ModelParseError(s.to_string())
    }
}

impl From<ParseIntError> for ModelParseError {
    fn from(_: ParseIntError) -> Self {
        Self::new("invalid integer")
    }
}

const MODEL_END_MARKER: &str = "*** END_MODEL";

impl ModelParser<'_> {
    fn skip_space(&mut self) {
        while self.input[self.at..].starts_with(|ch| [' ', '\r', '\n', '\t'].contains(&ch)) {
            self.at = usize::saturating_add(self.at, 1);
        }
    }

    fn looking_at(&mut self, s: &str) -> bool {
        self.skip_space();
        self.input[self.at..].starts_with(s)
    }

    fn looking_at_eol(&mut self) -> bool {
        while self.input[self.at..].starts_with(|ch| [' ', '\r', '\t'].contains(&ch)) {
            self.at = usize::saturating_add(self.at, 1);
        }
        self.input[self.at..].starts_with('\n')
    }

    fn looking_at_then_consume(&mut self, s: &str) -> bool {
        if self.looking_at(s) {
            self.at = usize::saturating_add(self.at, s.len());
            true
        } else {
            false
        }
    }

    fn expect(&mut self, s: &str) -> Result<(), ModelParseError> {
        self.skip_space();
        if self.input[self.at..].starts_with(s) {
            self.at = usize::saturating_add(self.at, s.len());
            Ok(())
        } else {
            let end = std::cmp::min(usize::saturating_add(self.at, 80), self.input.len());
            Err(ModelParseError(format!(
                "expected `{}` (at `{}...`)",
                s,
                &self.input[self.at..end]
            )))
        }
    }

    fn parse_map(&mut self) -> Result<ModelValue, ModelParseError> {
        let mut map = BTreeMap::new();
        while !self.looking_at("}") && !self.looking_at(MODEL_END_MARKER) {
            let key = self.parse_key()?;
            self.expect("->")?;
            if self.looking_at_eol() {
                // Entry without a value, skip
                continue;
            }
            let value = if self.looking_at_then_consume("{") {
                let value = self.parse_map()?;
                self.expect("}")?;
                value
            } else {
                self.parse_value()?
            };
            map.insert(key, value);
        }
        Ok(ModelValue::Map(map))
    }

    fn parse_key(&mut self) -> Result<ModelValue, ModelParseError> {
        let mut comps = vec![];
        while !self.looking_at("->") && self.at < self.input.len() {
            let value = self.parse_value()?;
            comps.push(value);
        }
        if comps.is_empty() {
            Err(ModelParseError(
                "expected at least one component of a key".to_string(),
            ))
        } else if comps.len() == 1 {
            Ok(comps.pop().unwrap())
        } else {
            Ok(ModelValue::List(comps))
        }
    }

    fn parse_value(&mut self) -> Result<ModelValue, ModelParseError> {
        if self.looking_at_then_consume("(") {
            let mut comps = vec![];
            while !self.looking_at_then_consume(")") {
                let value = self.parse_value()?;
                comps.push(value);
            }
            Ok(ModelValue::List(comps))
        } else {
            // We do not know the exact lexis, so take everything until next space or ).
            self.skip_space();
            let start = self.at;
            while self.at < self.input.len()
                && !self.input[self.at..]
                    .starts_with(|ch| [')', ' ', '\r', '\n', '\t'].contains(&ch))
            {
                self.at = usize::saturating_add(self.at, 1);
            }
            Ok(ModelValue::Literal(self.input[start..self.at].to_string()))
        }
    }
}

fn index_range_check(max: usize) -> impl FnOnce(usize) -> Result<usize, ModelParseError> {
    move |idx: usize| -> Result<usize, ModelParseError> {
        if idx < max {
            Ok(idx)
        } else {
            Err(ModelParseError::new(&format!(
                "invalid debug track info: index out of range (upper bound {}, got {})",
                max, idx
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generated_constructor_name_is_unquoted_with_its_arguments() {
        // Boogie quotes generated constructor names with `|`; the datatype
        // value the solver reports is `(<ctor> arg...)`.
        let value = ModelValue::List(vec![
            ModelValue::literal("|$struct_field'$42.calculator.State$0'|"),
            ModelValue::literal("2"),
        ]);

        let (ctor, args) = value
            .extract_ctor_name_and_list()
            .expect("is a datatype value");

        assert_eq!("$struct_field'$42.calculator.State$0'", ctor);
        assert_eq!(vec![ModelValue::literal("2")], args.to_vec());
    }

    #[test]
    fn a_global_memory_literal_yields_the_qualified_struct_name() {
        assert_eq!(
            "DiemTimestamp.CurrentTimeMicroseconds",
            global_memory_struct_name("|T@[Int]$1.DiemTimestamp.CurrentTimeMicroseconds!val!0|")
        );
    }

    #[test]
    fn a_global_memory_literal_without_both_markers_is_read_as_is() {
        // Missing markers, or markers out of order, fall back without panicking.
        for literal in [
            "|T@[Int]$1.DiemTimestamp.CurrentTimeMicroseconds|",
            "|T@[Int]$1_DiemTimestamp_CurrentTimeMicroseconds!val!0|",
            "no_markers_at_all",
            "val!0$1.m.S",
        ] {
            assert_eq!(literal, global_memory_struct_name(literal));
        }
    }

    #[test]
    fn an_unquoted_constructor_name_is_read_as_is() {
        let value = ModelValue::List(vec![ModelValue::literal("$dummy")]);

        let (ctor, args) = value
            .extract_ctor_name_and_list()
            .expect("is a datatype value");

        assert_eq!("$dummy", ctor);
        assert!(args.is_empty());
    }

    #[test]
    fn a_value_that_is_not_a_datatype_has_no_constructor() {
        assert!(ModelValue::literal("7")
            .extract_ctor_name_and_list()
            .is_none());
    }

    #[test]
    fn stable_errors_are_ordered_by_location_then_message() {
        let make_error = |loc: Loc, message: &str| BoogieError {
            kind: BoogieErrorKind::Assertion,
            loc,
            message: message.to_owned(),
            notes: vec![],
            execution_trace: vec![],
            model: None,
        };
        let base = Loc::default();
        let later = Loc::new(base.file_id(), Span::new(ByteIndex(1), ByteIndex(2)));
        let mut errors = vec![
            make_error(later, "later"),
            make_error(base.clone(), "z"),
            make_error(base, "a"),
        ];

        canonicalize_errors(&mut errors);

        assert_eq!(
            errors
                .iter()
                .map(|error| error.message.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "z", "later"]
        );
    }

    #[test]
    fn untagged_failures_have_position_trace_start_and_model() {
        // As printed for two procedures inlining the same recursive one: the first check timed
        // out, the second failed.
        let out = "/d/x.bpl(6,5): Error: this assertion could not be proved\n\
            Execution trace:\n    /d/x.bpl(11,5): anon0\n\
            /d/x.bpl(6,5): Error: this assertion could not be proved\n\
            Execution trace:\n    /d/x.bpl(18,3): anon0\n\
            *** MODEL\n*** END_MODEL\n\
            assert_failed(1,30,40): post-condition does not hold\n\
            Execution trace:\n    /d/x.bpl(20,3): anon0\n\
            *** MODEL\n*** END_MODEL\n\
            /d/x.bpl(4550,7): Error: this assertion could not be proved\n\
            /d/x.bpl(9,1): Error: undeclared identifier: x\n";
        let failure = |position, trace_start, has_model, unproved| UntaggedFailure {
            position,
            trace_start,
            has_model,
            unproved,
        };
        assert_eq!(untagged_failures(out), vec![
            failure((6, 5), Some(11), false, true),
            failure((6, 5), Some(18), true, true),
            failure((4550, 7), None, false, true),
            failure((9, 1), None, false, false),
        ]);
    }

    mod split {
        use super::*;
        use crate::split_outcomes::{
            parse_report,
            tests::{method, report},
            SplitProcedure,
        };
        use BoogieErrorKind::*;

        const POST: &str = "post-condition does not hold";
        const BASE: &str = "base case of the loop invariant does not hold";
        const INDUCTION: &str = "induction case of the loop invariant does not hold";
        const UNTAGGED: &str = "verification failed";

        /// Generated code of a split procedure `p` at span 100: assertions on line 3 (span 1),
        /// line 4 (span 2), lines 5 and 6 (both span 3, a loop invariant), and an untagged
        /// one on line 7 (span 4); then a procedure `g` on lines 9 to 11.
        const PROGRAM: [(u32, &str); 11] = [
            (100, "procedure {:timeLimit 3} p() returns ()"),
            (100, "{"),
            (1, "    assert {:msg \"assert_failed(0,1,2): post-condition does not hold\"} a;"),
            (2, "    assert {:msg \"assert_failed(0,2,3): post-condition does not hold\"} b;"),
            (3, "    assert {:msg \"assert_failed(0,3,4): base case of the loop invariant does not hold\"} c;"),
            (3, "    assert {:msg \"assert_failed(0,3,4): induction case of the loop invariant does not hold\"} d;"),
            (4, "    assert e;"),
            (100, "}"),
            (100, "procedure g() returns ()"),
            (100, "{"),
            (100, "}"),
        ];

        /// What Boogie prints for failures (span start, message, with a model) found in
        /// procedure `printed_in` of `PROGRAM`.
        fn printed_output(printed_in: &str, printed: &[(u32, &str, bool)]) -> String {
            let line = trace_line(printed_in);
            printed
                .iter()
                .map(|(start, message, with_model)| {
                    format!(
                        "assert_failed(0,{},{}): {}\nExecution trace:\n    x.bpl({},5): anon0\n{}",
                        start,
                        start + 1,
                        message,
                        line,
                        if *with_model {
                            "*** MODEL\n*** END_MODEL\n"
                        } else {
                            ""
                        }
                    )
                })
                .collect()
        }

        fn loc_at(env: &GlobalEnv, start: u32) -> Loc {
            Loc::new(
                env.unknown_loc().file_id(),
                Span::new(ByteIndex(start), ByteIndex(start + 1)),
            )
        }

        /// The split report of `procedures`, read from a report with `methods`.
        fn split_report(procedures: SplitProcedures, methods: &[String]) -> SplitReport {
            SplitReport {
                outcomes: parse_report(&report(methods), &procedures),
                procedures,
            }
        }

        /// An error without location, trace or model.
        fn bare_error(kind: BoogieErrorKind, message: &str) -> BoogieError {
            BoogieError {
                kind,
                loc: Loc::default(),
                message: message.to_string(),
                notes: vec![],
                execution_trace: vec![],
                model: None,
            }
        }

        /// Runs the reporting of timeouts and inconclusive results on `PROGRAM` with the
        /// given printed errors (span start, message, with a model), untagged errors after them
        /// (span start, line in the Boogie file, procedure found in, with a model), printed
        /// output and report; returns (kind, span start, message).
        fn analyze(
            printed: &[(u32, &str, bool)],
            untagged: &[Untagged],
            out: &str,
            methods: &[String],
        ) -> Vec<(BoogieErrorKind, u32, String)> {
            analyze_with(false, false, "p", printed, untagged, out, methods)
        }

        type Untagged<'a> = (u32, u32, &'a str, bool);

        /// The line where the trace of an error found in `procedure` starts.
        fn trace_line(procedure: &str) -> u32 {
            if procedure == "g" {
                10
            } else {
                2
            }
        }

        /// As `analyze`, where `p` is an inconsistency check if `inconsistency`, the printed
        /// errors' locations are inlined from elsewhere if `inlined`, and the printed errors
        /// were found in procedure `printed_in`.
        fn analyze_with(
            inconsistency: bool,
            inlined: bool,
            printed_in: &str,
            printed: &[(u32, &str, bool)],
            untagged: &[Untagged],
            out: &str,
            methods: &[String],
        ) -> Vec<(BoogieErrorKind, u32, String)> {
            analyze_split(
                &[("p", inconsistency)],
                inlined,
                printed_in,
                printed,
                untagged,
                out,
                methods,
            )
        }

        /// As `analyze_with`, with the split procedures given (name, is an inconsistency check).
        fn analyze_split(
            split: &[(&str, bool)],
            inlined: bool,
            printed_in: &str,
            printed: &[(u32, &str, bool)],
            untagged: &[Untagged],
            out: &str,
            methods: &[String],
        ) -> Vec<(BoogieErrorKind, u32, String)> {
            let env = GlobalEnv::new();
            let writer = CodeWriter::new(env.internal_loc());
            for (start, line) in PROGRAM {
                writer.set_location(&loc_at(&env, start));
                writer.emit_line(line);
            }
            let targets = FunctionTargetsHolder::default();
            let options = BoogieOptions {
                timeout_analysis: false,
                ..Default::default()
            };
            let wrapper = BoogieWrapper {
                env: &env,
                targets: &targets,
                writer: &writer,
                options: &options,
            };
            let procedures = split
                .iter()
                .map(|(name, inconsistency)| {
                    (name.to_string(), SplitProcedure {
                        loc: loc_at(&env, 100),
                        inconsistency: *inconsistency,
                    })
                })
                .collect::<SplitProcedures>();
            let split_report = split_report(procedures, methods);
            assert!(
                split_report.outcomes.is_some(),
                "canned report must be readable"
            );
            let mut errors = printed
                .iter()
                .map(|(start, message, with_model)| BoogieError {
                    kind: Assertion,
                    loc: if inlined {
                        loc_at(&env, *start).inlined_from(&loc_at(&env, 50))
                    } else {
                        loc_at(&env, *start)
                    },
                    message: message.to_string(),
                    notes: vec![],
                    execution_trace: vec![],
                    model: with_model.then(|| Model::new(&wrapper)),
                })
                .collect_vec();
            let program = writer.process_result(|text| text.to_string());
            let classified = classify_printed_failures(
                &split_report,
                &program,
                &printed_output(printed_in, printed),
            );
            let lined_up = BoogieWrapper::line_up(&classified, &errors);
            assert_eq!(lined_up.len(), printed.len());
            errors.extend(untagged.iter().map(|(start, ..)| BoogieError {
                kind: Assertion,
                loc: loc_at(&env, *start),
                message: UNTAGGED.to_string(),
                notes: vec![],
                execution_trace: vec![],
                model: None,
            }));
            let untagged_at = untagged
                .iter()
                .map(|(_, line, found_in, has_model)| {
                    Some(UntaggedFailure {
                        position: (*line, 5),
                        trace_start: Some(trace_line(found_in)),
                        has_model: *has_model,
                        unproved: true,
                    })
                })
                .collect_vec();
            wrapper.add_inconclusive_errors(
                out,
                &[],
                "x.bpl",
                Some((&split_report, &ProgramLines::new(&program))),
                &lined_up,
                &untagged_at,
                &mut errors,
            );
            errors
                .into_iter()
                .map(|error| (error.kind, error.loc.span().start().0, error.message))
                .collect()
        }

        fn error(
            kind: BoogieErrorKind,
            start: u32,
            message: &str,
        ) -> (BoogieErrorKind, u32, String) {
            (kind, start, message.to_string())
        }

        const TIMEOUT: &str = "verification out of resources/timeout (timeout set to 40s)";
        const PRINTED_TIMEOUT: &str = "x.bpl(1,11): Verification of 'p' timed out after 3 seconds";

        #[test]
        fn a_timed_out_check_replaces_its_failure_without_model() {
            let errors = analyze(&[(1, POST, false), (2, POST, true)], &[], "", &[method(
                "p",
                &[(&[3], "timeout"), (&[4], "invalid")],
                "errors",
            )]);
            assert_eq!(errors, vec![
                error(Assertion, 2, POST),
                error(Inconclusive, 1, TIMEOUT)
            ]);
        }

        #[test]
        fn a_timed_out_check_that_boogie_did_not_print_is_reported() {
            let errors = analyze(&[(1, POST, true)], &[], "", &[method(
                "p",
                &[(&[3], "invalid"), (&[4], "timeout")],
                "errors",
            )]);
            assert_eq!(errors, vec![
                error(Assertion, 1, POST),
                error(Inconclusive, 2, TIMEOUT)
            ]);
        }

        #[test]
        fn a_run_with_a_failed_split_check_is_an_error_beside_a_timeout() {
            // The outcome of the previous test: a failed check and a timeout of `p`.
            let report = split_report(crate::split_outcomes::tests::procs(&["p"]), &[method(
                "p",
                &[(&[3], "invalid"), (&[4], "timeout")],
                "errors",
            )]);
            let errors = vec![
                bare_error(Assertion, POST),
                bare_error(Inconclusive, TIMEOUT),
            ];
            assert_eq!(
                BoogieWrapper::run_status(&errors, report.has_failed_check()),
                BoogieRunStatus::Errors
            );
            // Without a failed check of a split procedure, the status is as without the option.
            assert_eq!(
                BoogieWrapper::run_status(&errors, false),
                BoogieRunStatus::Timeout
            );
            assert_eq!(BoogieWrapper::run_status(&[], false), BoogieRunStatus::Ok);
        }

        #[test]
        fn two_conditions_at_one_location_are_each_reported_as_what_they_are() {
            // The base case is refuted without a model, the induction case times out.
            let errors = analyze(&[(3, BASE, false), (3, INDUCTION, false)], &[], "", &[
                method("p", &[(&[5], "invalid"), (&[6], "timeout")], "errors"),
            ]);
            assert_eq!(errors, vec![
                error(Assertion, 3, BASE),
                error(Inconclusive, 3, TIMEOUT)
            ]);
        }

        #[test]
        fn an_undetermined_check_is_inconclusive() {
            let errors = analyze(&[(1, POST, false)], &[], "", &[method(
                "p",
                &[(&[3], "undetermined")],
                "inconclusive",
            )]);
            assert_eq!(errors, vec![error(
                Inconclusive,
                1,
                "verification inconclusive"
            )]);
        }

        #[test]
        fn a_failed_check_without_a_printed_error_is_reported() {
            // The printed error at the same location has another message; the untagged
            // check has no printed untagged error at its position, though one at its location.
            let errors = analyze(&[(3, INDUCTION, true)], &[(4, 9, "p", true)], "", &[
                method("p", &[(&[5], "invalid"), (&[7], "invalid")], "errors"),
            ]);
            assert_eq!(errors, vec![
                error(Assertion, 3, INDUCTION),
                error(Assertion, 4, UNTAGGED),
                error(Assertion, 3, SPLIT_FAILED),
                error(Assertion, 4, SPLIT_FAILED),
            ]);
        }

        #[test]
        fn a_failed_check_of_several_conditions_is_reported_once() {
            // The check covers both cases of the loop invariant (lines 5 and 6), neither printed.
            let errors = analyze(&[], &[], "", &[method(
                "p",
                &[(&[5, 6], "invalid")],
                "errors",
            )]);
            assert_eq!(errors, vec![error(Assertion, 3, SPLIT_FAILED_CONDITIONS)]);
        }

        #[test]
        fn reported_failed_checks_add_nothing() {
            let errors = analyze(&[(2, POST, true)], &[(4, 7, "p", true)], "", &[method(
                "p",
                &[(&[3], "valid"), (&[4], "invalid"), (&[7], "invalid")],
                "errors",
            )]);
            assert_eq!(errors, vec![
                error(Assertion, 2, POST),
                error(Assertion, 4, UNTAGGED)
            ]);
        }

        #[test]
        fn an_untagged_failure_is_matched_by_its_position_not_its_location() {
            // The untagged error is placed at the end of its trace, not at its condition.
            let errors = analyze(&[], &[(9, 7, "p", true)], "", &[method(
                "p",
                &[(&[7], "invalid")],
                "errors",
            )]);
            assert_eq!(errors, vec![error(Assertion, 9, UNTAGGED)]);
        }

        #[test]
        fn a_timed_out_untagged_check_replaces_its_printed_failure() {
            let errors = analyze(&[(2, POST, true)], &[(9, 7, "p", false)], "", &[method(
                "p",
                &[(&[4], "invalid"), (&[7], "timeout")],
                "errors",
            )]);
            assert_eq!(errors, vec![
                error(Assertion, 2, POST),
                error(Inconclusive, 4, TIMEOUT)
            ]);
        }

        #[test]
        fn an_untagged_failure_with_a_model_is_kept() {
            let errors = analyze(&[], &[(9, 7, "p", true)], "", &[method(
                "p",
                &[(&[7], "timeout")],
                "errors",
            )]);
            assert_eq!(errors, vec![
                error(Assertion, 9, UNTAGGED),
                error(Inconclusive, 4, TIMEOUT)
            ]);
        }

        #[test]
        fn an_untagged_echo_of_an_inconsistency_check_is_not_reported() {
            // The echo of a timed-out check is dropped; inconsistency timeouts are not reported.
            let errors = analyze_with(true, false, "p", &[], &[(9, 7, "p", false)], "", &[method(
                "p",
                &[(&[7], "timeout")],
                "errors",
            )]);
            assert_eq!(errors, vec![]);
            // An untagged failure of a failed check is kept.
            let errors = analyze_with(true, false, "p", &[], &[(9, 7, "p", false)], "", &[method(
                "p",
                &[(&[7], "invalid")],
                "errors",
            )]);
            assert_eq!(errors, vec![error(Assertion, 9, UNTAGGED)]);
        }

        #[test]
        fn untagged_failures_at_one_position_are_told_apart_by_procedure() {
            // Both procedures inline the condition on line 7. The check of `p` timed out; that
            // of the inconsistency check `g` failed. Only the echo of `p`'s check is dropped.
            let errors = analyze_split(
                &[("p", false), ("g", true)],
                false,
                "p",
                &[],
                &[(9, 7, "p", false), (8, 7, "g", false)],
                "",
                &[
                    method("p", &[(&[7], "timeout")], "errors"),
                    method("g", &[(&[7], "invalid")], "errors"),
                ],
            );
            assert_eq!(errors, vec![
                error(Assertion, 8, UNTAGGED),
                error(Inconclusive, 4, TIMEOUT)
            ]);
        }

        #[test]
        fn a_timeout_echo_is_not_matched_with_another_procedures_failure() {
            // The check of `p` timed out and that of `g` failed, at one position: the echo of
            // `p`'s check is dropped, `g`'s failure is kept and its check is reported.
            let errors = analyze_split(
                &[("p", false), ("g", false)],
                false,
                "p",
                &[],
                &[(9, 7, "p", false), (8, 7, "g", true)],
                "",
                &[
                    method("p", &[(&[7], "timeout")], "errors"),
                    method("g", &[(&[7], "invalid")], "errors"),
                ],
            );
            assert_eq!(errors, vec![
                error(Assertion, 8, UNTAGGED),
                error(Inconclusive, 4, TIMEOUT)
            ]);
        }

        #[test]
        fn an_untagged_failure_of_an_unknown_procedure_is_kept() {
            let errors = analyze(&[], &[(9, 7, "g", false)], "", &[method(
                "p",
                &[(&[7], "timeout")],
                "errors",
            )]);
            assert_eq!(errors, vec![
                error(Assertion, 9, UNTAGGED),
                error(Inconclusive, 4, TIMEOUT)
            ]);
        }

        #[test]
        fn a_printed_timeout_with_only_valid_checks_is_kept() {
            let errors = analyze(&[], &[], PRINTED_TIMEOUT, &[method(
                "p",
                &[(&[3], "valid"), (&[4], "valid")],
                "timedout",
            )]);
            assert_eq!(errors, vec![error(Inconclusive, 100, TIMEOUT)]);
        }

        #[test]
        fn a_printed_timeout_without_checks_is_kept() {
            let errors = analyze(&[], &[], PRINTED_TIMEOUT, &[method("p", &[], "timedout")]);
            assert_eq!(errors, vec![error(Inconclusive, 100, TIMEOUT)]);
        }

        #[test]
        fn a_timed_out_procedure_without_a_failed_check_is_reported() {
            let errors = analyze(&[], &[], "", &[method("p", &[(&[3], "valid")], "timedout")]);
            assert_eq!(errors, vec![error(Inconclusive, 100, TIMEOUT)]);
            let errors = analyze(&[], &[], "", &[method("p", &[(&[3], "valid")], "errors")]);
            assert_eq!(errors, vec![error(
                Inconclusive,
                100,
                "verification inconclusive"
            )]);
        }

        #[test]
        fn a_printed_timeout_is_replaced_by_the_timed_out_checks() {
            let errors = analyze(&[(2, POST, false)], &[], PRINTED_TIMEOUT, &[method(
                "p",
                &[(&[3], "valid"), (&[4], "timeout")],
                "timedout",
            )]);
            assert_eq!(errors, vec![error(Inconclusive, 2, TIMEOUT)]);
        }

        /// With real Boogie under the option: the report is written and read for the split
        /// procedure, and its checks are matched to Boogie's printed failure.
        #[test]
        fn boogie_report_is_read_and_matched() {
            let options = BoogieOptions {
                timeout_analysis: false,
                stable_test_output: true,
                split_vcs_by_assert: true,
                ..Default::default()
            };
            if options.boogie_exe.is_empty() || options.z3_exe.is_empty() {
                eprintln!("BOOGIE_EXE or Z3_EXE not set; skipping");
                return;
            }
            let env = GlobalEnv::new();
            let writer = CodeWriter::new(env.internal_loc());
            for (start, line) in [
                (100, "procedure {:timeLimit 10} p(x: int) returns ()"),
                (100, "{"),
                (100, "    assume x > 0;"),
                (1, "    assert {:msg \"assert_failed(0,1,2): post-condition does not hold\"} x > 1;"),
                (2, "    assert {:msg \"assert_failed(0,2,3): post-condition does not hold\"} x > 0;"),
                (100, "}"),
            ] {
                writer.set_location(&loc_at(&env, start));
                writer.emit_line(line);
            }
            let file = std::env::temp_dir()
                .join(format!("split_report_e2e_{}.bpl", std::process::id()))
                .to_string_lossy()
                .to_string();
            writer
                .process_result(|text| fs::write(&file, text))
                .unwrap();
            let procedures = SplitProcedures::from([("p".to_string(), SplitProcedure {
                loc: loc_at(&env, 100),
                inconsistency: false,
            })]);
            let task = BoogieWrapper::make_boogie_task(&options, BoogieJobSpec {
                boogie_file: file.clone(),
                process_timeout_secs: 0,
                vc_timeout_secs: 10,
                seed_handoff_after: None,
                process_deadline: None,
                split_procedures: procedures.clone(),
            });
            // Boogie writes its report into the file the run created, empty, before it started.
            let reserved = crate::split_outcomes::ReportFile::create(&file, 9, false).unwrap();
            assert_eq!(fs::read_to_string(&reserved.path).unwrap(), "");
            let args = task
                .clone()
                .get_boogie_command(9, Some(&reserved.path))
                .unwrap();
            let run = std::process::Command::new(&args[0])
                .args(&args[1..])
                .output()
                .unwrap();
            assert!(run.status.success());
            assert!(!fs::read_to_string(&reserved.path).unwrap().is_empty());
            assert!(reserved.read(procedures).outcomes.is_some());
            drop(reserved);
            let (seed, result) = ProverTaskRunner::run_tasks(task, 1, false, 0);
            let output = result.unwrap();
            let outcomes = output
                .split_report
                .as_ref()
                .and_then(|report| report.outcomes.clone())
                .expect("the report was read");
            let checks = outcomes["p"]
                .checks
                .iter()
                .map(|check| check.outcome)
                .collect_vec();
            assert_eq!(checks, vec![CheckOutcome::Invalid, CheckOutcome::Valid]);
            assert_eq!(outcomes["p"].outcome, ProcedureOutcome::Errors);
            let targets = FunctionTargetsHolder::default();
            let wrapper = BoogieWrapper {
                env: &env,
                targets: &targets,
                writer: &writer,
                options: &options,
            };
            let errors = wrapper
                .analyze_boogie_result(&file, seed, Ok(output))
                .unwrap()
                .errors
                .into_iter()
                .map(|error| (error.kind, error.loc.span().start().0, error.message))
                .collect_vec();
            assert_eq!(errors, vec![error(Assertion, 1, POST)]);
            // The run's report was removed.
            let name = Path::new(&file)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string();
            let left = fs::read_dir(std::env::temp_dir())
                .unwrap()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().to_string())
                .filter(|entry| entry.starts_with(&format!("{}.", name)) && entry.ends_with(".xml"))
                .collect_vec();
            assert_eq!(left, Vec::<String>::new());
            fs::remove_file(&file).unwrap_or_default();
        }

        #[test]
        fn a_timed_out_inconsistency_check_is_not_reported() {
            // As an inconsistency check's timeout without splitting: no error at all.
            let errors = analyze_with(true, false, "p", &[(1, POST, false)], &[], "", &[method(
                "p",
                &[(&[3], "timeout"), (&[4], "valid")],
                "timedout",
            )]);
            assert_eq!(errors, vec![]);
        }

        #[test]
        fn a_failure_of_another_procedure_is_not_dropped_for_a_timed_out_check() {
            // A model-less failure found in procedure `g` at the condition where a check of the
            // split inconsistency procedure `p` timed out is `g`'s own failure, and is kept.
            let errors = analyze_with(true, false, "g", &[(1, POST, false)], &[], "", &[method(
                "p",
                &[(&[3], "timeout"), (&[4], "valid")],
                "timedout",
            )]);
            assert_eq!(errors, vec![error(Assertion, 1, POST)]);
        }

        /// A file with a split procedure `p` and a procedure `g` that is not split: a failure
        /// printed for `g` is kept beside `p`'s timeout, and the run is an error, not a timeout.
        #[test]
        fn a_failure_of_a_procedure_that_is_not_split_makes_the_run_an_error() {
            let methods = [method("p", &[(&[3], "timeout")], "timedout")];
            let errors = analyze_with(false, false, "g", &[(1, POST, false)], &[], "", &methods);
            assert_eq!(errors, vec![
                error(Assertion, 1, POST),
                error(Inconclusive, 1, TIMEOUT)
            ]);
            let split_report = split_report(crate::split_outcomes::tests::procs(&["p"]), &methods);
            let errors = vec![
                bare_error(Assertion, POST),
                bare_error(Inconclusive, TIMEOUT),
            ];
            let refuted = BoogieWrapper::has_split_refutation(Some(&split_report), &errors);
            assert!(refuted);
            assert_eq!(
                BoogieWrapper::run_status(&errors, refuted),
                BoogieRunStatus::Errors
            );
            // Without split procedures, as without the option.
            assert!(!BoogieWrapper::has_split_refutation(None, &errors));
            assert_eq!(
                BoogieWrapper::run_status(&errors, false),
                BoogieRunStatus::Timeout
            );
        }

        #[test]
        fn a_failed_check_of_several_conditions_needs_one_printed_error() {
            // One check holds the conditions at spans 1 and 2; Boogie printed the failure of one.
            let errors = analyze(&[(1, POST, true)], &[], "", &[method(
                "p",
                &[(&[3, 4], "invalid")],
                "errors",
            )]);
            assert_eq!(errors, vec![error(Assertion, 1, POST)]);
        }

        #[test]
        fn conditions_in_inlined_code_match_their_printed_errors() {
            // The printed errors carry where the code was inlined from; the source map does not.
            let errors = analyze_with(
                false,
                true,
                "p",
                &[(1, POST, false), (2, POST, true)],
                &[],
                "",
                &[method(
                    "p",
                    &[(&[3], "timeout"), (&[4], "invalid")],
                    "errors",
                )],
            );
            assert_eq!(errors, vec![
                error(Assertion, 2, POST),
                error(Inconclusive, 1, TIMEOUT)
            ]);
        }

        /// Runs a canned Boogie run of `program` (span, line) with the given output and report
        /// of the split procedure `p` through the race's verdict and through the diagnostics;
        /// returns the verdict, whether the diagnostics found a refutation, and the errors.
        #[cfg(unix)]
        fn race_and_diagnostics(
            program: &[(u32, &str)],
            out: &str,
            methods: &[String],
        ) -> (
            crate::prover_task_runner::Verdict,
            bool,
            Vec<(BoogieErrorKind, u32, String)>,
        ) {
            race_and_diagnostics_with(false, program, out, methods)
        }

        /// As `race_and_diagnostics`, where `p` is an inconsistency check if `inconsistency`.
        #[cfg(unix)]
        fn race_and_diagnostics_with(
            inconsistency: bool,
            program: &[(u32, &str)],
            out: &str,
            methods: &[String],
        ) -> (
            crate::prover_task_runner::Verdict,
            bool,
            Vec<(BoogieErrorKind, u32, String)>,
        ) {
            use crate::prover_task_runner::ProverTask;
            use std::os::unix::process::ExitStatusExt;
            let env = GlobalEnv::new();
            let writer = CodeWriter::new(env.internal_loc());
            for (start, line) in program {
                writer.set_location(&loc_at(&env, *start));
                writer.emit_line(line);
            }
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("x.bpl").to_string_lossy().to_string();
            writer
                .process_result(|text| fs::write(&file, text))
                .unwrap();
            let mut procedures = crate::split_outcomes::tests::procs(&["p"]);
            procedures.get_mut("p").unwrap().inconsistency = inconsistency;
            let options = BoogieOptions {
                boogie_exe: "boogie".to_string(),
                timeout_analysis: false,
                ..Default::default()
            };
            let task = BoogieWrapper::make_boogie_task(&options, BoogieJobSpec {
                boogie_file: file.clone(),
                process_timeout_secs: 0,
                vc_timeout_secs: 40,
                seed_handoff_after: None,
                process_deadline: None,
                split_procedures: procedures.clone(),
            });
            let output = std::process::Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: out.as_bytes().to_vec(),
                stderr: vec![],
            };
            let result = Ok(BoogieTaskOutput::new(
                output,
                Some(split_report(procedures, methods)),
                &file,
            ));
            let verdict = task.verdict(&result);
            let targets = FunctionTargetsHolder::default();
            let wrapper = BoogieWrapper {
                env: &env,
                targets: &targets,
                writer: &writer,
                options: &options,
            };
            let output = wrapper.analyze_boogie_result(&file, 1, result).unwrap();
            let errors = output
                .errors
                .into_iter()
                .map(|error| (error.kind, error.loc.span().start().0, error.message))
                .collect();
            (verdict, output.has_split_refutation, errors)
        }

        /// The race and the diagnostics read one classification of the printed failures, so
        /// they agree on whether a run with split procedures has a refutation.
        #[cfg(unix)]
        #[test]
        fn the_race_and_the_diagnostics_agree_on_printed_failures() {
            use crate::prover_task_runner::Verdict::*;
            let timed_out = [method("p", &[(&[3], "timeout")], "timedout")];
            let failed_and_timed_out = [method(
                "p",
                &[(&[3], "invalid"), (&[4], "timeout")],
                "errors",
            )];
            let failure =
                |printed_in, with_model| printed_output(printed_in, &[(1, POST, with_model)]);
            for (out, methods, verdict, errors) in [
                // The failure Boogie printed for the timed-out check: not reported.
                (failure("p", false), &timed_out, Undecided, vec![error(
                    Inconclusive,
                    1,
                    TIMEOUT,
                )]),
                // A failure found in `g`, which is not split.
                (failure("g", false), &timed_out, Refutation, vec![
                    error(Assertion, 1, POST),
                    error(Inconclusive, 1, TIMEOUT),
                ]),
                // A counterexample of the failed check is a refutation beside the timeout, but
                // does not decide: a later seed's proof would still win.
                (
                    failure("p", false),
                    &failed_and_timed_out,
                    Refutation,
                    vec![error(Assertion, 1, POST), error(Inconclusive, 2, TIMEOUT)],
                ),
            ] {
                let (actual, refuted, actual_errors) =
                    race_and_diagnostics(&PROGRAM, &out, methods);
                assert_eq!((actual, actual_errors), (verdict, errors));
                assert_eq!(refuted, verdict.holds_refutation());
            }
        }

        /// A failure with a model is no timed-out check's, even when its model is not read: here
        /// Boogie printed no augmented trace. The report disagrees with the output here, as no
        /// check failed; the failure is reported and the run is an error.
        #[cfg(unix)]
        #[test]
        fn a_failure_with_a_model_is_kept_beside_a_timed_out_check() {
            let methods = [method("p", &[(&[3], "timeout")], "timedout")];
            let out = printed_output("p", &[(1, POST, true)]);
            let (verdict, refuted, errors) = race_and_diagnostics(&PROGRAM, &out, &methods);
            assert_eq!(verdict, crate::prover_task_runner::Verdict::Refutation);
            assert!(refuted);
            assert_eq!(errors, vec![
                error(Assertion, 1, POST),
                error(Inconclusive, 1, TIMEOUT)
            ]);
        }

        /// One timed-out check prints at most one failure; a second with its tag is kept. The
        /// report disagrees with the output here: no other check failed.
        #[cfg(unix)]
        #[test]
        fn more_failures_than_timed_out_checks_are_kept() {
            let methods = [method("p", &[(&[3], "timeout")], "timedout")];
            let out = printed_output("p", &[(1, POST, false), (1, POST, false)]);
            let (verdict, refuted, errors) = race_and_diagnostics(&PROGRAM, &out, &methods);
            assert_eq!(verdict, crate::prover_task_runner::Verdict::Refutation);
            assert!(refuted);
            assert_eq!(errors, vec![
                error(Assertion, 1, POST),
                error(Assertion, 1, POST),
                error(Inconclusive, 1, TIMEOUT)
            ]);
        }

        /// A failure printed with a model is no timed-out check's; one with the same tag printed
        /// without a model is that check's failure and is dropped.
        #[cfg(unix)]
        #[test]
        fn a_failure_with_a_model_leaves_the_one_without_to_the_timed_out_check() {
            let methods = [method("p", &[(&[3], "timeout")], "timedout")];
            let failure = printed_output("p", &[(1, POST, false)]);
            let with_model = format!(
                "{}Augmented execution trace:\n    $info(ok)\n*** MODEL\nx -> 1\n*** END_MODEL\n",
                failure
            );
            for out in [
                format!("{}{}", with_model, failure),
                format!("{}{}", failure, with_model),
            ] {
                let (verdict, refuted, errors) = race_and_diagnostics(&PROGRAM, &out, &methods);
                assert_eq!(verdict, crate::prover_task_runner::Verdict::Refutation);
                assert!(refuted);
                assert_eq!(errors, vec![
                    error(Assertion, 1, POST),
                    error(Inconclusive, 1, TIMEOUT)
                ]);
            }
        }

        /// A failure Boogie printed for a timed-out check has no augmented trace and no model;
        /// the expected failure of an inconsistency check printed after it has both. The
        /// timed-out check is reported whatever is read from the output after its failure:
        /// as a timeout in a procedure that is not an inconsistency check, and not at all in
        /// one that is, as any timeout of an inconsistency check.
        #[cfg(unix)]
        #[test]
        fn a_timed_out_check_is_reported_whatever_follows_its_failure() {
            use crate::prover_task_runner::Verdict::*;
            let echo = format!(
                "assert_failed(0,1,2): {}\nExecution trace:\n    x.bpl(2,5): anon0\n",
                POST
            );
            // The expected failure, found on Boogie line `line`, with an augmented trace and a
            // model if `with_model`.
            let expected = |line: u32, with_model: bool| {
                format!(
                    "assert_failed(0,5,6): expected to fail\nExecution trace:\n    x.bpl({},5): anon0\n{}",
                    line,
                    if with_model {
                        "Augmented execution trace:\n    $info(ok)\n*** MODEL\nx -> 1\n*** END_MODEL\n"
                    } else {
                        ""
                    }
                )
            };
            let summary = "Boogie program verifier finished with 0 verified, 2 errors\n";
            for with_model in [true, false] {
                // `p` is not an inconsistency check; the expected failure is found in `g`.
                let out = format!("{}{}{}", echo, expected(10, with_model), summary);
                let methods = [method("p", &[(&[3], "timeout")], "timedout")];
                assert_eq!(
                    race_and_diagnostics(&PROGRAM, &out, &methods),
                    (Undecided, false, vec![error(Inconclusive, 1, TIMEOUT)])
                );
                // `p` is an inconsistency check whose expected failure, line 7 here, failed.
                let out = format!("{}{}{}", echo, expected(2, with_model), summary);
                let methods = [method(
                    "p",
                    &[(&[3], "timeout"), (&[7], "invalid")],
                    "errors",
                )];
                assert_eq!(
                    race_and_diagnostics_with(true, &PROGRAM, &out, &methods),
                    (Decided, false, vec![])
                );
            }
        }

        /// A printed failure is matched to a check by the tag of the check's assertion, not by
        /// the source location the code of the assertion was written for.
        #[cfg(unix)]
        #[test]
        fn a_check_is_matched_to_its_printed_failure_by_tag() {
            let mut program = PROGRAM;
            program[2].0 = 9;
            let methods = [method("p", &[(&[3], "timeout")], "timedout")];
            let out = printed_output("p", &[(1, POST, false)]);
            let (verdict, refuted, errors) = race_and_diagnostics(&program, &out, &methods);
            assert_eq!(verdict, crate::prover_task_runner::Verdict::Undecided);
            assert!(!refuted);
            assert_eq!(errors, vec![error(Inconclusive, 9, TIMEOUT)]);
        }

        /// Printed failures that do not line up with the errors read from the output are not
        /// taken for those of timed-out checks.
        #[test]
        fn printed_failures_that_do_not_line_up_are_kept() {
            let failure = |procedure: &str, kind| PrintedFailure {
                tag: format!("assert_failed(0,1,2): {}", POST),
                procedure: Some(procedure.to_string()),
                kind,
            };
            let printed = [failure("p", PrintedKind::TimeoutEcho), PrintedFailure {
                tag: "assert_failed(0,5,6): expected to fail".to_string(),
                procedure: Some("p".to_string()),
                kind: PrintedKind::TimeoutEcho,
            }];
            let errors = [bare_error(Assertion, POST)];
            assert_eq!(BoogieWrapper::line_up(&printed, &errors), vec![&printed[0]]);
            // Another message, another kind of error, or another count.
            for errors in [
                vec![bare_error(Assertion, BASE)],
                vec![bare_error(Internal, POST)],
                vec![bare_error(Assertion, POST), bare_error(Assertion, POST)],
                vec![],
            ] {
                assert!(BoogieWrapper::line_up(&printed, &errors).is_empty());
            }
        }

        #[test]
        fn a_verified_procedure_adds_nothing() {
            let errors = analyze(&[], &[], "", &[method(
                "p",
                &[(&[3], "valid"), (&[7], "valid")],
                "correct",
            )]);
            assert_eq!(errors, vec![]);
        }
    }

    #[test]
    fn default_seed_retry_is_hedged() {
        assert_eq!(
            BoogieWrapper::boogie_seed_plan(&BoogieOptions::default()),
            (2, false)
        );
    }

    #[test]
    fn zero_seed_handoff_disables_fallback() {
        let options = BoogieOptions {
            seed_handoff_ratio: 0.0,
            ..Default::default()
        };
        assert_eq!(BoogieWrapper::boogie_seed_plan(&options), (1, false));
    }

    #[test]
    fn explicit_seed_configuration_is_preserved() {
        let concurrent = BoogieOptions {
            num_instances: 3,
            ..Default::default()
        };
        assert_eq!(BoogieWrapper::boogie_seed_plan(&concurrent), (3, false));

        let sequential = BoogieOptions {
            sequential_task: true,
            ..concurrent
        };
        assert_eq!(BoogieWrapper::boogie_seed_plan(&sequential), (3, true));
    }
}
