// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Outcomes of the checks of procedures that Boogie checks one assertion at a time, read
//! from Boogie's `-xml` report.
//!
//! Boogie prints such a check that runs out of time as a failed assertion, or prints
//! nothing for it when another check of the procedure already failed. The report lists
//! each check with its assertion and outcome, and the outcome of each procedure.

use crate::boogie_wrapper::{error_text_end, VERIFICATION_DIAG_STARTS};
use move_model::model::Loc;
use once_cell::sync::Lazy;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering},
};

/// A verification procedure that Boogie checks one assertion at a time.
#[derive(Clone, Debug)]
pub struct SplitProcedure {
    /// The location of the verified function.
    pub loc: Loc,
    /// Whether it is an inconsistency check, whose timeouts are not reported.
    pub inconsistency: bool,
}

/// The split procedures of a Boogie file, by procedure name.
pub type SplitProcedures = BTreeMap<String, SplitProcedure>;

static METHOD: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<method name="(?P<name>[^"]*)"[^>]*>(?P<body>.*?)</method>"#).unwrap()
});
static BATCH: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)<assertionBatch\b[^>]*>(?P<body>.*?)</assertionBatch>").unwrap());
static ASSERTION: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"<assertion\b[^>]*\bline="(?P<line>\d+)"[^>]*\bcolumn="(?P<col>\d+)""#).unwrap()
});
static CONCLUSION: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"<conclusion\b[^>]*\boutcome="(?P<outcome>[^"]*)""#).unwrap());

/// The outcome of one check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CheckOutcome {
    Valid,
    Invalid,
    /// Out of time, solver resources or memory.
    OutOfResources,
    /// Undetermined, or an outcome this reader does not know.
    Inconclusive,
}

impl CheckOutcome {
    fn parse(outcome: &str) -> Self {
        match outcome {
            "valid" => Self::Valid,
            "invalid" => Self::Invalid,
            "timeout" | "outofresource" | "outofmemory" => Self::OutOfResources,
            _ => Self::Inconclusive,
        }
    }

    /// Whether the check ran out of time or resources or was undecided.
    pub fn is_undecided(self) -> bool {
        matches!(self, Self::OutOfResources | Self::Inconclusive)
    }
}

/// The outcome of a whole procedure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcedureOutcome {
    Correct,
    Errors,
    OutOfResources,
    /// Inconclusive, a solver exception, or an outcome this reader does not know.
    Inconclusive,
}

impl ProcedureOutcome {
    fn parse(outcome: &str) -> Self {
        match outcome {
            "correct" => Self::Correct,
            "errors" => Self::Errors,
            "timedout" | "outofresource" | "outofmemory" => Self::OutOfResources,
            _ => Self::Inconclusive,
        }
    }

    /// Whether the procedure ran out of time or resources or was undecided.
    pub fn is_undecided(self) -> bool {
        matches!(self, Self::OutOfResources | Self::Inconclusive)
    }
}

/// One check: the Boogie positions (1-based line, column) of its assertions, and its outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SplitCheck {
    pub assertions: Vec<(u32, u32)>,
    pub outcome: CheckOutcome,
}

/// The checks and the outcome of one split procedure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcedureReport {
    pub checks: Vec<SplitCheck>,
    pub outcome: ProcedureOutcome,
}

/// The split procedures of a Boogie run and, if the report could be read, their outcomes.
#[derive(Clone, Debug, Default)]
pub(crate) struct SplitReport {
    pub procedures: SplitProcedures,
    /// `None` if the report is missing or cannot be read; then only Boogie's standard
    /// output is used, as for any other procedure.
    pub outcomes: Option<BTreeMap<String, ProcedureReport>>,
}

impl SplitReport {
    /// The outcomes of the procedures that are not inconsistency checks, whose outcomes are
    /// not reported.
    fn reported_outcomes(&self) -> impl Iterator<Item = &ProcedureReport> {
        self.outcomes
            .iter()
            .flatten()
            .filter(|(name, _)| {
                !self
                    .procedures
                    .get(*name)
                    .is_some_and(|procedure| procedure.inconsistency)
            })
            .map(|(_, report)| report)
    }

    /// Whether a check or a procedure ran out of time or resources or was undecided.
    pub fn has_inconclusive_outcome(&self) -> bool {
        self.reported_outcomes().any(|report| {
            report.outcome.is_undecided()
                || report
                    .checks
                    .iter()
                    .any(|check| check.outcome.is_undecided())
        })
    }

