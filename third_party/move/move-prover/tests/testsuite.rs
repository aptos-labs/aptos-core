// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use anyhow::anyhow;
use codespan_reporting::term::termcolor::Buffer;
use itertools::Itertools;
use libtest_mimic::{Arguments, Trial};
use log::{info, warn};
use move_command_line_common::{
    env::read_env_var,
    testing::{read_env_update_baseline, EXP_EXT},
};
use move_model::metadata::LanguageVersion;
use move_model_exchange::{
    overlay::{self, LeanBaseline},
    roots,
};
use move_prover::{cli::Options, run_move_prover_v2, verex};
use move_prover_test_utils::{baseline_test::verify_or_update_baseline, extract_test_directives};
use once_cell::sync::OnceCell;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use tempfile::TempDir;
use walkdir::WalkDir;

const ENV_FLAGS: &str = "MVP_TEST_FLAGS";
const ENV_TEST_EXTENDED: &str = "MVP_TEST_X";
const ENV_TEST_FEATURE: &str = "MVP_TEST_FEATURE";
const ENV_TEST_ON_CI: &str = "MVP_TEST_ON_CI";
/// The Verex verifier the tests run, when set by the caller (see `verex`).
const ENV_VEREX_MOVE_EXE: &str = "VEREX_MOVE_EXE";

static NOT_CONFIGURED_WARNED: AtomicBool = AtomicBool::new(false);

struct LeanRoots {
    verex_root: PathBuf,
    aptos_core_root: PathBuf,
}

static LEAN_ROOTS: OnceCell<LeanRoots> = OnceCell::new();

enum Baseline {
    Plain(PathBuf),
    Lean(LeanBaseline),
}

fn aptos_core_workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// Validates `VEREX_ROOT` and `APTOS_CORE_ROOT` for the `lean` feature and
/// sets canonical `APTOS_CORE_ROOT` for child `verex-move` processes.
///
/// Must be called from `main()` before `libtest_mimic::run` spawns threads.
fn init_lean_roots() -> anyhow::Result<&'static LeanRoots> {
    LEAN_ROOTS.get_or_try_init(|| {
        let verex_root = roots::verex_root()?;
        let aptos_core_root =
            roots::aptos_core_root_for_workspace(&aptos_core_workspace_root())?;
        // SAFETY: called from `main()` before `libtest_mimic::run` spawns
        // worker threads.
        unsafe {
            std::env::set_var(roots::APTOS_CORE_ROOT_ENV, &aptos_core_root);
        }
        Ok(LeanRoots {
            verex_root,
            aptos_core_root,
        })
    })
}

fn lean_roots() -> anyhow::Result<&'static LeanRoots> {
    LEAN_ROOTS.get_or_try_init(|| {
        let verex_root = roots::verex_root()?;
        let aptos_core_root =
            roots::aptos_core_root_for_workspace(&aptos_core_workspace_root())?;
        Ok(LeanRoots {
            verex_root,
            aptos_core_root,
        })
    })
}

/// A struct to describe a feature to test.
struct Feature {
    /// Name of this feature.
    name: &'static str,
    /// Flags specific to this feature.
    flags: &'static [&'static str],
    /// Inclusion mode.
    inclusion_mode: InclusionMode,
    /// True if the tests should only be run if requested by MVP_TEST_FEATURE
    only_if_requested: bool,
    /// Whether this feature will be tested in CI.
    enable_in_ci: bool,
    /// Whether this feature has as a separate baseline file.
    separate_baseline: bool,
    /// A static function pointer to the runner to be used for datatest. Since datatest
    /// does not support function values and closures, we need to have a different runner for
    /// each feature
    runner: fn(&Path) -> anyhow::Result<()>,
    /// A predicate to be called on the path determining whether the feature is enabled.
    /// The first name is the name of the test group, the second the path to the test
    /// source.
    enabling_condition: fn(&str, &str) -> bool,
}

/// An inclusion mode. A feature may be run in one of these modes.
#[derive(Clone, Copy)]
enum InclusionMode {
    /// Only a test which has the comment `// also_include_for: <feature>` will be included.
    #[allow(dead_code)]
    Explicit,
    /// Every test will be included unless it has the comment `// exclude_for: <feature>`.
    Implicit,
}

