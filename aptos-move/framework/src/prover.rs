// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::build_model;
use codespan_reporting::diagnostic::Severity;
use log::{info, LevelFilter};
use move_compiler_v2::Experiment;
use move_core_types::{account_address::AccountAddress, diag_writer::DiagWriter};
use move_model::{
    metadata::{CompilerVersion, LanguageVersion},
    model::{GlobalEnv, VerificationScope},
};
use move_prover::cli::Options;
use move_prover_boogie_backend::boogie_wrapper::BoogieRunStatus;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{LineWriter, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
use tempfile::TempDir;

#[derive(Debug, Clone, Default, clap::Parser, serde::Serialize, serde::Deserialize)]
pub struct ProverOptions {
    /// Verbosity level
    #[clap(long, short)]
    pub verbosity: Option<LevelFilter>,

    /// Filters targets out from the package. Any module with a matching file name will
    /// be a target, similar as with `cargo test`.
    #[clap(long, short)]
    pub filter: Option<String>,

    /// Scopes verification to the specified function. This can either be a name of the
    /// form "mod::func" or simply "func", in the later case every matching function is
    /// taken.
    #[clap(long, short)]
    pub only: Option<String>,

    /// Whether to display additional information in error reports. This may help
    /// debugging but also can make verification slower.
    #[clap(long, short)]
    pub trace: bool,

    /// Whether to use cvc5 as the smt solver backend. The environment variable
    /// `CVC5_EXE` should point to the binary.
    #[clap(long)]
    pub cvc5: bool,

    /// A seed for the prover.
    #[clap(long)]
    pub random_seed: Option<usize>,

    /// The maximum number of Boogie processes to run concurrently. Can also be set with
    /// `MVP_PROC_CORES`.
    #[clap(long, env = "MVP_PROC_CORES")]
    pub proc_cores: Option<usize>,

    /// A (soft) timeout for the solver, per verification condition, in seconds.
    #[clap(long)]
    pub vc_timeout: Option<usize>,

    /// Whether to disable global timeout overwrite.
    /// With this flag set to true, the value set by "--vc-timeout" will be used globally
    #[clap(long, default_value_t = false)]
    pub disallow_global_timeout_to_be_overwritten: bool,

    /// Whether to check consistency of specs by injecting impossible assertions.
    #[clap(long)]
    pub check_inconsistency: bool,

    /// Whether to treat abort as inconsistency when checking consistency.
    /// Need to work together with check-inconsistency
    #[clap(long)]
    pub unconditional_abort_as_inconsistency: bool,

    /// Whether to keep loops as they are and pass them on to the underlying solver.
    #[clap(long)]
    pub keep_loops: bool,

    /// Number of iterations to unroll loops.
    #[clap(long)]
    pub loop_unroll: Option<u64>,

    /// Whether output for e.g. diagnosis shall be stable/redacted so it can be used in test
    /// output.
    #[clap(long)]
    pub stable_test_output: bool,

    /// Whether to dump intermediate step results to files.
    #[clap(long)]
    pub dump: bool,

    /// Whether to benchmark verification. If selected, each verification target in the
    /// current package will be verified independently with timing recorded. This attempts
    /// to detect timeouts. A benchmark report will be written to `prover_benchmark.fun_data` in the
    /// package directory. The command also writes a `prover_benchmark.svg` graphic, which
    /// is build from the data in the file above, comparing with any other `*.fun_data` files
    /// in the package directory. Thus, you can rename the data file to something like
    /// `prover_benchmark_v1.fun_data` and in the next run, compare benchmarks in the `.svg`
    /// file from multiple runs.
    #[clap(long = "benchmark")]
    pub benchmark: bool,

    /// Whether to skip verification of type instantiations of functions. This may miss
    /// some verification conditions if different type instantiations can create
    /// different behavior via type reflection or storage access, but can speed up
    /// verification.
    #[clap(long = "skip-instance-check")]
    pub skip_instance_check: bool,

    /// Generate an independent verification condition for each assertion in a
    /// function instead of a single combined condition. Can help when a
    /// function contains both provable-but-hard asserts and asserts that
    /// produce counterexamples; useful for diagnosing per-function timeouts.
    #[clap(long)]
    pub split_vcs_by_assert: bool,

    /// Maximum number of counterexamples reported per verification
    /// condition.
    #[clap(long)]
    pub error_limit: Option<usize>,

    /// Disable auto-inference of specs for lambda-lifted functions with empty user
    /// specs in verify mode. Inference is on by default; without it, behavioral
    /// predicates over such lambdas degrade to trivial values at call sites.
    #[clap(long)]
    pub no_infer_lambda_specs: bool,

    /// Internal flag: use a temp dir for boogie output so parallel invocations
    /// don't interfere. Set automatically by test harnesses.
    #[clap(long, hide = true)]
    pub for_test: bool,

    /// Verify with the Lean-based Verex verifier instead of the Boogie
    /// backend: the package is exported in the typed-AST exchange format and
    /// every specified function is verified against its `spec` blocks in
    /// Lean, with each message reported at its Move source position. A
    /// function or module raises its heartbeat budget with `pragma heartbeats`.
    /// The verifier is `$VEREX_ROOT/verex-move`, located through
    /// `VEREX_MOVE_EXE` (with caller-supplied `LEAN_PATH`) or `VEREX_ROOT`.
    #[clap(long)]
    pub lean: bool,

    /// The default heartbeat budget of a function's verification with `--lean`,
    /// in thousands of Lean `maxHeartbeats` units; `pragma heartbeats`
    /// overrides it. Ignored by the Boogie backend.
    #[clap(long)]
    pub heartbeats: Option<u64>,

    /// With `--lean`, verify every function automatically, ignoring its
    /// authored proof (`foo.proof.lean`, resolved from `$VEREX_ROOT/overlay/aptos-core/`
    /// for overlayed `aptos-core` directories or beside the source otherwise)
    /// and `pragma verify = manual`: whether a proof is still needed.
    /// Ignored by the Boogie backend.
    #[clap(long)]
    pub ignore_proofs: bool,

    /// With `--lean`, run certified verification (`verex.certify=true`),
    /// kernel-checking every proof and auditing its artifacts. Without this
    /// flag, `--lean` runs in development mode unless `VEREX_OPTIONS` sets
    /// `verex.certify=true`. Ignored by the Boogie backend.
    #[clap(long)]
    pub certified: bool,

    /// Internal: `APTOS_CORE_ROOT` passed to the child `verex-move` process by
    /// workspace tests so overlay proofs resolve against this checkout.
    #[clap(skip)]
    #[serde(skip)]
    pub aptos_core_root: Option<PathBuf>,
}

impl ProverOptions {
    /// Runs the move prover on the package, writing diagnostics to stderr.
    pub fn prove(
        self,
        dev_mode: bool,
        package_path: &Path,
        named_addresses: BTreeMap<String, AccountAddress>,
        bytecode_version: Option<u32>,
        compiler_version: Option<CompilerVersion>,
        language_version: Option<LanguageVersion>,
        skip_attribute_checks: bool,
        known_attributes: &BTreeSet<String>,
        experiments: &[String],
    ) -> anyhow::Result<()> {
        let mut writer = DiagWriter::stderr();
        self.prove_to(
            &mut writer,
            dev_mode,
            package_path,
            named_addresses,
            bytecode_version,
            compiler_version,
            language_version,
            skip_attribute_checks,
            known_attributes,
            experiments,
        )
    }

    /// Runs the move prover on the package, writing diagnostics to the given writer.
    pub fn prove_to(
        self,
        writer: &mut DiagWriter,
        dev_mode: bool,
        package_path: &Path,
        named_addresses: BTreeMap<String, AccountAddress>,
        bytecode_version: Option<u32>,
        compiler_version: Option<CompilerVersion>,
        language_version: Option<LanguageVersion>,
        skip_attribute_checks: bool,
        known_attributes: &BTreeSet<String>,
        experiments: &[String],
    ) -> anyhow::Result<()> {
        let now = Instant::now();
        let for_test = self.for_test;
        let benchmark = self.benchmark;
        let lean = self.lean;
        let mut experiments_vec = experiments.to_vec();
        // If `filter` is `some` then only the files filtered for are primary targets.
        // This interferes with the package visibility check in the function checker.
        if self.filter.is_some() {
            experiments_vec.push(Experiment::UNSAFE_PACKAGE_VISIBILITY.to_string());
        };
        if lean {
            // The Verex verifier reads the typed AST, which stops after the
            // checker and rewriters so that it keeps its source shape; the
            // specification rewriter resolves Move functions called in
            // specifications and is asked for explicitly. The Boogie
            // backend's options have no effect on it.
            experiments_vec.push(format!("{}=on", Experiment::SPEC_REWRITE));
        } else {
            // The Boogie pipeline carries a deferred closure's effects into usage summaries
            // and loop havoc; the Verex verifier does not, so it keeps every undeclared
            // closure frame empty.
            experiments_vec.push(format!("{}=on", Experiment::DEFERRED_CLOSURE_FRAMES));
        }
        // The Verex verifier inlines dependency code, which only the full
        // pipeline of a compilation target provides: every module is a
        // target of the compilation, and the verifier itself narrows the
        // verification targets to the package and the filter.
        let mut model = build_model(
            dev_mode,
            false, // test_mode
            true,  // verify_mode: prover needs #[verify_only] code
            package_path,
            named_addresses,
            if lean { None } else { self.filter.clone() },
            bytecode_version,
            compiler_version,
            language_version,
            skip_attribute_checks,
            known_attributes.clone(),
            experiments_vec,
            !lean, // with_bytecode: the Boogie prover needs FileFormat bytecode
            lean,  // all_files_as_targets
        )?;
        // Render stored diagnostics before bailing, otherwise model-building errors
        // are counted but never shown to the user.
        if model.has_errors() {
            model.report_diag(writer, Severity::Error);
        }
        model.check_errors("in compilation")?;
        let filter = self.filter.clone();
        let settings = move_prover::verex::Settings {
            heartbeats: self.heartbeats,
            ignore_proofs: self.ignore_proofs,
            certified: self.certified,
            aptos_core_root: self.aptos_core_root.clone(),
        };
        let mut options = self.convert_options(package_path)?;
        if for_test {
            options.setup_logging_for_test();
        } else {
            options.setup_logging()
        }
        if lean {
            return move_prover::verex::verify(
                &model,
                package_path,
                filter.as_deref(),
                &options.prover.verify_scope,
                &settings,
                writer,
                now,
            );
        }
        options.language_version = language_version;
        // Need to ensure a distinct output.bpl file for concurrent execution. In non-test
        // mode, we actually want to use the static output.bpl for debugging purposes
        let _temp_holder = if for_test {
            let temp_dir = TempDir::new()?;
            std::fs::create_dir_all(temp_dir.path())?;
            options.output_path = temp_dir
                .path()
                .join("boogie.bpl")
                .to_string_lossy()
                .to_string();
            Some(temp_dir)
        } else {
            options.output_path = std::env::current_dir()?
                .join("boogie.bpl")
                .display()
                .to_string();
            None
        };
        configure_aptos_custom_natives(&mut options);
        if benchmark {
            // Special mode of benchmarking
            run_prover_benchmark(package_path, &mut model, writer, options)?;
        } else {
            move_prover::run_move_prover_with_model_v2(&mut model, writer, options, now)?;
        }
        Ok(())
    }

    fn convert_options(self, package_path: &Path) -> anyhow::Result<Options> {
        let prover_toml = package_path.join("Prover.toml");
        let base_opts = if prover_toml.exists() {
            Options::create_from_toml_file(prover_toml.to_string_lossy().as_ref())?
        } else {
            Options::default()
        };
        let verbosity_level = if let Some(level) = self.verbosity {
            level
        } else if self.for_test {
            LevelFilter::Warn
        } else {
            base_opts.verbosity_level
        };
        let opts = Options {
            output_path: "".to_string(),
            verbosity_level,
            prover: move_prover_bytecode_pipeline::options::ProverOptions {
                verify_scope: if let Some(name) = self.only {
                    VerificationScope::Only(vec![name])
                } else {
                    base_opts.prover.verify_scope.clone()
                },
                stable_test_output: self.stable_test_output || base_opts.prover.stable_test_output,
                auto_trace_level: if self.trace {
                    move_prover_bytecode_pipeline::options::AutoTraceLevel::VerifiedFunction
                } else {
                    base_opts.prover.auto_trace_level
                },
                report_severity: Severity::Warning,
                dump_bytecode: self.dump || base_opts.prover.dump_bytecode,
                dump_cfg: false,
                check_inconsistency: self.check_inconsistency
                    || base_opts.prover.check_inconsistency,
                unconditional_abort_as_inconsistency: self.unconditional_abort_as_inconsistency
                    || base_opts.prover.unconditional_abort_as_inconsistency,
                skip_loop_analysis: self.keep_loops || base_opts.prover.skip_loop_analysis,
                no_infer_lambda_specs: self.no_infer_lambda_specs
                    || base_opts.prover.no_infer_lambda_specs,
                ..base_opts.prover.clone()
            },
            backend: move_prover_boogie_backend::options::BoogieOptions {
                use_cvc5: self.cvc5 || base_opts.backend.use_cvc5,
                boogie_flags: vec![],
                generate_smt: self.dump || base_opts.backend.generate_smt,
                random_seed: self.random_seed.unwrap_or(base_opts.backend.random_seed),
                proc_cores: self.proc_cores.unwrap_or(base_opts.backend.proc_cores),
                vc_timeout: self.vc_timeout.unwrap_or(base_opts.backend.vc_timeout),
                global_timeout_overwrite: !self.disallow_global_timeout_to_be_overwritten,
                keep_artifacts: self.dump || base_opts.backend.keep_artifacts,
                stable_test_output: self.stable_test_output || base_opts.backend.stable_test_output,
                z3_trace_file: if self.dump {
                    Some("z3.trace".to_string())
                } else {
                    None
                },
                custom_natives: None,
                loop_unroll: self.loop_unroll.or(base_opts.backend.loop_unroll),
                skip_instance_check: self.skip_instance_check
                    || base_opts.backend.skip_instance_check,
                split_vcs_by_assert: self.split_vcs_by_assert
                    || base_opts.backend.split_vcs_by_assert,
                error_limit: self.error_limit.unwrap_or(base_opts.backend.error_limit),
                ..base_opts.backend
            },
            ..base_opts
        };
        Ok(opts)
    }

    pub fn default_for_test() -> Self {
        Self {
            for_test: true,
            ..Self::default()
        }
    }
}

fn run_prover_benchmark(
    package_path: &Path,
    env: &mut GlobalEnv,
    writer: &mut DiagWriter,
    mut options: Options,
) -> anyhow::Result<()> {
    info!("starting prover benchmark");
    options.backend.proc_cores = 1;
    // Keep the effective options next to the data so benchmark runs are reproducible.
    let config_file = package_path.join("prover_benchmark.toml");
    let toml = toml::to_string(&options)?;
    fs::write(&config_file, toml)?;

    let timings = move_prover::benchmark_move_prover_with_model_v2(env, writer, options)?;
    let mut functions = BTreeMap::<String, (Duration, BoogieRunStatus)>::new();
    for timing in timings {
        let entry = functions
            .entry(timing.function)
            .or_insert((Duration::ZERO, BoogieRunStatus::Ok));
        entry.0 += timing.duration;
        if benchmark_status_rank(&timing.status) > benchmark_status_rank(&entry.1) {
            entry.1 = timing.status;
        }
    }
    env.clear_diag();

    let main_data_file = config_file.with_extension("fun_data");
    let mut out = LineWriter::new(File::create(&main_data_file)?);
    writeln!(out, "# config: {}", config_file.display())?;
    writeln!(
        out,
        "# time (unix s): {:.3}",
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_secs_f64()
    )?;
    for (function, (duration, status)) in functions {
        writeln!(
            out,
            "{:<50} {:>15} {:>15}",
            function,
            duration.as_millis(),
            status.as_str()
        )?;
    }
    out.flush()?;

    // If there are any other `*.fun_data` files, add them to the plot.
    let mut args = vec![
        "plot".to_string(),
        format!(
            "--out={}",
            config_file
                .as_path()
                .with_extension("svg")
                .to_string_lossy()
        ),
        "--sort".to_string(),
    ];
    let main_data_file = main_data_file.to_string_lossy().to_string();
    args.push(main_data_file.clone());
    let paths = fs::read_dir(package_path)?;
    for p in paths.flatten() {
        let p = p.path().as_path().to_string_lossy().to_string();
        // Only use this if its is not the main data file we already added
        if p.ends_with(".fun_data") && !p.ends_with("/prover_benchmark.fun_data") {
            args.push(p)
        }
    }
    move_prover_lab::plot::plot_svg(&args)
}

fn benchmark_status_rank(status: &BoogieRunStatus) -> u8 {
    match status {
        BoogieRunStatus::Errors => 2,
        BoogieRunStatus::Timeout => 1,
        BoogieRunStatus::Ok => 0,
    }
}

/// Sets `options.backend.custom_natives` to the Aptos-specific native Boogie implementations
/// from `aptos-natives.bpl`.
///
/// This must be called before running the Move Prover on any Aptos package (or package that
/// transitively depends on `move-stdlib`, which includes the `cmp` module with `pragma intrinsic`
/// types). Without it, the Boogie backend lacks the `$1.cmp.Ordering` type declaration and the
/// `cmp_vector_instances` axioms, causing Boogie compilation errors.
pub fn configure_aptos_custom_natives(options: &mut Options) {
    options.backend.custom_natives =
        Some(move_prover_boogie_backend::options::CustomNativeOptions {
            template_bytes: include_bytes!("aptos-natives.bpl").to_vec(),
            module_instance_names: move_prover_boogie_backend::options::custom_native_options(),
            provides_cmp_model: true,
        });
}

#[cfg(test)]
mod tests {
    use super::ProverOptions;
    use tempfile::TempDir;

    #[test]
    fn random_seed_overrides_boogie_backend_default() {
        let package_path = TempDir::new().unwrap();
        let options = ProverOptions {
            random_seed: Some(42),
            ..ProverOptions::default()
        };

        let converted = options.convert_options(package_path.path()).unwrap();

        assert_eq!(converted.backend.random_seed, 42);
    }
}