    /// Whether a check failed.
    pub fn has_failed_check(&self) -> bool {
        self.reported_outcomes().any(|report| {
            report
                .checks
                .iter()
                .any(|check| check.outcome == CheckOutcome::Invalid)
        })
    }
}

static PROCEDURE_HEADER: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?m)^procedure (?:\{[^}\n]*\} )*(?P<name>[^\s(]+)\(").unwrap());
static ASSERTION_TAG: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"\bassert \{:msg "(?P<tag>assert_failed\([^)]*\): [^"]*)"\}"#).unwrap()
});
static TRACE_START: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?m)^Execution trace:\s*\n\s+[^(\n]+\((?P<line>\d+),\d+\)").unwrap());

/// The Boogie line where the execution trace in an error's `text` starts, which lies in the
/// procedure the error was found in.
pub(crate) fn trace_start_line(text: &str) -> Option<u32> {
    TRACE_START
        .captures(text)
        .and_then(|trace| trace["line"].parse().ok())
}

/// The lines of a generated Boogie program, and the line of each procedure header, to tell
/// which procedure a Boogie line belongs to.
pub(crate) struct ProgramLines<'a> {
    text: &'a str,
    line_starts: Vec<usize>,
    headers: Vec<(u32, String)>,
}

impl<'a> ProgramLines<'a> {
    pub fn new(text: &'a str) -> Self {
        let line_starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(index, _)| index + 1))
            .collect::<Vec<_>>();
        let headers = PROCEDURE_HEADER
            .captures_iter(text)
            .map(|cap| {
                let start = cap.get(0).unwrap().start();
                let line = line_starts.partition_point(|line_start| *line_start <= start);
                (line as u32, cap["name"].to_string())
            })
            .collect();
        Self {
            text,
            line_starts,
            headers,
        }
    }

    /// The byte offset of the start of a 1-based line.
    pub fn line_start(&self, line: u32) -> Option<usize> {
        self.line_starts
            .get((line as usize).checked_sub(1)?)
            .copied()
    }

    /// The tag `assert_failed(..): message` of the assertion on a 1-based line, if any.
    pub fn assertion_tag(&self, line: u32) -> Option<String> {
        let start = self.line_start(line)?;
        let text = self.text[start..].lines().next().unwrap_or_default();
        ASSERTION_TAG
            .captures(text)
            .map(|cap| cap["tag"].to_string())
    }

    /// The procedure whose body holds a 1-based line.
    pub fn procedure_at(&self, line: u32) -> Option<&str> {
        let index = self.headers.partition_point(|(header, _)| *header <= line);
        Some(self.headers.get(index.checked_sub(1)?)?.1.as_str())
    }
}

/// The failures Boogie printed: each with its tag `assert_failed(..): message`, the Boogie line
/// where its execution trace starts, which lies in the procedure it was found in, and whether
/// a model follows it. A failure's text ends where the next error, tagged or not, starts.
pub(crate) fn printed_failures(out: &str) -> Vec<(String, Option<u32>, bool)> {
    VERIFICATION_DIAG_STARTS
        .find_iter(out)
        .map(|found| {
            let end = found.end();
            let next = error_text_end(out, end);
            let line = trace_start_line(&out[end..next]);
            let has_model = out[end..next].contains("*** MODEL");
            (found.as_str().to_string(), line, has_model)
        })
        .collect()
}

/// Whether Boogie printed a failure.
pub(crate) fn has_printed_failure(out: &str) -> bool {
    VERIFICATION_DIAG_STARTS.is_match(out)
}

/// What a failure Boogie printed is, in a run with split procedures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrintedKind {
    /// Not the failure Boogie prints for a timed-out check: found in no known procedure, or in
    /// one that is not split, or with a model, or printed without a model more often than the
    /// undecided checks of its procedure with its tag could account for, as each prints at
    /// most one failure.
    Counterexample,
    /// Possibly the failure of a timed-out check, but a check of its procedure with its tag
    /// also failed: kept as a diagnostic, but no refutation by itself.
    Ambiguous,
    /// The failure Boogie printed for a timed-out or undecided check: not reported.
    TimeoutEcho,
}