fn get_features() -> &'static [Feature] {
    static TESTED_FEATURES: OnceCell<Vec<Feature>> = OnceCell::new();
    TESTED_FEATURES.get_or_init(|| {
        vec![
            // Tests the default configuration with the v2 compiler chain
            Feature {
                name: "default",
                flags: &[],
                inclusion_mode: InclusionMode::Implicit,
                enable_in_ci: true,
                only_if_requested: false,
                separate_baseline: false, // different traces in .exp file
                runner: |p| test_runner_for_feature(p, get_feature_by_name("default")),
                enabling_condition: |_, _| true,
            },
            // Tests with cvc5 as a backend for boogie.
            Feature {
                name: "cvc5",
                flags: &["--use-cvc5"],
                inclusion_mode: InclusionMode::Implicit,
                enable_in_ci: false, // Do not enable in CI until we have more data about stability
                only_if_requested: true, // Only run if requested
                separate_baseline: false,
                runner: |p| test_runner_for_feature(p, get_feature_by_name("cvc5")),
                enabling_condition: |group, _| group == "unit",
            },
            // Tests with the Lean-based Verex verifier, whose messages differ
            // from Boogie's. A function's verification gets the verifier's
            // default heartbeat budget, as on the command line.
            Feature {
                name: "lean",
                flags: &["--lean"],
                inclusion_mode: InclusionMode::Implicit,
                enable_in_ci: false,
                only_if_requested: true,
                separate_baseline: true,
                runner: |p| test_runner_for_feature(p, get_feature_by_name("lean")),
                enabling_condition: |group, _| group == "unit",
            },
        ]
    })
}

fn get_feature_by_name(name: &str) -> &'static Feature {
    for feature in get_features() {
        if feature.name == name {
            return feature;
        }
    }
    panic!("feature not found")
}

/// Test runner for a given feature.
fn test_runner_for_feature(path: &Path, feature: &Feature) -> anyhow::Result<()> {
    // Use the below + `cargo test -- --test-threads=1` to identify a long running test
    // println!(">>> testing {}", path.to_string_lossy().to_string());

    info!(
        "testing {} with feature `{}` (flags = `{}`)",
        path.display(),
        feature.name,
        feature.flags.iter().map(|s| s.to_string()).join(" ")
    );

    let temp_dir = TempDir::new()?;
    std::fs::create_dir_all(temp_dir.path())?;
    let (mut args, baseline) = get_flags_and_baseline(temp_dir.path(), path, feature)?;

    args.insert(0, "mvp_test".to_owned());
    args.push("--verbose=warn".to_owned());
    // TODO: timeouts aren't handled correctly by the boogie wrapper but lead to hang. Determine
    //   reasons and reactivate.
    // args.push("--num-instances=2".to_owned()); // run two Boogie instances with different seeds
    // args.push("--sequential".to_owned());

    // Move source.
    args.push(path.to_string_lossy().to_string());

    let mut options = Options::create_from_args(&args)?;
    options.setup_logging_for_test();
    let baseline_valid = if options.lean {
        true
    } else {
        let no_tools = read_env_var("BOOGIE_EXE").is_empty()
            || !options.backend.use_cvc5 && read_env_var("Z3_EXE").is_empty()
            || options.backend.use_cvc5 && read_env_var("CVC5_EXE").is_empty();
        if no_tools {
            options.prover.generate_only = true;
            if NOT_CONFIGURED_WARNED
                .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                warn!(
                    "Prover tools are not configured, verification tests will be skipped. \
            See https://github.com/move-language/move/tree/main/language/move-prover/doc/user/install.md \
            for instructions."
                );
            }
        }
        options.backend.check_tool_versions()?;
        !no_tools || !extract_test_directives(path, "// no-boogie-test")?.is_empty()
    };
    options.prover.stable_test_output = true;
    options.backend.stable_test_output = true;

    let mut error_writer = Buffer::no_color();
    options.language_version = Some(LanguageVersion::latest());
    let result = run_move_prover_v2(&mut error_writer, options, vec![]);
    // A failure of the verifier's harness is no verification result and
    // never a baseline.
    if let Err(err) = &result {
        if err.downcast_ref::<verex::HarnessFailure>().is_some() {
            return Err(anyhow!(
                "Verex harness failure, baseline not updated: {}",
                err
            ));
        }
    }
    let mut diags = match result {
        Ok(()) => "".to_string(),
        Err(err) => format!("Move prover returns: {}\n", err),
    };
    if baseline_valid {
        diags += &String::from_utf8_lossy(&error_writer.into_inner());
        match baseline {
            Some(Baseline::Plain(ref path)) => verify_or_update_baseline(path.as_path(), &diags)?,
            Some(Baseline::Lean(ref lean_baseline)) => {
                if read_env_update_baseline() {
                    lean_baseline.update_with(diags.is_empty(), |path| {
                        verify_or_update_baseline(path, &diags)
                    })?;
                } else {
                    verify_or_update_baseline(lean_baseline.path.as_path(), &diags)?;
                }
            },
            None if !diags.is_empty() => {
                return Err(anyhow!(
                    "Unexpected prover output (expected none): {}",
                    diags
                ));
            },
            None => {},
        }
    }

    Ok(())
}

