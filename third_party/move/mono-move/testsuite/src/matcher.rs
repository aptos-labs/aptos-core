// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Matches CHECK directives against VM outputs.

use crate::{
    parser::{Check, MatchKind},
    runner::{Output, ParityOutcome},
};
use anyhow::bail;

/// Matches each directive against the output it selects. `CHECK-GC-COUNT` requires a
/// count from MonoMove, even when the expected count is zero.
pub(crate) fn check_output(
    checks: &[Check],
    v1: &Output,
    v2: &Output,
    v2_gc_count: Option<usize>,
) -> anyhow::Result<()> {
    for check in checks {
        let (label, expected, kind, actual) = match check {
            Check::GcCount(expected) => {
                let Some(actual) = v2_gc_count else {
                    bail!(
                        "CHECK-GC-COUNT: V2 did not start executing the function, so it has no \
                         GC count:\n  V2: {}",
                        v2.display,
                    );
                };
                if actual != *expected {
                    bail!(
                        "CHECK-GC-COUNT mismatch (V2):\n  expected: {}\n  actual:   {}",
                        expected,
                        actual,
                    );
                }
                continue;
            },
            Check::ErrorParity => {
                check_error_parity(v1, v2)?;
                continue;
            },
            Check::V1(expected, kind) => ("V1", expected.as_str(), *kind, v1.display.as_str()),
            Check::V2(expected, kind) => ("V2", expected.as_str(), *kind, v2.display.as_str()),
        };
        let actual = actual.trim_end();
        let expected_trimmed = expected.trim_end();
        let matched = match kind {
            MatchKind::Exact => actual == expected_trimmed,
            MatchKind::Substring => actual.contains(expected_trimmed),
        };
        if !matched {
            let label_suffix = match kind {
                MatchKind::Exact => "",
                MatchKind::Substring => "-SUBSTR",
            };
            bail!(
                "CHECK-{}{} mismatch:\n  expected: {}\n  actual:   {}",
                label,
                label_suffix,
                expected,
                actual,
            );
        }
    }
    Ok(())
}

/// Asserts that MonoMove's mapped status, sub-status, message, and error
/// location match V1's failure.
fn check_error_parity(v1: &Output, v2: &Output) -> anyhow::Result<()> {
    let expected = match &v1.parity {
        ParityOutcome::Comparable(expected) => expected,
        // A Move abort is not a VM error, so it never reaches the mapping this
        // directive checks. Both VMs render aborts identically, so `CHECK:`
        // already compares the code, message, and location.
        ParityOutcome::Aborted => bail!(
            "CHECK-ERROR-PARITY does not cover Move aborts, use CHECK: instead:\n  V1: {}",
            v1.display,
        ),
        // V1 is the reference: it defines the expected value, so it has to fail
        // for there to be one.
        ParityOutcome::NoFailure => bail!(
            "CHECK-ERROR-PARITY: V1 raised no VM error, so there is none to match:\n  V1: {}",
            v1.display,
        ),
        ParityOutcome::Unmappable => unreachable!("V1 states its own errors"),
    };
    match &v2.parity {
        ParityOutcome::Comparable(actual) if actual.agrees_with(expected) => Ok(()),
        ParityOutcome::Comparable(actual) => bail!(
            "CHECK-ERROR-PARITY mismatch:\n  V1: {}\n  V2: {}",
            expected,
            actual,
        ),
        ParityOutcome::Aborted => bail!(
            "CHECK-ERROR-PARITY: V2 aborted where V1 raised an error:\n  V1: {}\n  V2: {}",
            expected,
            v2.display,
        ),
        ParityOutcome::NoFailure => bail!(
            "CHECK-ERROR-PARITY: V2 raised no VM error, but V1 did:\n  V1: {}\n  V2: {}",
            expected,
            v2.display,
        ),
        ParityOutcome::Unmappable => bail!(
            "CHECK-ERROR-PARITY: V2 cannot state what V1 reports for its failure:\n  \
             V1: {}\n  V2: {}",
            expected,
            v2.display,
        ),
    }
}