/// A failure Boogie printed: its tag `assert_failed(..): message`, the procedure it was found
/// in, and what it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PrintedFailure {
    pub tag: String,
    pub procedure: Option<String>,
    pub kind: PrintedKind,
}

impl PrintedFailure {
    /// Whether it is the expected failure of a negative test, which is not reported.
    pub fn is_expected_to_fail(&self) -> bool {
        self.tag.ends_with("): expected to fail")
    }
}

/// Classifies each failure Boogie printed in its output `out`, in order, against the report
/// and the text of the Boogie program. A failure is matched to the checks of the procedure it
/// was found in by its tag, which is that of the check's assertion in the program.
pub(crate) fn classify_printed_failures(
    report: &SplitReport,
    program: &str,
    out: &str,
) -> Vec<PrintedFailure> {
    let lines = ProgramLines::new(program);
    let printed = printed_failures(out)
        .into_iter()
        .map(|(tag, line, has_model)| {
            let procedure = line.and_then(|line| lines.procedure_at(line));
            (tag, procedure.map(str::to_string), has_model)
        })
        .collect::<Vec<_>>();
    // By procedure and tag: printed failures without a model, assertions of undecided checks,
    // failed checks. A timed-out check never prints a model, so only failures without one can
    // be the failures of timed-out checks.
    let mut found = BTreeMap::<(String, String), usize>::new();
    for (tag, procedure, has_model) in &printed {
        if let (Some(procedure), false) = (procedure, has_model) {
            *found.entry((procedure.clone(), tag.clone())).or_default() += 1;
        }
    }
    let mut undecided = BTreeMap::<(String, String), usize>::new();
    let mut failed = BTreeSet::<(String, String)>::new();
    for (procedure, outcome) in report.outcomes.iter().flatten() {
        for check in &outcome.checks {
            for (line, _) in &check.assertions {
                let Some(tag) = lines.assertion_tag(*line) else {
                    continue;
                };
                let key = (procedure.clone(), tag);
                if check.outcome.is_undecided() {
                    *undecided.entry(key).or_default() += 1;
                } else if check.outcome == CheckOutcome::Invalid {
                    failed.insert(key);
                }
            }
        }
    }
    printed
        .into_iter()
        .map(|(tag, procedure, has_model)| {
            let split = procedure
                .as_ref()
                .and_then(|procedure| report.procedures.get(procedure));
            let kind = match (&procedure, split) {
                (Some(name), Some(_)) => {
                    let key = (name.clone(), tag.clone());
                    if has_model
                        || found.get(&key).copied().unwrap_or(0)
                            > undecided.get(&key).copied().unwrap_or(0)
                    {
                        PrintedKind::Counterexample
                    } else if failed.contains(&key) {
                        PrintedKind::Ambiguous
                    } else {
                        PrintedKind::TimeoutEcho
                    }
                },
                _ => PrintedKind::Counterexample,
            };
            PrintedFailure {
                tag,
                procedure,
                kind,
            }
        })
        .collect()
}

/// The counter that numbers the report files of this prover process.
static NEXT_REPORT: AtomicUsize = AtomicUsize::new(0);

/// How many names a run tries for its report file before it runs without a report.
const REPORT_NAME_ATTEMPTS: usize = 1000;

/// Reads the outcomes of the split procedures from Boogie's XML report. Returns `None` if
/// the report is incomplete, misses a split procedure, or misses an outcome.
pub(crate) fn parse_report(
    xml: &str,
    procedures: &SplitProcedures,
) -> Option<BTreeMap<String, ProcedureReport>> {
    if !xml.trim_end().ends_with("</boogie>") {
        return None;
    }
    let mut result = BTreeMap::new();
    for method in METHOD.captures_iter(xml) {
        let name = unescape(&method["name"]);
        if !procedures.contains_key(&name) {
            continue;
        }
        let body = &method["body"];
        let mut checks = vec![];
        let mut end = 0;
        for batch in BATCH.captures_iter(body) {
            end = batch.get(0).unwrap().end();
            let batch = &batch["body"];
            let outcome = CheckOutcome::parse(&CONCLUSION.captures(batch)?["outcome"]);
            let assertions = ASSERTION
                .captures_iter(batch)
                .map(|cap| Some((cap["line"].parse().ok()?, cap["col"].parse().ok()?)))
                .collect::<Option<Vec<_>>>()?;
            checks.push(SplitCheck {
                assertions,
                outcome,
            });
        }
        let outcome = ProcedureOutcome::parse(&CONCLUSION.captures(&body[end..])?["outcome"]);
        result.insert(name, ProcedureReport { checks, outcome });
    }
    (result.len() == procedures.len()).then_some(result)
}

