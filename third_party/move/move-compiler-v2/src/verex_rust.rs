// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Rust source adapter for compiler-v2's generic XIR reader.
//!
//! A `.rs` source is one Rust crate, which `verex-rust-move` compiles to one
//! versioned deployable XIR module per top-level module of the crate. This
//! module owns source discovery, the crate's address, and the child process;
//! schema validation, model loading, and stackless translation live in
//! [`crate::xir`], and the collected modules, their diagnostics and the
//! process cap in [`crate::verex`].
//!
//! The driver's command line is
//! `verex-rust-move compile <source.rs> --address <hex> --output-dir <dir>
//! [--named-address <name>=<hex>]...`, which exits 0 having written one
//! `<module>.xir.json` per module of the crate into the empty directory,
//! beside a `manifest.json` listing them in the crate's dependency order, 1
//! with error diagnostics on stdout, and 2 with a failure on stderr. Every
//! named address of the build is passed, since a module the crate declares
//! `#[mv::external(<name>)]` is an already published Move module at the
//! address that name stands for.

use crate::{
    verex::{
        add_source, ElaborationPermit, SourceDiagnostic, SourceDiagnostics, SourceElaboration,
    },
    xir::XirSource,
    Options,
};
use anyhow::{bail, Context, Result};
use codespan_reporting::diagnostic::Severity;
use move_command_line_common::files::{extension_equals, RUST_EXTENSION};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Environment variable naming the `verex-rust-move` executable.
const EXECUTABLE_VARIABLE: &str = "VEREX_RUST_MOVE";

/// The file the driver lists the crate's modules in, in dependency order.
const MANIFEST: &str = "manifest.json";

/// One Rust contract source taken out of the Move inputs.
pub(crate) struct RustSource {
    path: String,
    is_target: bool,
}

/// Takes the Rust contract sources out of the compiler's Move inputs.
///
/// Only an explicitly named `.rs` file is a Rust contract source. A directory
/// is not scanned for them: a directory of Rust sources is one crate with
/// several modules, which needs the package integration of
/// `doc/plan/rust-on-move.md`, step 5, not a module per file.
pub(crate) fn extract_sources(options: &mut Options) -> Result<Vec<RustSource>> {
    let mut rust_sources = BTreeMap::new();
    extract_from(&mut options.sources, &mut rust_sources, true)?;
    extract_from(&mut options.sources_deps, &mut rust_sources, false)?;
    Ok(rust_sources
        .into_iter()
        .map(|(path, is_target)| RustSource { path, is_target })
        .collect())
}

fn extract_from(
    inputs: &mut Vec<String>,
    rust_sources: &mut BTreeMap<String, bool>,
    is_target: bool,
) -> Result<()> {
    let mut move_inputs = vec![];
    for source in inputs.iter() {
        let path = Path::new(source);
        if path.is_file() && extension_equals(path, RUST_EXTENSION) {
            add_source(rust_sources, source.clone(), is_target)?;
        } else {
            move_inputs.push(source.clone());
        }
    }
    *inputs = move_inputs;
    Ok(())
}

/// The Move named address a crate's name denotes, as rustc derives that name
/// from a single source file: the file stem with `-` replaced by `_`.
pub(crate) fn crate_name(source: &Path) -> Result<String> {
    let stem = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .with_context(|| format!("`{}` has no crate name", source.display()))?;
    Ok(stem.replace('-', "_"))
}

/// The executable compiling a Rust crate to XIR, where the caller does not
/// name one: the environment's, else the one `VEREX_ROOT` builds.
fn default_executable() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(EXECUTABLE_VARIABLE).filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    Ok(move_model_exchange::roots::verex_root()?
        .join("verex-rust-move/.lake/build/bin/verex-rust-move"))
}

/// The Lake package the driver belongs to, recognized by the intrinsic crate
/// `mv` it builds a contract against.
///
/// The driver's own inputs — the Rust exporter and that crate — are found by
/// searching upward from the current directory, so the child runs in its
/// package rather than wherever the compiler was started. The search starts
/// at the executable, which an overriding one answers for; it falls back to
/// the package under `VEREX_ROOT`, because a Lake build directory is a
/// symbolic link in a Git worktree and the executable's real path is then
/// outside its package.
fn package_root(executable: &Path) -> Option<PathBuf> {
    let mut candidate = executable.parent();
    while let Some(directory) = candidate {
        if directory.join("mv").join("Cargo.toml").is_file() {
            return Some(directory.to_path_buf());
        }
        candidate = directory.parent();
    }
    let package = move_model_exchange::roots::verex_root()
        .ok()?
        .join("verex-rust-move");
    package
        .join("mv")
        .join("Cargo.toml")
        .is_file()
        .then_some(package)
}

