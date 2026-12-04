// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Runs the Compiler V2 transactional tests defined by the shared test matrix.

use itertools::Itertools;
use libtest_mimic::{Arguments, Trial};
use move_compiler_v2::logging;
use move_transactional_test_matrix::{CompilerV2Payload, MatrixConfig, VmBackend, COMPILER_V2};
use move_transactional_test_runner::vm_test_harness;
use std::{
    fs,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

fn run(
    identity: &str,
    config: &'static MatrixConfig<CompilerV2Payload>,
) -> datatest_stable::Result<()> {
    logging::setup_logging_for_testing(None);
    let resolution = COMPILER_V2
        .resolve(config, identity, VmBackend::V1)
        .expect("the trial was registered, so the config selects its source");
    vm_test_harness::run_test_with_config_and_exp_suffix(
        (COMPILER_V2.test_run_config)(&resolution),
        Path::new(identity),
        &resolution.canonical_exp_suffix,
    )
}

/// Whether the `verex-rust-move` driver compiler-v2 runs for a `.rs` source
/// exists. Its default location under `VEREX_ROOT` and the overriding variable
/// are the ones the compiler's Rust adapter reads.
fn rust_driver_available() -> bool {
    std::env::var_os("VEREX_RUST_MOVE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            move_compiler_v2::verex::verex_root()
                .ok()
                .map(|root| root.join("verex-rust-move/.lake/build/bin/verex-rust-move"))
        })
        .is_some_and(|path| path.exists())
}

/// Every baseline of a Verex or Rust test which is not a negative one must
/// record a compilation that worked: a recorded failure is a result nobody
/// meant to keep.
fn positive_verex_baselines_are_clean() -> Result<(), String> {
    const FAILURE_MARKERS: &[&str] = &[
        "warning:",
        "bug:",
        "Error: compilation errors:",
        "LINKER_ERROR",
        "exiting with Verex stackless-bytecode checks failed",
        "exiting with bytecode verification errors",
    ];
    let mut failures = vec![];
    for entry in ["tests/verex", "tests/verex-rust"]
        .into_iter()
        .flat_map(|root| WalkDir::new(root).min_depth(1).into_iter().flatten())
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
        let output = fs::read_to_string(path).map_err(|error| error.to_string())?;
        for marker in FAILURE_MARKERS {
            if output.contains(marker) {
                failures.push(format!("{} contains `{marker}`", path.display()));
            }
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

fn main() {
    let has_verex_root = move_compiler_v2::verex::verex_root_is_set();
    let has_rust_driver = rust_driver_available();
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
                    let requires_rust_driver = identity.ends_with(".rs");
                    let identity = identity.clone();
                    Trial::test(prompt, move || {
                        run(&identity, config).map_err(|err| format!("{:?}", err).into())
                    })
                    .with_ignored_flag(
                        (requires_lean && !has_verex_root)
                            || (requires_rust_driver && !has_rust_driver),
                    )
                })
                .collect_vec()
        })
        .collect_vec();
    tests.push(Trial::test("verex-positive-baselines-are-clean", || {
        positive_verex_baselines_are_clean().map_err(Into::into)
    }));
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