/// The report file of one run, created by that run. Removed when dropped, unless files are
/// kept; this covers every way a run ends, including a killed process and a seed that lost
/// the race. A run never removes a report file it did not create.
pub(crate) struct ReportFile {
    pub path: String,
    pub keep: bool,
}

impl ReportFile {
    /// Reserves the report file of one Boogie run of `boogie_file` with `seed`, next to the
    /// file: `<file>.<process id>-<n>.seed<seed>.xml`. The file is created, empty, by an
    /// exclusive create that fails if a file of that name exists; then the next name is tried.
    /// So no two runs share a report, in one prover process or across processes, even when
    /// they have the same process id. Returns `None` if no file can be created, or if the path
    /// has an `@`: Boogie expands `@PREFIX@`, `@TIME@` and `@FILE@` in the report path, one
    /// after another, and would write elsewhere. The run then has no report and Boogie's output
    /// is read as without one.
    pub fn create(boogie_file: &str, seed: usize, keep: bool) -> Option<Self> {
        Self::create_numbered(boogie_file, seed, keep, std::process::id(), &NEXT_REPORT)
    }

    /// As `create`, with the process id and the counter given.
    fn create_numbered(
        boogie_file: &str,
        seed: usize,
        keep: bool,
        process_id: u32,
        next: &AtomicUsize,
    ) -> Option<Self> {
        if boogie_file.contains('@') {
            log::warn!(
                "no Boogie report for {}: Boogie would expand the `@` in its path",
                boogie_file
            );
            return None;
        }
        for _ in 0..REPORT_NAME_ATTEMPTS {
            let path = format!(
                "{}.{}-{}.seed{}.xml",
                boogie_file,
                process_id,
                next.fetch_add(1, Ordering::Relaxed),
                seed
            );
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Some(Self { path, keep }),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    log::warn!("cannot create Boogie report {}: {}", path, err);
                    return None;
                },
            }
        }
        log::warn!("cannot create a Boogie report for {}", boogie_file);
        None
    }

    /// Reads the report for `procedures`.
    pub fn read(&self, procedures: SplitProcedures) -> SplitReport {
        let outcomes = match std::fs::read_to_string(&self.path) {
            Ok(xml) => {
                let outcomes = parse_report(&xml, &procedures);
                if outcomes.is_none() {
                    log::warn!(
                        "cannot read the split checks from Boogie report {}; using Boogie's \
                         output only",
                        self.path
                    );
                }
                outcomes
            },
            Err(err) => {
                log::warn!(
                    "cannot read Boogie report {}: {}; using Boogie's output only",
                    self.path,
                    err
                );
                None
            },
        };
        SplitReport {
            procedures,
            outcomes,
        }
    }
}

impl Drop for ReportFile {
    fn drop(&mut self) {
        if !self.keep {
            std::fs::remove_file(&self.path).unwrap_or_default();
        }
    }
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn procs(names: &[&str]) -> SplitProcedures {
        names
            .iter()
            .map(|name| {
                (name.to_string(), SplitProcedure {
                    loc: Loc::default(),
                    inconsistency: false,
                })
            })
            .collect()
    }

    pub(crate) fn method(name: &str, batches: &[(&[u32], &str)], outcome: &str) -> String {
        let mut s = format!("  <method name=\"{}\" startTime=\"t\">\n", name);
        for (number, (lines, outcome)) in batches.iter().enumerate() {
            s += &format!(
                "    <assertionBatch number=\"{}\" iteration=\"0\">\n",
                number + 1
            );
            for line in lines.iter() {
                s += &format!(
                    "      <assertion file=\"a.bpl\" line=\"{}\" column=\"5\" />\n",
                    line
                );
            }
            s += &format!(
                "      <conclusion duration=\"0.1\" outcome=\"{}\" resourceCount=\"1\" />\n",
                outcome
            );
            s += "    </assertionBatch>\n";
        }
        s + &format!(
            "    <conclusion endTime=\"t\" duration=\"0.1\" outcome=\"{}\" />\n  </method>\n",
            outcome
        )
    }