/// Compiles the Rust contract sources, each to the XIR modules of its crate.
///
/// `executable` names the driver, which is how a test drives a known one;
/// [`None`] is the ordinary path, through [`default_executable`].
pub(crate) fn compile_sources(
    options: &Options,
    sources: &[RustSource],
    executable: Option<&Path>,
) -> Result<SourceElaboration> {
    if sources.is_empty() {
        return Ok(SourceElaboration::default());
    }
    let addresses =
        move_model::parse_addresses_from_options(options.named_address_mapping.clone())?
            .into_iter()
            .map(|(name, address)| (name, address.into_inner().to_hex_literal()))
            .collect::<BTreeMap<_, _>>();
    let executable = match executable {
        Some(path) => path.to_path_buf(),
        None => default_executable()?,
    };
    if !executable.exists() {
        bail!(
            "`{}` does not exist; build it with `lake build verex-rust-move` in \
             `$VEREX_ROOT/verex-rust-move`, or set {EXECUTABLE_VARIABLE} to it",
            executable.display()
        );
    }
    let mut elaboration = SourceElaboration::default();
    for source in sources {
        let (modules, diagnostics) =
            compile_source(&executable, &source.path, source.is_target, &addresses)?;
        elaboration.modules.extend(modules);
        if !diagnostics.diagnostics.is_empty() {
            elaboration.source_diagnostics.push(diagnostics);
        }
    }
    Ok(elaboration)
}

/// Launch the driver in its Lake package environment. The native executable
/// dynamically imports Lean modules, whose package roots Lake supplies through
/// `LEAN_PATH`; launching it directly leaves only the Lean toolchain sysroot.
fn rust_driver_command(executable: &Path) -> Command {
    let Some(package) = package_root(executable) else {
        return Command::new(executable);
    };
    let mut command = Command::new("lake");
    command.arg("env").arg(executable).current_dir(package);
    command
}

fn compile_source(
    executable: &Path,
    source: &str,
    is_target: bool,
    addresses: &BTreeMap<String, String>,
) -> Result<(Vec<XirSource>, SourceDiagnostics)> {
    let source_path = fs::canonicalize(source)
        .with_context(|| format!("unable to resolve Rust source `{source}`"))?;
    let source_text = fs::read_to_string(&source_path)?;
    let name = crate_name(&source_path)?;
    let Some(address) = addresses.get(&name) else {
        return Ok((vec![], SourceDiagnostics {
            path: source_path,
            text: source_text,
            is_target,
            diagnostics: vec![SourceDiagnostic {
                message: format!(
                    "the Rust crate `{name}` has no named address; \
                     declare it as `{name}=0x<hex>`"
                ),
                severity: Severity::Error,
                start: 0,
                end: 0,
            }],
        }));
    };
    // Keep the output in a private, randomly named directory. The driver
    // requires an empty output directory, and a unique one prevents another
    // local user from replacing the emitted XIR between compilation and
    // reading it here.
    let xir_dir = tempfile::Builder::new()
        .prefix("verex-rust-")
        .tempdir()
        .context("unable to create private XIR output directory")?;
    let _elaboration_permit = ElaborationPermit::acquire();
    let mut command = rust_driver_command(executable);
    // The driver builds the intrinsic crate with the Rust exporter's pinned
    // toolchain, which rustup reads from that crate's directory. This
    // compiler runs under a Cargo invocation of its own toolchain when it is
    // tested, and the selection that invocation exports would override it.
    command.env_remove("RUSTUP_TOOLCHAIN");
    command
        .arg("compile")
        .arg(&source_path)
        .arg("--address")
        .arg(address)
        .arg("--output-dir")
        .arg(xir_dir.path());
    // Every named address of the build. The driver resolves a module the
    // crate declares `#[mv::external(<name>)]` against them, to the address
    // its already published Move module lives at.
    for (name, value) in addresses {
        command
            .arg("--named-address")
            .arg(format!("{name}={value}"));
    }
    let output = command.output().with_context(|| {
        format!(
            "failed to launch `{}` for `{}` (set {EXECUTABLE_VARIABLE} if the driver is \
                 elsewhere)",
            executable.display(),
            source_path.display()
        )
    })?;
    let diagnostics = SourceDiagnostics {
        path: source_path.clone(),
        text: source_text.clone(),
        is_target,
        diagnostics: parse_diagnostics(&source_path, &output.stdout),
    };
    match output.status.code() {
        Some(0) => {
            let modules = read_modules(
                executable,
                &source_path,
                &source_text,
                xir_dir.path(),
                is_target,
            )?;
            Ok((modules, diagnostics))
        },
        Some(1) => {
            if diagnostics
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == Severity::Error)
            {
                Ok((vec![], diagnostics))
            } else {
                bail!(
                    "Rust compilation failed for `{}` without a structured error diagnostic:\n{}{}",
                    source_path.display(),
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )
            }
        },
        Some(2) => bail!(
            "`{}` failed on `{}`:\n{}",
            executable.display(),
            source_path.display(),
            String::from_utf8_lossy(&output.stderr)
        ),
        Some(status) => bail!(
            "`{}` exited with unexpected status {status} on `{}`:\n{}{}",
            executable.display(),
            source_path.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        None => bail!(
            "`{}` was terminated by a signal on `{}`:\n{}",
            executable.display(),
            source_path.display(),
            String::from_utf8_lossy(&output.stderr)
        ),
    }
}

