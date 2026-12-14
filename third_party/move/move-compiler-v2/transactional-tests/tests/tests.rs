// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Runs the Compiler V2 transactional tests defined by the shared test matrix.

use itertools::Itertools;
use libtest_mimic::{Arguments, Trial};
use move_command_line_common::testing::add_exp_suffix;
use move_compiler_v2::logging;
use move_transactional_test_matrix::{CompilerV2Payload, MatrixConfig, VmBackend, COMPILER_V2};
use move_transactional_test_runner::{
    framework::{BaselineTarget, UpdatePolicy},
    vm_test_harness,
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

/// Resolves an ordinary corpus expectation against the paired Verex overlay.
/// The pure path decision and its update-mode controls live in
/// `move_model_exchange::overlay`; this adapter supplies the two checkout roots.
fn aptos_core_root() -> Result<PathBuf, String> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..");
    move_compiler_v2::verex::aptos_core_root_for_workspace(&workspace)
        .map_err(|err| format!("{err:#}"))
}

fn effective_expectation_path(ordinary: &Path) -> Result<PathBuf, String> {
    if !move_compiler_v2::verex::verex_root_is_set() {
        return Ok(ordinary.to_path_buf());
    }
    move_compiler_v2::verex::resolve_expectation_baseline(ordinary, &aptos_core_root()?)
        .map_err(|err| format!("{err:#}"))
}

fn overlay_corpus_root() -> Result<Option<PathBuf>, String> {
    if !move_compiler_v2::verex::verex_root_is_set() {
        return Ok(None);
    }
    let corpus =
        fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR"))).map_err(|err| err.to_string())?;
    let relative = corpus
        .strip_prefix(aptos_core_root()?)
        .map_err(|err| err.to_string())?;
    Ok(Some(
        move_compiler_v2::verex::verex_root()
            .map_err(|err| format!("{err:#}"))?
            .join(move_compiler_v2::verex::OVERLAY_APTOS_CORE_REL)
            .join(relative),
    ))
}

fn run(
    identity: &str,
    config: &'static MatrixConfig<CompilerV2Payload>,
) -> datatest_stable::Result<()> {
    logging::setup_logging_for_testing(None);
    let resolution = COMPILER_V2
        .resolve(config, identity, VmBackend::V1)
        .expect("the trial was registered, so the config selects its source");
    let ordinary = add_exp_suffix(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join(identity),
        resolution.canonical_exp_suffix.as_deref(),
    );
    let baseline = effective_expectation_path(&ordinary)
        .map_err(|err| -> Box<dyn std::error::Error> { err.into() })?;
    if baseline == ordinary {
        vm_test_harness::run_test_with_config_and_exp_suffix(
            (COMPILER_V2.test_run_config)(&resolution),
            Path::new(identity),
            &resolution.canonical_exp_suffix,
        )
    } else {
        vm_test_harness::run_test_with_config_and_baseline(
            (COMPILER_V2.test_run_config)(&resolution),
            Path::new(identity),
            &BaselineTarget::at(baseline, UpdatePolicy::CreateOrUpdate),
        )
    }
}

const FAILURE_MARKERS: &[&str] = &[
    "bug:",
    "Error: compilation errors:",
    "LINKER_ERROR",
    "exiting with Verex stackless-bytecode checks failed",
    "exiting with bytecode verification errors",
];
const INLINED_DEPENDENCY_WARNING: &str =
    " used inlined bodies whose own source verification was not complete:";

/// Returns every failure marker in an effective positive baseline. The
/// approved inlined-dependency observation is classified separately from an
/// unexpected warning; compiler, bytecode and linker failures stay failures.
fn unexpected_failure_markers(output: &str) -> Vec<&'static str> {
    let mut markers = FAILURE_MARKERS
        .iter()
        .copied()
        .filter(|marker| output.contains(marker))
        .collect_vec();
    let has_unexpected_warning = output.lines().any(|line| {
        let warning_count = line.matches("warning:").count();
        warning_count > 0 && (warning_count != 1 || !line.contains(INLINED_DEPENDENCY_WARNING))
    });
    if has_unexpected_warning {
        markers.push("warning:");
    }
    markers
}