/// Returns flags and baseline file for this test run
fn get_flags_and_baseline(
    temp_dir: &Path,
    path: &Path,
    feature: &Feature,
) -> anyhow::Result<(Vec<String>, Option<Baseline>)> {
    // Determine the way how to configure tests based on directory of the path.
    let path_str = path.to_string_lossy();

    let use_aptos_stdlib = !extract_test_directives(path, "// use-aptos-stdlib")?.is_empty();
    let mut dep_flags = if !use_aptos_stdlib {
        // stdlib is commonly required
        vec![
            "--dependency=../move-stdlib/sources",
            "--dependency=../move-stdlib/nursery/sources",
        ]
    } else {
        vec!["--dependency=../../../aptos-move/framework/move-stdlib/sources"]
    };
    if !use_aptos_stdlib {
        dep_flags.push("--dependency=../extensions/move-table-extension/sources");
    }

    let (base_flags, baseline) =
        if path_str.contains("diem-framework/") || path_str.contains("move-stdlib/") {
            (dep_flags, None)
        } else if feature.name == "lean" {
            let roots = lean_roots()?;
            let lean_baseline = overlay::resolve_lean_baseline(
                path,
                &roots.aptos_core_root,
                &roots.verex_root,
                read_env_update_baseline(),
            )?;
            (dep_flags, Some(Baseline::Lean(lean_baseline)))
        } else {
            let feature_name = feature.name.to_string();
            let separate_baseline = feature.separate_baseline
                || extract_test_directives(path, "// separate_baseline: ")?.contains(&feature_name);
            (
                dep_flags,
                Some(Baseline::Plain(path.with_extension(
                    if separate_baseline {
                        format!("{}_exp", feature.name)
                    } else {
                        EXP_EXT.to_string()
                    },
                ))),
            )
        };
    let mut flags = base_flags.iter().map(|s| (*s).to_string()).collect_vec();

    // Add flag assigning an address to the stdlib.
    flags.push("--named-addresses".to_string());
    flags.push("std=0x1".to_string());

    // Add flag assigning an address to stdlib extensions.
    flags.push("extensions=0x2".to_string());

    // Add flags specific to the feature.
    flags.extend(feature.flags.iter().map(|f| f.to_string()));

    // Add flags specified in the source.
    flags.extend(extract_test_directives(path, "// flag:")?);

    // Add flags specified via environment variable.
    flags.extend(shell_words::split(&read_env_var(ENV_FLAGS))?);

    // Create a temporary file for output. We inject the modifier to potentially prevent
    // any races between similar named files in different directories, as it appears TempPath
    // isn't working always.
    let base_name = format!("{}.bpl", path.file_stem().unwrap().to_str().unwrap());
    let output = temp_dir.join(base_name).to_str().unwrap().to_string();
    flags.push(format!("--output={}", output));
    Ok((flags, baseline))
}

/// Collects the enabled tests.
fn collect_enabled_tests(tests: &mut Vec<Trial>, group: &str, feature: &Feature, path: &str) {
    let mut test_groups: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    let mut p = PathBuf::new();
    p.push(path);
    for entry in WalkDir::new(p.clone())
        .follow_links(false)
        .min_depth(1)
        .into_iter()
        .flatten()
    {
        if !entry.file_name().to_string_lossy().ends_with(".move") {
            continue;
        }

        let path = entry.path();
        let mut included = match feature.inclusion_mode {
            InclusionMode::Implicit => !extract_test_directives(path, "// exclude_for: ")
                .unwrap_or_default()
                .iter()
                .any(|s| s.as_str() == feature.name),
            InclusionMode::Explicit => extract_test_directives(path, "// also_include_for: ")
                .unwrap_or_default()
                .iter()
                .any(|s| s.as_str() == feature.name),
        };
        if included && read_env_var(ENV_TEST_ON_CI) == "1" {
            included = feature.enable_in_ci
                && extract_test_directives(path, "// no_ci:")
                    .unwrap_or_default()
                    .is_empty();
        }
        let path_str = path.to_string_lossy().to_string();
        if included {
            included = (feature.enabling_condition)(group, &path_str);
        }
        if included {
            test_groups.entry(feature.name).or_default().push(path_str);
        }
    }

    for (name, files) in test_groups {
        let feature = get_feature_by_name(name);
        let ignore_lean = feature.name == "lean" && !verex::verifier_configured();
        for file in files {
            let prompt = format!("prover {}[{}]::{}", group, feature.name, file);
            let runner = feature.runner;
            let path = PathBuf::from(file);
            tests.push(
                Trial::test(prompt, move || {
                    runner(&path).map_err(|err| format!("{:?}", err).into())
                })
                .with_ignored_flag(ignore_lean),
            )
        }
    }
}