/// The crate's XIR modules, in the dependency order the driver's manifest
/// records: a module after the modules it refers to. The XIR reader orders
/// the modules it loads by itself, so this is the producer's order kept
/// rather than one derived again here.
///
/// A manifest entry names a file of the driver's own output directory, so an
/// entry that is a path rather than a file name is refused instead of read.
fn read_modules(
    executable: &Path,
    source_path: &Path,
    source_text: &str,
    directory: &Path,
    is_target: bool,
) -> Result<Vec<XirSource>> {
    let manifest_path = directory.join(MANIFEST);
    let manifest = fs::read_to_string(&manifest_path).with_context(|| {
        format!(
            "`{}` reported success for `{}` without writing `{MANIFEST}`",
            executable.display(),
            source_path.display()
        )
    })?;
    let value: Value = serde_json::from_str(&manifest)
        .with_context(|| format!("`{}` is not JSON", manifest_path.display()))?;
    let listed = value
        .get("modules")
        .and_then(Value::as_array)
        .with_context(|| format!("`{}` lists no modules", manifest_path.display()))?;
    let mut modules = vec![];
    for entry in listed {
        let name = entry.as_str().with_context(|| {
            format!(
                "`{}` lists a module that is not a name",
                manifest_path.display()
            )
        })?;
        if Path::new(name).file_name() != Some(name.as_ref()) {
            bail!(
                "`{}` lists `{name}`, which is not a file of the output directory",
                manifest_path.display()
            )
        }
        let json = fs::read_to_string(directory.join(name)).with_context(|| {
            format!(
                "`{}` lists `{name}`, which `{}` did not write",
                manifest_path.display(),
                executable.display()
            )
        })?;
        modules.push(crate::xir::parse_source_with_target(
            source_path.to_path_buf(),
            source_text.to_owned(),
            &json,
            is_target,
        )?);
    }
    if modules.is_empty() {
        bail!(
            "`{}` reported success for `{}` without writing a module",
            executable.display(),
            source_path.display()
        )
    }
    Ok(modules)
}