    pub(crate) fn report(methods: &[String]) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<boogie version=\"3.5.6.0\">\n{}</boogie>\n",
            methods.concat()
        )
    }

    fn check(line: u32, outcome: CheckOutcome) -> SplitCheck {
        SplitCheck {
            assertions: vec![(line, 5)],
            outcome,
        }
    }

    #[test]
    fn checks_and_procedure_outcomes_are_read() {
        let xml = report(&[method(
            "p",
            &[(&[17], "timeout"), (&[18], "invalid"), (&[19], "valid")],
            "errors",
        )]);
        let outcomes = parse_report(&xml, &procs(&["p"])).unwrap();
        assert_eq!(outcomes["p"], ProcedureReport {
            checks: vec![
                check(17, CheckOutcome::OutOfResources),
                check(18, CheckOutcome::Invalid),
                check(19, CheckOutcome::Valid),
            ],
            outcome: ProcedureOutcome::Errors,
        });
        let report = SplitReport {
            procedures: procs(&["p"]),
            outcomes: Some(outcomes),
        };
        assert!(report.has_inconclusive_outcome());
    }

    #[test]
    fn every_outcome_that_is_not_valid_is_recognized() {
        let xml = report(&[method(
            "p",
            &[
                (&[5], "outofresource"),
                (&[6], "outofmemory"),
                (&[7], "undetermined"),
                (&[8], "bounded"),
            ],
            "solverexception",
        )]);
        let outcomes = parse_report(&xml, &procs(&["p"])).unwrap();
        let checks = outcomes["p"]
            .checks
            .iter()
            .map(|check| check.outcome)
            .collect::<Vec<_>>();
        assert_eq!(checks, vec![
            CheckOutcome::OutOfResources,
            CheckOutcome::OutOfResources,
            CheckOutcome::Inconclusive,
            CheckOutcome::Inconclusive,
        ]);
        assert_eq!(outcomes["p"].outcome, ProcedureOutcome::Inconclusive);
        for (text, outcome) in [
            ("correct", ProcedureOutcome::Correct),
            ("errors", ProcedureOutcome::Errors),
            ("timedout", ProcedureOutcome::OutOfResources),
            ("outofresource", ProcedureOutcome::OutOfResources),
            ("outofmemory", ProcedureOutcome::OutOfResources),
            ("inconclusive", ProcedureOutcome::Inconclusive),
        ] {
            assert_eq!(ProcedureOutcome::parse(text), outcome);
        }
    }

    #[test]
    fn a_timed_out_procedure_without_checks_is_not_verified() {
        let xml = report(&[method("p", &[], "timedout")]);
        let report = SplitReport {
            procedures: procs(&["p"]),
            outcomes: parse_report(&xml, &procs(&["p"])),
        };
        assert_eq!(report.outcomes.as_ref().unwrap()["p"].checks, vec![]);
        assert!(report.has_inconclusive_outcome());
    }

    #[test]
    fn printed_failures_are_placed_in_their_procedures() {
        let program =
            "procedure {:timeLimit 3} {:msg_if_verifies \"x(1,2,3)\"} p$verify() returns ()\n\
            {\n    assert {:msg \"assert_failed(1,2,3): post-condition does not hold\"} a;\n}\n\
            procedure q$verify(x: int) returns ()\n{\n    assert b;\n}\n";
        let lines = ProgramLines::new(program);
        assert_eq!(
            lines.assertion_tag(3).as_deref(),
            Some("assert_failed(1,2,3): post-condition does not hold")
        );
        assert_eq!(lines.assertion_tag(7), None);
        assert_eq!(lines.procedure_at(2), Some("p$verify"));
        assert_eq!(lines.procedure_at(6), Some("q$verify"));
        assert_eq!(lines.procedure_at(9), Some("q$verify"));
        let out = "assert_failed(1,2,3): post-condition does not hold\nExecution trace:\n    \
            out.bpl(2,3): anon0\n*** MODEL\n*** END_MODEL\n\
            assert_failed(4,5,6): abort not covered\nExecution trace:\n    out.bpl(6,9): anon0\n\
            assert_failed(7,8,9): no trace\n";
        assert_eq!(printed_failures(out), vec![
            (
                "assert_failed(1,2,3): post-condition does not hold".to_string(),
                Some(2),
                true
            ),
            (
                "assert_failed(4,5,6): abort not covered".to_string(),
                Some(6),
                false
            ),
            ("assert_failed(7,8,9): no trace".to_string(), None, false),
        ]);
    }

    #[test]
    fn printed_failures_end_at_untagged_errors() {
        // A failure without a model, then an untagged error with its own trace and model: the
        // failure keeps neither.
        let out = "assert_failed(1,2,3): post-condition does not hold\n\
            out.bpl(9,5): Error: this assertion could not be proved\nExecution trace:\n    \
            out.bpl(8,3): anon0\n*** MODEL\n*** END_MODEL\n";
        assert_eq!(printed_failures(out), vec![(
            "assert_failed(1,2,3): post-condition does not hold".to_string(),
            None,
            false
        )]);
    }

    #[test]
    fn printed_failures_are_classified() {
        use PrintedKind::*;
        // `p` has tag A on lines 3 and 5 and tag B on line 4; `q`, not split, has tag A.
        let program = "procedure p() returns ()\n{\n    \
            assert {:msg \"assert_failed(1,2,3): post-condition does not hold\"} a;\n    \
            assert {:msg \"assert_failed(1,4,5): post-condition does not hold\"} b;\n    \
            assert {:msg \"assert_failed(1,2,3): post-condition does not hold\"} c;\n}\n\
            procedure q() returns ()\n{\n    \
            assert {:msg \"assert_failed(1,2,3): post-condition does not hold\"} a;\n}\n";
        // A failure with tag A or B, found at a line (none: no trace), with a model.
        let failure = |tag: &str, line: Option<u32>, model: bool| {
            let args = if tag == "A" { "1,2,3" } else { "1,4,5" };
            let mut s = format!("assert_failed({}): post-condition does not hold\n", args);
            if let Some(line) = line {
                s += &format!("Execution trace:\n    out.bpl({},3): anon0\n", line);
            }
            if model {
                s += "*** MODEL\n*** END_MODEL\n";
            }
            s
        };
        // The kinds of the failures in `out` with the checks of `p` (lines, outcome), where
        // `p` is an inconsistency check if `inconsistency`; no report read if `checks` is None.
        let kinds = |checks: Option<&[(&[u32], &str)]>, inconsistency: bool, out: &[String]| {
            let mut procedures = procs(&["p"]);
            procedures.get_mut("p").unwrap().inconsistency = inconsistency;
            let outcomes = checks.map(|checks| {
                parse_report(&report(&[method("p", checks, "errors")]), &procedures).unwrap()
            });
            let report = SplitReport {
                procedures,
                outcomes,
            };
            classify_printed_failures(&report, program, &out.concat())
                .into_iter()
                .map(|failure| failure.kind)
                .collect::<Vec<_>>()
        };
        let a_in_p = failure("A", Some(2), false);
        let timed_out: &[(&[u32], &str)] = &[(&[3], "timeout")];
        // The failure of a timed-out check.
        assert_eq!(
            kinds(Some(timed_out), false, std::slice::from_ref(&a_in_p)),
            vec![TimeoutEcho]
        );
        // Two failures with the tag of one timed-out check: more than it prints.
        assert_eq!(
            kinds(Some(timed_out), false, &[a_in_p.clone(), a_in_p.clone()]),
            vec![Counterexample; 2]
        );
        // One with a model and one without: only the one without can be the timed-out check's.
        assert_eq!(
            kinds(Some(timed_out), false, &[
                failure("A", Some(2), true),
                a_in_p.clone()
            ]),
            vec![Counterexample, TimeoutEcho]
        );
        // A check with the same tag failed: either check's failure.
        let failed_and_timed_out: &[(&[u32], &str)] = &[(&[3], "timeout"), (&[5], "invalid")];
        assert_eq!(
            kinds(
                Some(failed_and_timed_out),
                false,
                std::slice::from_ref(&a_in_p)
            ),
            vec![Ambiguous]
        );
        // With a model, it is the failed check's.
        assert_eq!(
            kinds(Some(failed_and_timed_out), false, &[failure(
                "A",
                Some(2),
                true
            )]),
            vec![Counterexample]
        );
        // A failed check of tag A and a timed-out one of tag B, each printed.
        let checks: &[(&[u32], &str)] = &[(&[3], "invalid"), (&[4], "timeout")];
        let b_in_p = failure("B", Some(2), false);
        assert_eq!(
            kinds(Some(checks), false, &[a_in_p.clone(), b_in_p.clone()]),
            vec![Counterexample, TimeoutEcho]
        );
        // The same in an inconsistency check: no counterexample of a failed check.
        assert_eq!(kinds(Some(checks), true, &[a_in_p.clone(), b_in_p]), vec![
            Counterexample,
            TimeoutEcho
        ]);
        // Found in `q`, which is not split, or in no known procedure.
        assert_eq!(
            kinds(Some(timed_out), false, &[
                failure("A", Some(9), false),
                failure("A", None, false)
            ]),
            vec![Counterexample; 2]
        );
        // Without the report's outcomes, no failure is taken for a timed-out check's.
        assert_eq!(kinds(None, false, std::slice::from_ref(&a_in_p)), vec![
            Counterexample
        ]);
        // The procedure each failure was found in.
        let report = SplitReport {
            procedures: procs(&["p"]),
            outcomes: None,
        };
        let classified = classify_printed_failures(
            &report,
            program,
            &(a_in_p + "assert_failed(1,2,3): expected to fail\n"),
        );
        assert_eq!(
            classified
                .iter()
                .map(|failure| (failure.procedure.as_deref(), failure.is_expected_to_fail()))
                .collect::<Vec<_>>(),
            vec![(Some("p"), false), (None, true)]
        );
    }

    #[test]
    fn outcomes_of_inconsistency_checks_are_not_counted() {
        let xml = report(&[
            method("p", &[(&[3], "timeout"), (&[4], "invalid")], "errors"),
            method("q", &[(&[7], "valid")], "correct"),
        ]);
        let mut procedures = procs(&["p", "q"]);
        procedures.get_mut("p").unwrap().inconsistency = true;
        let report = SplitReport {
            outcomes: parse_report(&xml, &procedures),
            procedures,
        };
        assert!(report.outcomes.is_some());
        assert!(!report.has_inconclusive_outcome());
        assert!(!report.has_failed_check());
    }

    #[test]
    fn procedures_that_are_not_split_are_ignored() {
        let xml = report(&[
            method("q", &[(&[3, 4], "timeout")], "timedout"),
            method("p", &[(&[9], "valid")], "correct"),
        ]);
        let outcomes = parse_report(&xml, &procs(&["p"])).unwrap();
        assert_eq!(outcomes.keys().collect::<Vec<_>>(), vec!["p"]);
        let report = SplitReport {
            procedures: procs(&["p"]),
            outcomes: Some(outcomes),
        };
        assert!(!report.has_inconclusive_outcome());
    }

    #[test]
    fn escaped_method_names_are_matched() {
        let xml = report(&[method(
            "$m.f&apos;u64&apos;$verify",
            &[(&[2], "valid")],
            "correct",
        )]);
        assert!(parse_report(&xml, &procs(&["$m.f'u64'$verify"])).is_some());
    }

    #[test]
    fn an_unreadable_report_gives_no_outcomes() {
        let p = procs(&["p"]);
        let complete = report(&[method("p", &[(&[1], "valid")], "correct")]);
        assert!(parse_report(&complete, &p).is_some());
        // Truncated.
        assert_eq!(parse_report(&complete[..complete.len() - 10], &p), None);
        // A split procedure is missing.
        let other = report(&[method("q", &[(&[1], "valid")], "correct")]);
        assert_eq!(parse_report(&other, &p), None);
        // A check or the procedure without an outcome.
        let no_check_outcome = complete.replacen("outcome=\"valid\"", "", 1);
        assert_eq!(parse_report(&no_check_outcome, &p), None);
        let no_outcome = complete.replacen("outcome=\"correct\"", "", 1);
        assert_eq!(parse_report(&no_outcome, &p), None);
        assert_eq!(parse_report("", &p), None);
        assert_eq!(parse_report("not xml at all", &p), None);
    }

    #[test]
    fn runs_of_one_file_and_seed_have_reports_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let boogie_file = dir.path().join("out.bpl").to_string_lossy().to_string();
        let first_file = ReportFile::create(&boogie_file, 3, false).unwrap();
        let second_file = ReportFile::create(&boogie_file, 3, false).unwrap();
        let (first, second) = (first_file.path.clone(), second_file.path.clone());
        assert_ne!(first, second);
        for path in [&first, &second] {
            assert!(path.starts_with(&format!("{}.", boogie_file)));
            assert!(path.ends_with(".seed3.xml"));
        }
        // Both reports exist at once; each run reads its own.
        std::fs::write(
            &first,
            report(&[method("p", &[(&[3], "valid")], "correct")]),
        )
        .unwrap();
        std::fs::write(
            &second,
            report(&[method("p", &[(&[3], "timeout")], "timedout")]),
        )
        .unwrap();
        let outcome = |file: &ReportFile| file.read(procs(&["p"])).outcomes.unwrap()["p"].outcome;
        assert_eq!(outcome(&first_file), ProcedureOutcome::Correct);
        assert_eq!(outcome(&second_file), ProcedureOutcome::OutOfResources);
        drop(first_file);
        drop(second_file);
        assert!(!std::path::Path::new(&first).exists());
        assert!(!std::path::Path::new(&second).exists());
    }

    /// Runs of two prover processes with the same process id (as in two containers) that share
    /// the output directory, the file and the seed: the second never takes the first's report.
    #[test]
    fn runs_with_the_same_process_id_have_reports_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let boogie_file = dir.path().join("out.bpl").to_string_lossy().to_string();
        let (first_counter, second_counter) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let first = ReportFile::create_numbered(&boogie_file, 3, false, 1, &first_counter).unwrap();
        let second =
            ReportFile::create_numbered(&boogie_file, 3, false, 1, &second_counter).unwrap();
        assert_eq!(first.path, format!("{}.1-0.seed3.xml", boogie_file));
        assert_eq!(second.path, format!("{}.1-1.seed3.xml", boogie_file));
        std::fs::write(
            &first.path,
            report(&[method("p", &[(&[3], "valid")], "correct")]),
        )
        .unwrap();
        // The second run's report is still empty: it reads no outcomes, not the first's.
        assert!(second.read(procs(&["p"])).outcomes.is_none());
        assert!(first.read(procs(&["p"])).outcomes.is_some());
        let paths = [first.path.clone(), second.path.clone()];
        drop(first);
        drop(second);
        assert!(paths
            .iter()
            .all(|path| !std::path::Path::new(path).exists()));
    }

    #[test]
    fn a_path_that_boogie_would_expand_gets_no_report() {
        let dir = tempfile::tempdir().unwrap();
        let boogie_file = dir
            .path()
            .join("out@PREFIX@.bpl")
            .to_string_lossy()
            .to_string();
        // Boogie would write the report of `out@PREFIX@.bpl.1-0.seed3.xml` here.
        let expanded = dir.path().join("out.bpl.1-0.seed3.xml");
        std::fs::write(&expanded, "another run's report").unwrap();
        assert!(
            ReportFile::create_numbered(&boogie_file, 3, false, 1, &AtomicUsize::new(0)).is_none()
        );
        assert!(ReportFile::create(&boogie_file, 3, false).is_none());
        assert_eq!(
            std::fs::read_to_string(&expanded).unwrap(),
            "another run's report"
        );
        let names = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["out.bpl.1-0.seed3.xml".to_string()]);
    }

    #[test]
    fn an_empty_or_unwritten_report_is_read_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let boogie_file = dir.path().join("out.bpl").to_string_lossy().to_string();
        // Created empty and never written by Boogie.
        let file = ReportFile::create(&boogie_file, 1, false).unwrap();
        assert_eq!(std::fs::read_to_string(&file.path).unwrap(), "");
        let report = file.read(procs(&["p"]));
        assert!(report.outcomes.is_none());
        assert!(!report.has_inconclusive_outcome());
        assert!(!report.has_failed_check());
        // Removed after the run.
        let path = file.path.clone();
        std::fs::remove_file(&path).unwrap();
        let report = file.read(procs(&["p"]));
        assert!(report.outcomes.is_none());
    }

    #[test]
    fn a_report_file_is_removed_unless_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| {
            dir.path()
                .join(format!("{}.xml", name))
                .to_string_lossy()
                .to_string()
        };
        // Removed when dropped, kept with `keep`.
        std::fs::write(path("drop"), "x").unwrap();
        let file = ReportFile {
            path: path("drop"),
            keep: false,
        };
        drop(file);
        assert!(!std::path::Path::new(&path("drop")).exists());
        std::fs::write(path("keep"), "x").unwrap();
        drop(ReportFile {
            path: path("keep"),
            keep: true,
        });
        assert!(std::path::Path::new(&path("keep")).exists());
    }
}
