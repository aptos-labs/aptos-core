// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::tests::common;
use std::process::Command;

const CASE_ENV: &str = "APTOS_MOVE_CLI_LEAN_CERTIFIED_CASE";
const LOG_ENV: &str = "APTOS_MOVE_CLI_LEAN_CERTIFIED_LOG";

fn make_lean_pkg() -> tempfile::TempDir {
    common::make_package("lean_cert", &[(
        "lean_cert",
        "module 0xCAFE::lean_cert {
    fun add(a: u64, b: u64): u64 { a + b }
    spec add {
        aborts_if a + b > MAX_U64;
        ensures result == a + b;
    }
}",
    )])
}

#[test]
fn prove_help_lists_certified() {
    let output = common::run_cli(&["prove", "--help"]);
    let help = output
        .result
        .expect_err("`prove --help` exits via clap help display");
    assert!(
        help.contains("--certified"),
        "expected `--certified` in `move prove --help`:\n{help}"
    );
    assert!(
        help.contains("verex.certify=true"),
        "expected `verex.certify=true` in `--certified` help text:\n{help}"
    );
}

/// `--lean` defaults to development mode (`verified (not certified)`),
/// `--lean --certified` runs certified verification (`verified`), the CLI flag
/// overrides an inherited `VEREX_OPTIONS=verex.certify=false`, and an inherited
/// `VEREX_OPTIONS=verex.certify=true` continues to work when `--certified` is
/// omitted.
#[test]
#[ignore = "needs VEREX_ROOT (a verex checkout)"]
fn prove_lean_certified() {
    move_prover::verex::runner().unwrap_or_else(|err| panic!("{err:#}"));

    if let Ok(case) = std::env::var(CASE_ENV) {
        let log_path = std::env::var(LOG_ENV).expect("stage log path env");
        let pkg = make_lean_pkg();
        let dir = pkg.path().to_str().unwrap();
        let mut args = vec!["prove", "--lean"];
        if matches!(case.as_str(), "certified" | "flag_wins_over_env") {
            args.push("--certified");
        }
        args.extend(["--package-dir", dir, "--skip-fetch-latest-git-deps"]);
        let output = common::run_cli(&args);
        assert!(
            output.result.is_ok(),
            "case `{case}` failed: {:?}\n{}",
            output.result,
            output.stderr
        );
        let stage_log = std::fs::read_to_string(&log_path)
            .unwrap_or_else(|err| panic!("failed to read stage log `{log_path}`: {err}"));
        match case.as_str() {
            "development" => {
                assert!(
                    stage_log.contains(", verified (not certified), "),
                    "expected development verdict `verified (not certified)` in stage log:\n{stage_log}"
                );
            },
            "certified" | "flag_wins_over_env" | "inherited_env" => {
                assert!(
                    stage_log.contains(", verified, "),
                    "expected certified verdict `verified` in stage log for `{case}`:\n{stage_log}"
                );
                assert!(
                    !stage_log.contains("verified (not certified)"),
                    "unexpected development verdict in stage log for `{case}`:\n{stage_log}"
                );
            },
            other => panic!("unexpected case `{other}`"),
        }
        return;
    }

    let exe = std::env::current_exe().expect("test executable path");
    for (case, extra_verex_opt) in [
        ("development", None),
        ("certified", None),
        ("flag_wins_over_env", Some("verex.certify=false")),
        ("inherited_env", Some("verex.certify=true")),
    ] {
        let log_dir = tempfile::tempdir().expect("stage log tempdir");
        let log_path = log_dir.path().join(format!("{case}.log"));
        let verex_options = match extra_verex_opt {
            Some(extra) => format!("verex.stageLog={},{}", log_path.display(), extra),
            None => format!("verex.stageLog={}", log_path.display()),
        };
        let output = Command::new(&exe)
            .args([
                "--exact",
                "tests::prove::lean_certified::prove_lean_certified",
                "--ignored",
                "--nocapture",
            ])
            .env(CASE_ENV, case)
            .env(LOG_ENV, &log_path)
            .env("VEREX_OPTIONS", verex_options)
            .output()
            .expect("spawn child test");
        assert!(
            output.status.success(),
            "case `{case}` failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