/// Reads the driver's diagnostic lines, one JSON object each. Its byte offsets
/// are the offsets Move diagnostics use, so a located diagnostic needs no
/// translation. An unlocated one, and one naming a file other than the
/// compiled source, locate at the start of the source; the latter keeps its
/// own position in its message, since this phase compiles one file per crate
/// and has no text to locate against.
fn parse_diagnostics(source: &Path, output: &[u8]) -> Vec<SourceDiagnostic> {
    String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| {
            let value: Value = serde_json::from_str(line).ok()?;
            let severity = match value.get("severity")?.as_str()? {
                "error" => Severity::Error,
                "warning" => Severity::Warning,
                _ => return None,
            };
            let message = value.get("message")?.as_str()?;
            let message = match value.get("code").and_then(Value::as_str) {
                Some(code) if !code.is_empty() => format!("{message} ({code})"),
                Some(_) | None => message.to_owned(),
            };
            let file = value.get("file").and_then(Value::as_str);
            let start = value.get("start").and_then(Value::as_u64);
            let end = value.get("end").and_then(Value::as_u64);
            let in_source = file.is_none_or(|file| Path::new(file) == source);
            let (message, start, end) = match (in_source, start, end) {
                (true, Some(start), Some(end)) => (
                    message,
                    usize::try_from(start).ok()?,
                    usize::try_from(end).ok()?,
                ),
                (true, Some(_), None) | (true, None, _) => (message, 0, 0),
                (false, start, end) => (
                    format!(
                        "{}: {message}",
                        located_elsewhere(file.unwrap_or_default(), start, end)
                    ),
                    0,
                    0,
                ),
            };
            Some(SourceDiagnostic {
                message,
                severity,
                start,
                end: end.max(start),
            })
        })
        .collect()
}

