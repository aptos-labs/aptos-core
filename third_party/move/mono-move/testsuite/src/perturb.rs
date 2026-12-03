// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The test harness chooses perturbations for each MonoMove run. A step's
//! `--perturb` overrides `MONO_PERTURB`. With neither, the run is unperturbed.
//! Baseline updates always run unperturbed. Only the harness reads `MONO_PERTURB`.

use anyhow::{anyhow, Result};
use mono_move_core::PerturbConfig;
use move_command_line_common::testing::read_env_update_baseline;
use std::{
    env::{self, VarError},
    io::{self, Write},
    sync::OnceLock,
};

/// Default perturbation spec for steps that omit `--perturb`.
pub const MONO_PERTURB: &str = "MONO_PERTURB";

/// Resolves a step's `--perturb` spec against the process-wide `MONO_PERTURB`
/// default. An unset or empty default disables perturbation. An invalid default
/// is an error even for steps with an explicit spec.
///
/// With debug assertions, an explicit spec replaces the entire default. For
/// example, `--perturb poison` overrides `MONO_PERTURB=gc`, and `--perturb none`
/// disables it. Invalid explicit specs are errors, including during baseline updates.
/// Without debug assertions, explicit specs are ignored without parsing. Only the
/// empty spec or `none` is accepted as a default in that build.
///
/// Baseline updates (`UPDATE_BASELINE`, `UPBL`, or `UB`) reject any non-empty
/// `MONO_PERTURB` and run every step unperturbed.
pub fn resolve(explicit: Option<&str>) -> Result<PerturbConfig> {
    decide(
        harness_default()?,
        explicit,
        read_env_update_baseline(),
        PerturbConfig::AVAILABLE,
    )
}

/// The decision of [`resolve`] for the step spec `explicit`, given the
/// `MONO_PERTURB` configuration `default`, whether a baseline update is
/// requested, and whether this build can perturb.
fn decide(
    default: PerturbConfig,
    explicit: Option<&str>,
    update_baseline: bool,
    available: bool,
) -> Result<PerturbConfig> {
    let explicit = match explicit {
        Some(spec) if available => {
            Some(PerturbConfig::parse(spec).map_err(|err| anyhow!("--perturb {spec:?}: {err}"))?)
        },
        Some(_) | None => None,
    };
    if update_baseline {
        return Ok(PerturbConfig::NONE);
    }
    Ok(explicit.unwrap_or(default))
}

/// The configuration `MONO_PERTURB` sets, read once per process.
fn harness_default() -> Result<PerturbConfig> {
    static DEFAULT: OnceLock<Result<PerturbConfig, String>> = OnceLock::new();
    DEFAULT
        .get_or_init(read_harness_default)
        .clone()
        .map_err(|err| anyhow!(err))
}

/// Reads the harness default. A valid non-empty setting is announced on stderr
/// for ordinary runs and rejected during baseline updates.
fn read_harness_default() -> Result<PerturbConfig, String> {
    let spec = match env::var(MONO_PERTURB) {
        Ok(spec) if !spec.is_empty() => spec,
        Ok(_) | Err(VarError::NotPresent) => return Ok(PerturbConfig::NONE),
        Err(VarError::NotUnicode(spec)) => {
            return Err(format!("{MONO_PERTURB}={spec:?} is not valid Unicode"))
        },
    };
    let perturb =
        PerturbConfig::parse(&spec).map_err(|err| format!("{MONO_PERTURB}={spec:?}: {err}"))?;
    if read_env_update_baseline() {
        return Err(format!(
            "{MONO_PERTURB}={spec:?} is set, so baselines are not updated: output of a perturbed \
             run must not become a baseline. Unset {MONO_PERTURB} to update baselines."
        ));
    }
    // Written to the stream itself: the standard test harness captures
    // `eprintln!` output of passing tests.
    writeln!(
        io::stderr(),
        "{MONO_PERTURB}: MonoMove runs under perturbation `{perturb}` unless a step sets its own \
         --perturb"
    )
    .map_err(|err| format!("cannot announce {MONO_PERTURB}: {err}"))?;
    Ok(perturb)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(spec: &str) -> PerturbConfig {
        PerturbConfig::parse(spec).expect("the spec parses")
    }

    /// The configuration of a step with spec `explicit` under `default`, with
    /// no baseline update requested, in a build that can perturb.
    fn decided(default: PerturbConfig, explicit: Option<&str>) -> PerturbConfig {
        decide(default, explicit, false, true).expect("the decision succeeds")
    }

    #[test]
    fn explicit_spec_replaces_the_default() {
        if !PerturbConfig::AVAILABLE {
            return;
        }
        let default = parsed("poison,layout=7");
        assert_eq!(decided(default, Some("none")), PerturbConfig::NONE);
        assert_eq!(decided(default, Some("gc,skip=dce")), parsed("gc,skip=dce"));
        assert_eq!(decided(default, None), default);
        assert_eq!(decided(PerturbConfig::NONE, Some("gc")), parsed("gc"));
        let err = decide(default, Some("none,gc"), false, true)
            .expect_err("a malformed explicit spec is an error");
        assert!(err.to_string().contains("--perturb \"none,gc\""), "{err}");
    }

    /// While a baseline update is requested every step runs unperturbed, but a
    /// malformed explicit spec is still an error.
    #[test]
    fn baseline_update_runs_unperturbed() {
        if !PerturbConfig::AVAILABLE {
            return;
        }
        let default = parsed("poison,layout=7");
        for explicit in [None, Some("none"), Some("gc")] {
            assert_eq!(
                decide(default, explicit, true, true).expect("the decision succeeds"),
                PerturbConfig::NONE,
                "{explicit:?}"
            );
        }
        decide(default, Some("bogus"), true, true)
            .expect_err("a malformed explicit spec is an error");
    }

    #[test]
    fn unavailable_perturbation_ignores_explicit_specs() {
        for explicit in [None, Some("none"), Some("gc"), Some("bogus")] {
            assert_eq!(
                decide(PerturbConfig::NONE, explicit, false, false).expect("the decision succeeds"),
                PerturbConfig::NONE,
                "{explicit:?}"
            );
        }
    }
}