/// Takes the private copy of the Verex verifier the `lean` tests run, into
/// a directory under `target/tmp` that lives as long as the returned guard:
/// a concurrent build of the live Lean packages cannot change what the tests
/// load. When `VEREX_MOVE_EXE` is set, the caller's executable is run as is
/// instead of snapshotting `$VEREX_ROOT/verex-move` (`VEREX_ROOT` is still
/// required for overlay lookup, validated by `init_lean_roots`).
fn snapshot_verifier() -> anyhow::Result<Option<TempDir>> {
    if std::env::var_os(ENV_VEREX_MOVE_EXE).is_some_and(|value| !value.is_empty()) {
        return Ok(None);
    }
    let package = verex::package()?;
    let dir = tempfile::Builder::new()
        .prefix("verex-gate-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    // Return through the guard on every failure so partial snapshots are removed.
    let snapshot = verex::snapshot(&package, dir.path())?;
    // SAFETY: no other thread exists yet.
    unsafe {
        for (name, value) in &snapshot.env {
            std::env::set_var(name, value);
        }
        std::env::set_var(ENV_VEREX_MOVE_EXE, &snapshot.program);
    }
    Ok(Some(dir))
}

// Test entry point based on lbtest-mimic.
fn main() {
    // A panic in the Verex verifier reaches its messages with Lean's
    // backtrace, whose addresses differ between runs.
    // SAFETY: no other thread exists yet.
    unsafe { std::env::set_var("LEAN_BACKTRACE", "0") };
    let args = Arguments::from_args();
    let feature_narrow = read_env_var(ENV_TEST_FEATURE);
    let mut tests = vec![];
    for feature in get_features() {
        // Evaluate whether the user narrowed which feature to test.
        if !feature_narrow.is_empty() && feature.name != feature_narrow {
            continue;
        }
        if feature_narrow.is_empty() && feature.only_if_requested {
            continue;
        }
        // Check whether we are running extended tests
        if read_env_var(ENV_TEST_EXTENDED) == "1" {
            collect_enabled_tests(&mut tests, "extended", feature, "tests/xsources");
        } else {
            collect_enabled_tests(&mut tests, "unit", feature, "tests/sources");
        }
    }
    // Several focused fixtures can share one build and snapshot (the smoke
    // suite uses this), while libtest's ordinary filter and --skip still apply.
    let filters = read_env_var("MVP_TEST_FILTERS");
    if !filters.is_empty() {
        tests.retain(|test| {
            filters
                .split(',')
                .any(|filter| test.name().contains(filter))
        });
    }
    tests.sort_unstable_by(|a, b| a.name().cmp(b.name()));
    let selected = |name: &str, filter: &str| {
        if args.exact {
            name == filter
        } else {
            name.contains(filter)
        }
    };
    let lean_ignored = feature_narrow == "lean" && !verex::verifier_configured();
    let lean_selected_by_ignore = if args.ignored {
        lean_ignored
    } else if args.include_ignored {
        true
    } else {
        !lean_ignored
    };
    let will_run = !args.list
        && !args.bench
        && lean_selected_by_ignore
        && tests.iter().any(|test| {
            args.filter
                .as_ref()
                .is_none_or(|filter| selected(test.name(), filter))
                && !args.skip.iter().any(|filter| selected(test.name(), filter))
        });
    if lean_ignored && !args.list && !args.ignored && !args.include_ignored {
        eprintln!(
            "ignoring Verex lean tests: {}",
            move_model_exchange::roots::VEREX_ROOT_UNSET_MESSAGE
        );
    }
    let snapshot = if feature_narrow == "lean" && will_run {
        if let Err(err) = init_lean_roots() {
            eprintln!("cannot configure Verex roots: {:#}", err);
            std::process::exit(1);
        }
        match snapshot_verifier() {
            Ok(snapshot) => snapshot,
            Err(err) => {
                eprintln!("cannot snapshot the Verex Move verifier: {:#}", err);
                std::process::exit(1);
            },
        }
    } else {
        None
    };
    let conclusion = libtest_mimic::run(&args, tests);
    drop(snapshot);
    conclusion.exit()
}