fn located_elsewhere(file: &str, start: Option<u64>, end: Option<u64>) -> String {
    match (start, end) {
        (Some(start), Some(end)) => format!("{file}:{start}..{end}"),
        (Some(start), None) => format!("{file}:{start}"),
        (None, _) => file.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The XIR and Rust fixtures this adapter's tests compile.
    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/verex-rust")
    }

    /// A fake driver, in a private directory, with the shell body given.
    /// Tests pass its path to the adapter, so none of them touches the
    /// process environment.
    struct FakeDriver {
        directory: tempfile::TempDir,
    }

    impl FakeDriver {
        /// Writes the driver. The body receives the driver's own arguments,
        /// with `$outdir` bound to the value of `--output-dir`.
        fn new(body: &str) -> Self {
            let directory = tempfile::Builder::new()
                .prefix("verex-rust-driver-")
                .tempdir()
                .expect("a private directory for the fake driver");
            let path = directory.path().join("verex-rust-move");
            let script = format!(
                "#!/bin/sh\nargs=\"$*\"\noutdir=\"\"\nwhile [ $# -gt 0 ]; do\n  case \
                 \"$1\" in\n    --output-dir) outdir=\"$2\"; shift 2;;\n    *) shift;;\n  \
                 esac\ndone\n{body}\n"
            );
            fs::write(&path, script).expect("the fake driver is written");
            let mut permissions = fs::metadata(&path)
                .expect("the fake driver exists")
                .permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
            fs::set_permissions(&path, permissions).expect("the fake driver is executable");
            Self { directory }
        }

        fn path(&self) -> PathBuf {
            self.directory.path().join("verex-rust-move")
        }
    }

    /// A copy of a fixture source in a private directory, so that a test can
    /// name the crate through the file stem.
    fn source_named(stem: &str, text: &str) -> (tempfile::TempDir, String) {
        let directory = tempfile::Builder::new()
            .prefix("verex-rust-source-")
            .tempdir()
            .expect("a private directory for the source");
        let path = directory.path().join(format!("{stem}.{RUST_EXTENSION}"));
        fs::write(&path, text).expect("the source is written");
        (directory, path.to_string_lossy().into_owned())
    }

    fn addresses(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(name, address)| ((*name).to_owned(), (*address).to_owned()))
            .collect()
    }

    #[test]
    fn extracts_rust_file_and_leaves_directories_to_move() {
        let (_directory, source) = source_named("scalars", "pub mod scalars {}\n");
        let fixtures = fixtures().to_string_lossy().into_owned();
        let mut options = Options {
            sources: vec![source, fixtures.clone()],
            ..Default::default()
        };
        let sources = extract_sources(&mut options).unwrap();
        assert_eq!(sources.len(), 1);
        assert!(sources[0].is_target);
        // The directory holds `.rs` files, which are not scanned for.
        assert_eq!(options.sources, vec![fixtures]);
    }

    #[test]
    fn deduplicates_equivalent_rust_paths() {
        let (directory, source) = source_named("scalars", "pub mod scalars {}\n");
        let indirect = directory
            .path()
            .join(format!("./scalars.{RUST_EXTENSION}"))
            .to_string_lossy()
            .into_owned();
        let mut options = Options {
            sources: vec![source],
            sources_deps: vec![indirect],
            ..Default::default()
        };
        let sources = extract_sources(&mut options).unwrap();
        assert_eq!(sources.len(), 1);
        assert!(sources[0].is_target);
        assert!(options.sources.is_empty());
        assert!(options.sources_deps.is_empty());
    }

    #[test]
    fn rust_driver_uses_its_lake_package_environment() {
        let directory = tempfile::Builder::new()
            .prefix("verex-rust-package-")
            .tempdir()
            .expect("a private package directory");
        let package = directory.path().join("package");
        let executable = package.join(".lake/build/bin/verex-rust-move");
        fs::create_dir_all(package.join("mv")).expect("the intrinsic crate directory exists");
        fs::write(package.join("mv/Cargo.toml"), "[package]\n")
            .expect("the intrinsic crate manifest exists");
        let command = rust_driver_command(&executable);
        assert_eq!(command.get_program(), Path::new("lake"));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec![std::ffi::OsStr::new("env"), executable.as_os_str()]
        );
        assert_eq!(command.get_current_dir(), Some(package.as_path()));
    }

    #[test]
    fn derives_the_crate_name_as_rustc_does() {
        assert_eq!(
            crate_name(Path::new("/tmp/my-contract.rs")).unwrap(),
            "my_contract"
        );
        assert_eq!(crate_name(Path::new("scalars.rs")).unwrap(), "scalars");
    }

    #[test]
    fn missing_named_address_is_an_error_on_the_source() {
        let driver = FakeDriver::new("exit 2");
        let (_directory, source) = source_named("scalars", "pub mod scalars {}\n");
        let (modules, diagnostics) = compile_source(
            &driver.path(),
            &source,
            true,
            &addresses(&[("other", "0x1")]),
        )
        .unwrap();
        assert!(modules.is_empty());
        assert_eq!(diagnostics.diagnostics.len(), 1);
        assert_eq!(diagnostics.diagnostics[0].severity, Severity::Error);
        assert!(diagnostics.diagnostics[0]
            .message
            .contains("the Rust crate `scalars` has no named address"));
    }

    #[test]
    fn parses_driver_diagnostic_lines() {
        let source = Path::new("/tmp/scalars.rs");
        let output = br#"{"file": "/tmp/scalars.rs", "start": 7, "end": 13, "severity": "error", "code": "unsupported", "message": "slices are not supported"}
{"severity": "warning", "code": "", "message": "the crate has no module"}
{"severity": "information", "code": "", "message": "wrote XIR"}
"#;
        assert_eq!(parse_diagnostics(source, output), vec![
            SourceDiagnostic {
                message: "slices are not supported (unsupported)".to_owned(),
                severity: Severity::Error,
                start: 7,
                end: 13,
            },
            SourceDiagnostic {
                message: "the crate has no module".to_owned(),
                severity: Severity::Warning,
                start: 0,
                end: 0,
            }
        ]);
    }

    #[test]
    fn diagnostic_of_another_file_keeps_its_position_in_the_message() {
        let source = Path::new("/tmp/scalars.rs");
        let output = br#"{"file": "/tmp/other.rs", "start": 3, "end": 4, "severity": "error", "code": "", "message": "unsupported item"}"#;
        assert_eq!(parse_diagnostics(source, output), vec![SourceDiagnostic {
            message: "/tmp/other.rs:3..4: unsupported item".to_owned(),
            severity: Severity::Error,
            start: 0,
            end: 0,
        }]);
    }

    #[test]
    fn error_status_without_a_diagnostic_fails_the_compilation() {
        let driver = FakeDriver::new("exit 1");
        let (_directory, source) = source_named("scalars", "pub mod scalars {}\n");
        let Err(error) = compile_source(
            &driver.path(),
            &source,
            true,
            &addresses(&[("scalars", "0x42")]),
        ) else {
            panic!("an error status without a diagnostic is a failure")
        };
        assert!(
            error
                .to_string()
                .contains("without a structured error diagnostic"),
            "{error}"
        );
    }

    #[test]
    fn error_status_with_a_diagnostic_reports_it() {
        let driver = FakeDriver::new(
            r#"echo '{"file": "SOURCE", "start": 0, "end": 3, "severity": "error", "code": "unsupported", "message": "closures are not supported"}'
exit 1"#,
        );
        let (_directory, source) = source_named("scalars", "pub mod scalars {}\n");
        let canonical = fs::canonicalize(&source).unwrap();
        let script = fs::read_to_string(driver.path())
            .unwrap()
            .replace("SOURCE", &canonical.to_string_lossy());
        fs::write(driver.path(), script).unwrap();
        let (modules, diagnostics) = compile_source(
            &driver.path(),
            &source,
            true,
            &addresses(&[("scalars", "0x42")]),
        )
        .unwrap();
        assert!(modules.is_empty());
        assert_eq!(diagnostics.diagnostics, vec![SourceDiagnostic {
            message: "closures are not supported (unsupported)".to_owned(),
            severity: Severity::Error,
            start: 0,
            end: 3,
        }]);
    }

    #[test]
    fn driver_failure_is_reported_with_its_standard_error() {
        let driver = FakeDriver::new("echo 'the exporter crashed' >&2\nexit 2");
        let (_directory, source) = source_named("scalars", "pub mod scalars {}\n");
        let Err(error) = compile_source(
            &driver.path(),
            &source,
            true,
            &addresses(&[("scalars", "0x42")]),
        ) else {
            panic!("a driver failure fails the compilation")
        };
        assert!(
            error.to_string().contains("the exporter crashed"),
            "{error}"
        );
    }

    /// The driver receives every named address of the build, which is how it
    /// resolves a module the crate declares `#[mv::external(<name>)]`.
    #[test]
    fn named_addresses_reach_the_driver() {
        let driver = FakeDriver::new("echo \"$args\" >&2\nexit 2");
        let (_directory, source) = source_named("scalars", "pub mod scalars {}\n");
        let Err(error) = compile_source(
            &driver.path(),
            &source,
            true,
            &addresses(&[("scalars", "0x42"), ("std", "0x1")]),
        ) else {
            panic!("a driver failure fails the compilation")
        };
        let reported = error.to_string();
        assert!(
            reported.contains("--named-address scalars=0x42"),
            "{reported}"
        );
        assert!(reported.contains("--named-address std=0x1"), "{reported}");
    }

    #[test]
    fn missing_driver_is_reported_with_how_to_build_it() {
        let options = Options {
            named_address_mapping: vec!["scalars=0x42".to_owned()],
            ..Default::default()
        };
        let Err(error) = compile_sources(
            &options,
            &[RustSource {
                path: "unused.rs".to_owned(),
                is_target: true,
            }],
            Some(Path::new("/nonexistent/verex-rust-move")),
        ) else {
            panic!("a missing driver fails the compilation")
        };
        assert!(
            error.to_string().contains("lake build verex-rust-move"),
            "{error}"
        );
    }

    /// A fake driver body writing these XIR files into the output directory
    /// and the manifest that lists them, which is the driver's contract.
    fn copying(modules: &[&Path]) -> String {
        let mut body = String::new();
        let mut listed = vec![];
        for module in modules {
            let name = module
                .file_name()
                .expect("a module file name")
                .to_string_lossy()
                .into_owned();
            body.push_str(&format!("cp '{}' \"$outdir/{name}\"\n", module.display()));
            listed.push(format!("\"{name}\""));
        }
        body.push_str(&format!(
            "printf '{{\"modules\": [{}]}}' > \"$outdir/{MANIFEST}\"\n",
            listed.join(", ")
        ));
        body
    }

    /// A type of one module of the crate whose fields another module of it
    /// reaches into is Move's package visibility: the declaring module's
    /// compiled bytecode names the using module as its friend and carries the
    /// struct API the compiler generates for a non-private declaration, which
    /// is how the using module packs, unpacks and borrows a field of it. The
    /// XIR of both modules is beside this test.
    ///
    /// This is the evidence for the cross-module case: the transactional
    /// runner publishes one module per task, so a crate of two modules cannot
    /// be published on the VM yet (`doc/plan/rust-on-move.md`).
    #[test]
    fn a_package_struct_is_reached_through_its_struct_api() {
        let fixtures = fixtures();
        let driver = FakeDriver::new(&copying(&[
            &fixtures.join("package_struct_library.xir.json"),
            &fixtures.join("package_struct_user.xir.json"),
        ]));
        let text = fs::read_to_string(fixtures.join("package_struct_modules.rs")).unwrap();
        let (_directory, source) = source_named("package_struct_modules", &text);
        let options = Options {
            sources: vec![source],
            named_address_mapping: vec!["package_struct_modules=0x42".to_owned()],
            ..Default::default()
        };
        let mut buffer = codespan_reporting::term::termcolor::Buffer::no_color();
        let result = {
            let mut emitter = options.error_emitter(&mut buffer);
            crate::run_move_compiler_with_rust_driver(
                emitter.as_mut(),
                options.clone(),
                Some(&driver.path()),
            )
        };
        let (env, units) = result.unwrap_or_else(|error| {
            panic!(
                "{error:#}\n{}",
                String::from_utf8_lossy(&buffer.into_inner())
            )
        });
        // `run_move_compiler` runs the bytecode verifier over both modules, so
        // a verified compilation without errors is the verifier's verdict on
        // the generated struct API and on the calls into it.
        assert!(!env.has_errors());
        assert_eq!(units.len(), 2);
        let compiled = |name: &str| {
            units
                .iter()
                .find_map(|unit| match unit {
                    legacy_move_compiler::compiled_unit::AnnotatedCompiledUnit::Module(module)
                        if module.named_module.module.self_id().name().as_str() == name =>
                    {
                        Some(&module.named_module.module)
                    },
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no compiled module `{name}`"))
        };
        let library = compiled("struct_library");
        let friends = library
            .friend_decls
            .iter()
            .map(|handle| library.module_id_for_handle(handle).short_str_lossless())
            .collect::<Vec<_>>();
        assert_eq!(friends, vec!["0x42::struct_user".to_owned()], "{friends:?}");
        let names = library
            .function_defs
            .iter()
            .map(|definition| {
                let handle = &library.function_handles[definition.function.0 as usize];
                library.identifiers[handle.name.0 as usize]
                    .as_str()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        // The struct API of a non-private declaration: the field wrappers are
        // named by the field's offset, as the generator names a positional
        // field of a declaration the model holds without source names.
        for wrapper in [
            "pack$Item",
            "unpack$Item",
            "borrow$Item$0",
            "borrow_mut$Item$0",
        ] {
            assert!(names.contains(&wrapper.to_owned()), "{names:?}");
        }
        drop(driver);
    }

    #[test]
    fn rust_source_runs_complete_compiler_v2_pipeline() {
        let fixtures = fixtures();
        let xir = fixtures.join("scalars.xir.json");
        let driver = FakeDriver::new(&copying(&[&xir]));
        let text = fs::read_to_string(fixtures.join("scalars.rs")).unwrap();
        let (_directory, source) = source_named("scalars", &text);
        let options = Options {
            sources: vec![source],
            named_address_mapping: vec!["scalars=0x42".to_owned()],
            ..Default::default()
        };
        let mut buffer = codespan_reporting::term::termcolor::Buffer::no_color();
        let result = {
            let mut emitter = options.error_emitter(&mut buffer);
            crate::run_move_compiler_with_rust_driver(
                emitter.as_mut(),
                options.clone(),
                Some(&driver.path()),
            )
        };
        let (env, units) = result.unwrap_or_else(|error| {
            panic!(
                "{error:#}\n{}",
                String::from_utf8_lossy(&buffer.into_inner())
            )
        });
        assert!(!env.has_errors());
        assert_eq!(units.len(), 1);
        let legacy_move_compiler::compiled_unit::AnnotatedCompiledUnit::Module(module) = &units[0]
        else {
            panic!("expected module")
        };
        assert_eq!(
            module.named_module.module.self_id().name().as_str(),
            "scalars"
        );
        assert_eq!(
            module.named_module.module.self_id().address(),
            &move_core_types::account_address::AccountAddress::from_hex_literal("0x42").unwrap()
        );
        drop(driver);
    }

    /// A `pub(crate)` function called from another module of the crate is
    /// Move's `public(package)`: a crate is one Move package. The compiled
    /// bytecode of the called module therefore declares the calling module
    /// as its friend and carries the function as `friend`, which is what the
    /// backend knows of package visibility. The XIR of both modules was
    /// produced by the real driver from `package_modules.rs`.
    ///
    /// This is the evidence for the cross-module case: the transactional
    /// runner publishes one module per task, so a crate of two modules
    /// cannot be published on the VM yet (`doc/plan/rust-on-move.md`).
    #[test]
    fn a_package_function_friends_the_calling_module() {
        let fixtures = fixtures();
        let driver = FakeDriver::new(&copying(&[
            &fixtures.join("package_library.xir.json"),
            &fixtures.join("package_user.xir.json"),
        ]));
        let text = fs::read_to_string(fixtures.join("package_modules.rs")).unwrap();
        let (_directory, source) = source_named("package_modules", &text);
        let options = Options {
            sources: vec![source],
            named_address_mapping: vec!["package_modules=0x42".to_owned()],
            ..Default::default()
        };
        let mut buffer = codespan_reporting::term::termcolor::Buffer::no_color();
        let result = {
            let mut emitter = options.error_emitter(&mut buffer);
            crate::run_move_compiler_with_rust_driver(
                emitter.as_mut(),
                options.clone(),
                Some(&driver.path()),
            )
        };
        let (env, units) = result.unwrap_or_else(|error| {
            panic!(
                "{error:#}\n{}",
                String::from_utf8_lossy(&buffer.into_inner())
            )
        });
        // `run_move_compiler` runs the bytecode verifier over both modules,
        // so a verified compilation without errors is the verifier's verdict.
        assert!(!env.has_errors());
        assert_eq!(units.len(), 2);
        let compiled = |name: &str| {
            units
                .iter()
                .find_map(|unit| match unit {
                    legacy_move_compiler::compiled_unit::AnnotatedCompiledUnit::Module(module)
                        if module.named_module.module.self_id().name().as_str() == name =>
                    {
                        Some(&module.named_module.module)
                    },
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no compiled module `{name}`"))
        };
        let library = compiled("library");
        let friends = library
            .friend_decls
            .iter()
            .map(|handle| library.module_id_for_handle(handle).short_str_lossless())
            .collect::<Vec<_>>();
        assert_eq!(friends, vec!["0x42::user".to_owned()], "{friends:?}");
        let named = |definition: &move_binary_format::file_format::FunctionDefinition| {
            let handle = &library.function_handles[definition.function.0 as usize];
            library.identifiers[handle.name.0 as usize]
                .as_str()
                .to_owned()
        };
        let step = library
            .function_defs
            .iter()
            .find(|definition| named(definition) == "step")
            .expect("the package function is compiled");
        assert_eq!(
            step.visibility,
            move_binary_format::file_format::Visibility::Friend
        );
        // The caller is not a friend of itself, and nothing friends it.
        assert!(compiled("user").friend_decls.is_empty());
        drop(driver);
    }

    /// A crate of two modules compiles to two modules at the crate's address,
    /// the bytecode verifier included, with the calls of one into the other
    /// resolved. The XIR of both was produced by the real driver from
    /// `modules.rs` and is read here as the driver's output.
    #[test]
    fn two_module_crate_compiles_to_two_modules() {
        let fixtures = fixtures();
        let driver = FakeDriver::new(&copying(&[
            &fixtures.join("counter.xir.json"),
            &fixtures.join("client.xir.json"),
        ]));
        let text = fs::read_to_string(fixtures.join("modules.rs")).unwrap();
        let (_directory, source) = source_named("modules", &text);
        let options = Options {
            sources: vec![source],
            named_address_mapping: vec!["modules=0x42".to_owned()],
            ..Default::default()
        };
        let mut buffer = codespan_reporting::term::termcolor::Buffer::no_color();
        let result = {
            let mut emitter = options.error_emitter(&mut buffer);
            crate::run_move_compiler_with_rust_driver(
                emitter.as_mut(),
                options.clone(),
                Some(&driver.path()),
            )
        };
        let (env, units) = result.unwrap_or_else(|error| {
            panic!(
                "{error:#}\n{}",
                String::from_utf8_lossy(&buffer.into_inner())
            )
        });
        assert!(!env.has_errors());
        let names = units
            .iter()
            .map(|unit| {
                let legacy_move_compiler::compiled_unit::AnnotatedCompiledUnit::Module(module) =
                    unit
                else {
                    panic!("expected a module")
                };
                assert_eq!(
                    module.named_module.module.self_id().address(),
                    &move_core_types::account_address::AccountAddress::from_hex_literal("0x42")
                        .unwrap()
                );
                module
                    .named_module
                    .module
                    .self_id()
                    .name()
                    .as_str()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["counter".to_owned(), "client".to_owned()]);
        drop(driver);
    }
}