fn collect_effective_positive_baselines(
    corpus_root: &Path,
    effective: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    for entry in WalkDir::new(corpus_root.join("tests/verex"))
        .min_depth(1)
        .into_iter()
        .flatten()
    {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let is_negative = name.starts_with("reject_");
        let is_differential = path
            .to_string_lossy()
            .contains("/borrow_checker/verex_permissive_");
        if !name.ends_with(".exp") || is_negative || is_differential {
            continue;
        }
        effective.insert(effective_expectation_path(path)?);
    }
    Ok(())
}

/// Every effective baseline of a Verex test which is not a negative one must
/// record a compilation that worked: a recorded failure is a result nobody
/// meant to keep. With no root this reads the ordinary aptos-core corpus. With
/// a root the union of ordinary paths and overlay-only files is resolved and
/// deduplicated, so deleting an old-pin duplicate cannot hide a shadow.
fn positive_verex_baselines_are_clean() -> Result<(), String> {
    let mut effective = BTreeSet::new();
    collect_effective_positive_baselines(Path::new(env!("CARGO_MANIFEST_DIR")), &mut effective)?;
    if let Some(overlay_root) = overlay_corpus_root()? {
        collect_effective_positive_baselines(&overlay_root, &mut effective)?;
    }
    let mut failures = vec![];
    for path in effective {
        let output = fs::read_to_string(&path).map_err(|error| error.to_string())?;
        for marker in unexpected_failure_markers(&output) {
            failures.push(format!("{} contains `{marker}`", path.display()));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "positive Verex baselines must not record compilation or linker failures:\n{}",
            failures.join("\n")
        ))
    }
}

fn positive_baseline_marker_classification_control() -> Result<(), String> {
    let intended = "warning: `0x0::M::f` used inlined bodies whose own source verification was not complete: `0x0::M::g` (not_attempted).";
    if !unexpected_failure_markers(intended).is_empty() {
        return Err("intended inlined_dependency warning was not classified separately".into());
    }
    for (output, marker) in [
        ("warning: unexpected verifier warning", "warning:"),
        ("bug: unexpected internal failure", "bug:"),
        ("Error: compilation errors:", "Error: compilation errors:"),
        ("LINKER_ERROR", "LINKER_ERROR"),
        (
            "warning: unexpected; warning: `f` used inlined bodies whose own source verification was not complete:",
            "warning:",
        ),
    ] {
        if !unexpected_failure_markers(output).contains(&marker) {
            return Err(format!("failed to detect `{marker}` in effective baseline"));
        }
    }
    Ok(())
}

fn main() {
    let has_verex_root = move_compiler_v2::verex::verex_root_is_set();
    // The test runs from the corpus root, so each identity is a valid relative
    // source path.
    let identities = COMPILER_V2.sources(Path::new("."));
    let mut ignored_lean = false;
    let mut tests = COMPILER_V2
        .configs
        .iter()
        .flat_map(|config| {
            identities
                .iter()
                .filter(|identity| config.selects(identity))
                .map(|identity| {
                    let prompt = format!("compiler-v2-txn[config={}]::{}", config.name, identity);
                    let requires_lean = identity.ends_with(".lean");
                    if requires_lean && !has_verex_root {
                        ignored_lean = true;
                    }
                    let identity = identity.clone();
                    Trial::test(prompt, move || {
                        run(&identity, config).map_err(|err| format!("{:?}", err).into())
                    })
                    .with_ignored_flag(requires_lean && !has_verex_root)
                })
                .collect_vec()
        })
        .collect_vec();
    tests.push(Trial::test("verex-positive-baselines-are-clean", || {
        positive_verex_baselines_are_clean().map_err(Into::into)
    }));
    tests.push(Trial::test(
        "verex-positive-baseline-marker-classification",
        || positive_baseline_marker_classification_control().map_err(Into::into),
    ));
    tests.sort_unstable_by(|a, b| a.name().cmp(b.name()));
    let args = Arguments::from_args();
    if ignored_lean && !args.list && !args.ignored && !args.include_ignored {
        eprintln!(
            "ignoring Verex transactional .lean trials: {}",
            move_compiler_v2::verex::VEREX_ROOT_UNSET_MESSAGE
        );
    }
    libtest_mimic::run(&args, tests).exit()
}
