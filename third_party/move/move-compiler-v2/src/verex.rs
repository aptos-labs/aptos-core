// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Lean source adapter for compiler-v2's generic XIR reader, and the layer
//! it shares with the Rust adapter in [`crate::verex_rust`].
//!
//! A `.lean` source emits one versioned deployable XIR module. This module
//! owns source discovery and Lean process orchestration; schema validation,
//! model loading, and stackless translation live in [`crate::xir`]. The
//! source-language-neutral parts — the collected XIR modules with their
//! diagnostics, their translation into model diagnostics, and the cap on
//! concurrent child processes — serve both adapters.

pub(crate) use crate::xir::import_sources;
use crate::{xir::XirSource, Options};
use anyhow::{bail, Context, Result};
use codespan::Span;
use codespan_reporting::diagnostic::Severity;
use move_command_line_common::files::{extension_equals, find_filenames, FileHash, LEAN_EXTENSION};
use move_model::model::{GlobalEnv, Loc};
pub use move_model_exchange::{
    overlay::{resolve_expectation_baseline, OVERLAY_APTOS_CORE_REL},
    roots::{
        aptos_core_root_for_workspace, verex_root, verex_root_is_set, VEREX_ROOT_UNSET_MESSAGE,
    },
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    sync::{Condvar, Mutex},
};

const MAX_CONCURRENT_ELABORATIONS: usize = 2;
const VEREX_OPTIONS_ENV: &str = "VEREX_OPTIONS";

// A Lean process opens enough library artifacts during startup that launching
// one per parallel transactional test can exceed the host descriptor limit.
// The cap is shared by every source adapter that runs a child process.
static ACTIVE_ELABORATIONS: Mutex<usize> = Mutex::new(0);
static ELABORATION_AVAILABLE: Condvar = Condvar::new();

/// A permit for one running source-adapter child process.
pub(crate) struct ElaborationPermit;

/// A position emitted by `lean --json`.
///
/// Lean line numbers are one-based while columns are zero-based Unicode scalar
/// offsets. Move diagnostics use zero-based UTF-8 byte offsets, so positions
/// are translated against the exact source passed to Lean.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LeanPosition {
    line: usize,
    column: usize,
}

/// A diagnostic of a source adapter, at byte offsets of its source text.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SourceDiagnostic {
    pub(crate) message: String,
    pub(crate) severity: Severity,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// The diagnostics one source file received, with the exact text they locate
/// against.
pub(crate) struct SourceDiagnostics {
    pub(crate) path: PathBuf,
    pub(crate) text: String,
    pub(crate) is_target: bool,
    pub(crate) diagnostics: Vec<SourceDiagnostic>,
}

/// What the source adapters contribute to the compilation: the XIR modules
/// they emitted, and the diagnostics of the sources they read.
#[derive(Default)]
pub(crate) struct SourceElaboration {
    pub(crate) modules: Vec<XirSource>,
    pub(crate) source_diagnostics: Vec<SourceDiagnostics>,
}

impl SourceElaboration {
    /// Adds another adapter's result to this one.
    pub(crate) fn extend(&mut self, other: Self) {
        self.modules.extend(other.modules);
        self.source_diagnostics.extend(other.source_diagnostics);
    }
}

impl ElaborationPermit {
    pub(crate) fn acquire() -> Self {
        let mut active = ACTIVE_ELABORATIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while *active >= MAX_CONCURRENT_ELABORATIONS {
            active = ELABORATION_AVAILABLE
                .wait(active)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        *active += 1;
        Self
    }
}

impl Drop for ElaborationPermit {
    fn drop(&mut self) {
        let mut active = ACTIVE_ELABORATIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *active -= 1;
        drop(active);
        ELABORATION_AVAILABLE.notify_one();
    }
}

fn parse_position(value: &Value) -> Option<LeanPosition> {
    Some(LeanPosition {
        line: value.get("line")?.as_u64()?.try_into().ok()?,
        column: value.get("column")?.as_u64()?.try_into().ok()?,
    })
}

fn position_to_byte_offset(source: &str, position: LeanPosition) -> Option<usize> {
    let line = position.line.checked_sub(1)?;
    let line_start = if line == 0 {
        0
    } else {
        source
            .match_indices('\n')
            .nth(line - 1)
            .map(|(offset, _)| offset + 1)?
    };
    let line_text = source[line_start..]
        .split_once('\n')
        .map_or_else(|| &source[line_start..], |(line_text, _)| line_text);
    let column_offset = if position.column == line_text.chars().count() {
        line_text.len()
    } else {
        line_text
            .char_indices()
            .nth(position.column)
            .map(|(offset, _)| offset)?
    };
    Some(line_start + column_offset)
}

fn source_mentions_name(source: &str, name: &str) -> bool {
    source
        .split(|character: char| {
            !(character.is_alphanumeric() || character == '_' || character == '\'')
        })
        .any(|word| word == name)
}

fn is_internal_lean_name(name: &str) -> bool {
    if name == "sorryAx" || name.starts_with("Lean.Name.anonymous.") {
        return true;
    }
    let final_component = name.rsplit('.').next().unwrap_or(name);
    final_component.starts_with("_move")
        || final_component.starts_with("_verex")
        || final_component.starts_with('$')
}

/// Remove implementation-generated identifiers from diagnostics at the
/// common Verex boundary. User-authored identifiers with the same spelling
/// remain printable when they occur in the source.
fn sanitize_lean_diagnostic_message(source: &str, message: &str) -> String {
    let message = message.replace("'sorryAx'", "an unresolved expression");
    let mut sanitized = String::with_capacity(message.len());
    let mut remaining = message.as_str();
    while let Some(open) = remaining.find('`') {
        sanitized.push_str(&remaining[..open]);
        let after_open = &remaining[open + 1..];
        let Some(close) = after_open.find('`') else {
            sanitized.push_str(&remaining[open..]);
            return sanitized;
        };
        let name = &after_open[..close];
        let after_name = &after_open[close + 1..];
        if is_internal_lean_name(name) && !source_mentions_name(source, name) {
            const CONFLICT_PREFIX: &str = " (conflicts with ";
            if sanitized.ends_with(CONFLICT_PREFIX) && after_name.starts_with(')') {
                sanitized.truncate(sanitized.len() - CONFLICT_PREFIX.len());
                remaining = &after_name[1..];
            } else {
                if sanitized.ends_with(' ') {
                    sanitized.pop();
                }
                remaining = after_name;
            }
        } else {
            sanitized.push('`');
            sanitized.push_str(name);
            sanitized.push('`');
            remaining = after_name;
        }
    }
    sanitized.push_str(remaining);
    sanitized
}

fn parse_lean_diagnostics(source: &str, output: &[u8]) -> Vec<SourceDiagnostic> {
    String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| {
            let value: Value = serde_json::from_str(line).ok()?;
            let severity = match value.get("severity")?.as_str()? {
                "error" => Severity::Error,
                "warning" => Severity::Warning,
                // Information messages such as `wrote Verex XIR` are process
                // progress, not compiler diagnostics.
                _ => return None,
            };
            let start_position = parse_position(value.get("pos")?)?;
            let mut end_position = value
                .get("endPos")
                .and_then(parse_position)
                .unwrap_or(start_position);
            // Match Lean's language-server range policy. Unless explicitly
            // requested otherwise, a multi-line syntax node highlights only
            // its first line.
            if !value
                .get("keepFullRange")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                && end_position.line > start_position.line
            {
                end_position = LeanPosition {
                    line: start_position.line + 1,
                    column: 0,
                };
            }
            let start = position_to_byte_offset(source, start_position)?;
            let end = position_to_byte_offset(source, end_position)?;
            Some(SourceDiagnostic {
                message: sanitize_lean_diagnostic_message(source, value.get("data")?.as_str()?),
                severity,
                start,
                end: end.max(start),
            })
        })
        .collect()
}

pub(crate) struct LeanSource {
    path: String,
    is_target: bool,
}

pub(crate) fn extract_sources(options: &mut Options) -> Result<Vec<LeanSource>> {
    let mut lean_sources = BTreeMap::new();
    extract_from(&mut options.sources, &mut lean_sources, true)?;
    extract_from(&mut options.sources_deps, &mut lean_sources, false)?;
    Ok(lean_sources
        .into_iter()
        .map(|(path, is_target)| LeanSource { path, is_target })
        .collect())
}

/// Records one extracted source under its canonical path, so that two inputs
/// naming the same file elaborate once. A source which is both a target and a
/// dependency stays a target.
pub(crate) fn add_source(
    sources: &mut BTreeMap<String, bool>,
    source: String,
    is_target: bool,
) -> Result<()> {
    let source = fs::canonicalize(&source)
        .with_context(|| format!("unable to resolve source `{source}`"))?
        .to_string_lossy()
        .into_owned();
    sources
        .entry(source)
        .and_modify(|target| *target |= is_target)
        .or_insert(is_target);
    Ok(())
}

fn extract_from(
    inputs: &mut Vec<String>,
    lean_sources: &mut BTreeMap<String, bool>,
    is_target: bool,
) -> Result<()> {
    let mut move_inputs = vec![];
    for source in inputs.iter() {
        let path = Path::new(source);
        if path.is_file() && extension_equals(path, LEAN_EXTENSION) {
            add_source(lean_sources, source.clone(), is_target)?;
        } else {
            move_inputs.push(source.clone());
            if path.is_dir() {
                for source in
                    find_filenames(&[source], |path| extension_equals(path, LEAN_EXTENSION))?
                {
                    add_source(lean_sources, source, is_target)?;
                }
            }
        }
    }
    *inputs = move_inputs;
    Ok(())
}

pub(crate) fn elaborate_sources(sources: &[LeanSource]) -> Result<SourceElaboration> {
    let mut modules = vec![];
    let mut source_diagnostics = vec![];
    for source in sources {
        let (module, diagnostics) = elaborate_source(&source.path, source.is_target)?;
        if let Some(module) = module {
            modules.push(module);
        }
        if !diagnostics.diagnostics.is_empty() {
            source_diagnostics.push(diagnostics);
        }
    }
    Ok(SourceElaboration {
        modules,
        source_diagnostics,
    })
}

/// Parses comma-separated `name=value` entries from `VEREX_OPTIONS` into
/// `-Dweak.<name>=<value>` flags for Lean elaboration.
///
/// Empty entries are skipped, matching `move-prover`'s `VEREX_OPTIONS`
/// parsing. Duplicate assignments follow left-to-right last-assignment-wins
/// precedence. Malformed entries fail explicitly rather than silently
/// corrupting child arguments.
fn parse_verex_options(raw: &str) -> Result<Vec<String>> {
    let mut effective: Vec<(String, String)> = Vec::new();
    for entry in raw.split(',') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((raw_name, raw_value)) = trimmed.split_once('=') else {
            bail!("invalid {VEREX_OPTIONS_ENV} entry `{trimmed}`: expected `name=value`");
        };
        let name = raw_name.trim();
        let value = raw_value.trim();
        if name.is_empty()
            || name.chars().any(char::is_whitespace)
            || value.contains('=')
            || value.chars().any(char::is_whitespace)
        {
            bail!("invalid {VEREX_OPTIONS_ENV} entry `{trimmed}`: expected `name=value`");
        }
        effective.retain(|(key, _)| key != name);
        effective.push((name.to_owned(), value.to_owned()));
    }
    Ok(effective
        .into_iter()
        .map(|(name, value)| format!("-Dweak.{name}={value}"))
        .collect())
}

fn verex_options_from_env() -> Result<Vec<String>> {
    match std::env::var(VEREX_OPTIONS_ENV) {
        Ok(raw) => parse_verex_options(&raw),
        Err(std::env::VarError::NotPresent) => Ok(Vec::new()),
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("{VEREX_OPTIONS_ENV} is not valid UTF-8")
        },
    }
}

fn lean_elaboration_command(
    verex_move_package: &Path,
    source_path: &Path,
    xir_path: &Path,
    option_args: &[String],
) -> Command {
    let mut command = Command::new("lake");
    command
        .args(["env", "lean", "--json"])
        .args(option_args)
        .arg(source_path)
        .current_dir(verex_move_package)
        .env("VEREX_XIR_OUTPUT", xir_path);
    command
}

fn elaborate_source(
    source: &str,
    is_target: bool,
) -> Result<(Option<XirSource>, SourceDiagnostics)> {
    let source_path = fs::canonicalize(source)
        .with_context(|| format!("unable to resolve Lean source `{source}`"))?;
    let source_text = fs::read_to_string(&source_path)?;
    let option_args = verex_options_from_env()?;
    // Keep the output path in a private, randomly named directory. The Lean
    // exporter requires that its output does not already exist, and a unique
    // directory prevents another local user from replacing the emitted XIR
    // between elaboration and reading it here.
    let xir_dir = tempfile::Builder::new()
        .prefix("verex-")
        .tempdir()
        .context("unable to create private XIR output directory")?;
    let xir_path = xir_dir.path().join("module.xir.json");
    let verex_move_package = move_model_exchange::roots::verex_root()?.join("verex-move");
    let _elaboration_permit = ElaborationPermit::acquire();
    let output =
        lean_elaboration_command(&verex_move_package, &source_path, &xir_path, &option_args)
            .output()
            .with_context(|| {
                format!(
                    "failed to launch `lake` in `{}` for `{}`",
                    verex_move_package.display(),
                    source_path.display()
                )
            })?;
    let diagnostics = SourceDiagnostics {
        path: source_path.clone(),
        text: source_text.clone(),
        is_target,
        diagnostics: parse_lean_diagnostics(&source_text, &output.stdout),
    };
    if !output.status.success() {
        if diagnostics
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error)
        {
            return Ok((None, diagnostics));
        }
        bail!(
            "Verex elaboration failed for `{}` without a structured error diagnostic:\n{}{}",
            source_path.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let json = fs::read_to_string(&xir_path).with_context(|| {
        format!(
            "`{}` did not emit XIR; declare its Move module with `verex module`",
            source_path.display()
        )
    });
    let module = crate::xir::parse_source_with_target(source_path, source_text, &json?, is_target)?;
    Ok((Some(module), diagnostics))
}

pub(crate) fn add_diagnostics(env: &mut GlobalEnv, elaboration: &SourceElaboration) {
    for source in &elaboration.source_diagnostics {
        let file_id = env.add_source(
            FileHash::new(&source.text),
            Rc::new(BTreeMap::new()),
            &source.path.to_string_lossy(),
            &source.text,
            source.is_target,
            source.is_target,
        );
        for diagnostic in &source.diagnostics {
            let start = u32::try_from(diagnostic.start).unwrap_or(u32::MAX);
            let end = u32::try_from(diagnostic.end).unwrap_or(u32::MAX);
            env.diag(
                diagnostic.severity,
                &Loc::new(file_id, Span::new(start, end)),
                &diagnostic.message,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use move_binary_format::access::ModuleAccess;
    use std::collections::BTreeSet;

    /// Verex sources compiler-v2 compiles in these tests.
    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/verex-sources")
    }

    #[test]
    fn converts_lean_character_positions_to_byte_offsets() {
        let source = "first\n    let result ← *poisoned\n";
        assert_eq!(
            position_to_byte_offset(source, LeanPosition { line: 2, column: 4 }),
            Some(10)
        );
        assert_eq!(
            position_to_byte_offset(source, LeanPosition {
                line: 2,
                column: 26
            }),
            Some(34)
        );
    }

    #[test]
    fn parses_lean_json_diagnostics_with_source_ranges() {
        let source = "fun run := do\n  let result ← *poisoned\n";
        let output = br#"{"data":"borrow safety error","endPos":{"column":24,"line":2},"keepFullRange":false,"pos":{"column":2,"line":2},"severity":"error"}"#;
        assert_eq!(parse_lean_diagnostics(source, output), vec![
            SourceDiagnostic {
                message: "borrow safety error".to_owned(),
                severity: Severity::Error,
                start: 16,
                end: 40,
            }
        ]);
    }

    #[test]
    fn lean_diagnostics_hide_internal_names() {
        assert_eq!(
            sanitize_lean_diagnostic_message(
                "fun run (address : Address) := &Counter[address].value",
                "borrow safety error `_moveBorrowReturn0`: a returned reference must derive"
            ),
            "borrow safety error: a returned reference must derive"
        );
        assert_eq!(
            sanitize_lean_diagnostic_message(
                "fun run := pure 0",
                "borrow safety error `victim`: poisoned (conflicts with `_moveBorrowReturn1`)"
            ),
            "borrow safety error `victim`: poisoned"
        );
        assert_eq!(
            sanitize_lean_diagnostic_message(
                "fun run (_moveUser : U64) := _moveUser",
                "invalid local `_moveUser`"
            ),
            "invalid local `_moveUser`"
        );
        assert_eq!(
            sanitize_lean_diagnostic_message(
                "fun run (_moveUser' : U64) := _moveUser'",
                "invalid local `_moveUser'`"
            ),
            "invalid local `_moveUser'`"
        );
        assert_eq!(
            sanitize_lean_diagnostic_message(
                "fun run := pure 0",
                "invalid local `Move.Generated._verexVectorRef0`"
            ),
            "invalid local"
        );
        assert_eq!(
            sanitize_lean_diagnostic_message(
                "fun run := pure 0",
                "cannot evaluate code because 'sorryAx' uses 'sorry' and/or contains errors"
            ),
            "cannot evaluate code because an unresolved expression uses 'sorry' and/or contains errors"
        );
    }

    #[test]
    fn extracts_lean_file() {
        let fixtures = fixtures();
        let mut options = Options {
            sources: vec![fixtures.join("Account.lean").to_string_lossy().into_owned()],
            ..Default::default()
        };
        let sources = extract_sources(&mut options).unwrap();
        assert_eq!(sources.len(), 1);
        assert!(sources[0].is_target);
        assert!(options.sources.is_empty());
    }

    #[test]
    fn deduplicates_equivalent_lean_paths() {
        let fixtures = fixtures();
        let mut options = Options {
            sources: vec![fixtures.join("Account.lean").to_string_lossy().into_owned()],
            sources_deps: vec![fixtures
                .join("../verex-sources/Account.lean")
                .to_string_lossy()
                .into_owned()],
            ..Default::default()
        };
        let sources = extract_sources(&mut options).unwrap();
        assert_eq!(sources.len(), 1);
        assert!(sources[0].is_target);
    }

    #[test]
    #[ignore = "needs VEREX_ROOT (a verex checkout)"]
    fn lean_source_runs_complete_compiler_v2_pipeline() {
        let fixtures = fixtures();
        let options = Options {
            sources: vec![fixtures.join("Account.lean").to_string_lossy().into_owned()],
            ..Default::default()
        };
        let (env, units) = crate::run_move_compiler_to_stderr(options).unwrap();
        assert!(!env.has_errors());
        assert_eq!(units.len(), 1);
        let legacy_move_compiler::compiled_unit::AnnotatedCompiledUnit::Module(module) = &units[0]
        else {
            panic!("expected module")
        };
        assert_eq!(
            module.named_module.module.self_id().name().as_str(),
            "Account"
        );
    }

    #[test]
    #[ignore = "needs VEREX_ROOT (a verex checkout)"]
    fn imported_lean_modules_compile_as_move_dependencies() {
        let fixtures = fixtures();
        // Intentionally put the client first: XIR loading must use declared
        // Move dependencies, not filesystem or command-line order.
        let options = Options {
            sources: [fixtures.join("Client.lean"), fixtures.join("Math.lean")]
                .map(|path| path.to_string_lossy().into_owned())
                .to_vec(),
            ..Default::default()
        };
        let (env, units) = crate::run_move_compiler_to_stderr(options).unwrap();
        assert!(!env.has_errors());
        let names = units
            .iter()
            .map(|unit| match unit {
                legacy_move_compiler::compiled_unit::AnnotatedCompiledUnit::Module(module) => {
                    module
                        .named_module
                        .module
                        .self_id()
                        .name()
                        .as_str()
                        .to_owned()
                },
                legacy_move_compiler::compiled_unit::AnnotatedCompiledUnit::Script(_) => {
                    panic!("expected only modules")
                },
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(
            names,
            BTreeSet::from(["Client".to_owned(), "Math".to_owned()])
        );
        let client = units
            .iter()
            .find_map(|unit| match unit {
                legacy_move_compiler::compiled_unit::AnnotatedCompiledUnit::Module(module)
                    if module.named_module.module.self_id().name().as_str() == "Client" =>
                {
                    Some(&module.named_module.module)
                },
                _ => None,
            })
            .expect("Client module was generated");
        assert!(client
            .immediate_dependencies()
            .iter()
            .any(|dependency| dependency.name().as_str() == "Math"));
    }

    #[test]
    #[ignore = "needs VEREX_ROOT (a verex checkout)"]
    fn lean_source_dependency_is_not_emitted_as_a_target() {
        let fixtures = fixtures();
        let options = Options {
            sources: vec![fixtures.join("Client.lean").to_string_lossy().into_owned()],
            sources_deps: vec![fixtures.join("Math.lean").to_string_lossy().into_owned()],
            ..Default::default()
        };
        let (env, units) = crate::run_move_compiler_to_stderr(options).unwrap();
        assert!(!env.has_errors());
        assert_eq!(units.len(), 1);
        let legacy_move_compiler::compiled_unit::AnnotatedCompiledUnit::Module(module) = &units[0]
        else {
            panic!("expected module")
        };
        assert_eq!(
            module.named_module.module.self_id().name().as_str(),
            "Client"
        );
        let math = env
            .get_modules()
            .find(|module| module.get_name().display(&env).to_string() == "Math")
            .expect("Math dependency was imported");
        assert!(!math.is_target());
    }

    #[test]
    fn parse_verex_options_handles_empty_precedence_and_invalid_entries() {
        assert_eq!(parse_verex_options("").unwrap(), Vec::<String>::new());
        assert_eq!(parse_verex_options(" , , ").unwrap(), Vec::<String>::new());
        assert_eq!(parse_verex_options("verex.certify=true").unwrap(), vec![
            "-Dweak.verex.certify=true"
        ]);
        assert_eq!(
            parse_verex_options(
                " , verex.stageLog=/tmp/stage.log , verex.certify=false , verex.jobs=2 , verex.certify = true , "
            )
            .unwrap(),
            vec![
                "-Dweak.verex.stageLog=/tmp/stage.log",
                "-Dweak.verex.jobs=2",
                "-Dweak.verex.certify=true",
            ]
        );
        assert_eq!(
            parse_verex_options("verex.certify=true,verex.certify=false").unwrap(),
            vec!["-Dweak.verex.certify=false"]
        );
        assert_eq!(parse_verex_options("verex.stageLog=").unwrap(), vec![
            "-Dweak.verex.stageLog="
        ]);

        for invalid in [
            "verex.certify",
            "=true",
            "verex certify=true",
            "verex.certify=true=false",
            "verex.certify=true verex.jobs=2",
        ] {
            let err = parse_verex_options(invalid).unwrap_err().to_string();
            assert!(
                err.contains("invalid VEREX_OPTIONS entry"),
                "unexpected error for `{invalid}`: {err}"
            );
        }
    }

    #[test]
    fn lean_elaboration_command_propagates_verex_options_and_defaults_to_dev_mode() {
        let package = Path::new("/tmp/verex/verex-move");
        let source = Path::new("/tmp/Account.lean");
        let xir = Path::new("/tmp/out/module.xir.json");

        let default_args: Vec<String> = lean_elaboration_command(package, source, xir, &[])
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(default_args, vec![
            "env",
            "lean",
            "--json",
            "/tmp/Account.lean"
        ]);

        let option_args = parse_verex_options("verex.certify=false,verex.certify=true").unwrap();
        let certified_args: Vec<String> =
            lean_elaboration_command(package, source, xir, &option_args)
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
        assert_eq!(certified_args, vec![
            "env",
            "lean",
            "--json",
            "-Dweak.verex.certify=true",
            "/tmp/Account.lean",
        ]);
    }

    #[test]
    #[ignore = "needs VEREX_ROOT (a verex checkout)"]
    fn lean_child_respects_verex_options_and_certified_baseline_update_mode() -> Result<()> {
        if let Ok(case) = std::env::var("VEREX_COMPILER_V2_CHILD_MODE_TEST_CASE") {
            let fixtures = fixtures();
            let options = Options {
                sources: vec![fixtures.join("Account.lean").to_string_lossy().into_owned()],
                ..Default::default()
            };
            let mut buffer = codespan_reporting::term::termcolor::Buffer::no_color();
            let result = {
                let mut emitter = options.error_emitter(&mut buffer);
                crate::run_move_compiler(emitter.as_mut(), options)
            };
            let diagnostics = String::from_utf8_lossy(buffer.as_slice()).into_owned();
            match case.as_str() {
                "unset" | "dev" => {
                    let err = result.unwrap_err();
                    assert!(
                        diagnostics.contains("refusing to update baselines (UB=1) in development mode (verex.certify=false)"),
                        "expected dev-mode baseline-update refusal diagnostic, got:\nerr: {err:#}\ndiagnostics:\n{diagnostics}"
                    );
                },
                "certified" | "certified_override" => {
                    let (env, units) = result?;
                    assert!(!env.has_errors(), "unexpected diagnostics:\n{diagnostics}");
                    assert_eq!(units.len(), 1);
                },
                "invalid" => {
                    let err = result.unwrap_err().to_string();
                    assert!(
                        err.contains("invalid VEREX_OPTIONS entry"),
                        "expected invalid VEREX_OPTIONS error, got: {err}"
                    );
                },
                other => panic!("unexpected case {other}"),
            }
            return Ok(());
        }

        let exe = std::env::current_exe()?;
        for (case, verex_options) in [
            ("unset", None),
            ("dev", Some("verex.certify=true,verex.certify=false")),
            ("certified", Some("verex.certify=true")),
            (
                "certified_override",
                Some("verex.certify=false,verex.verifyHeartbeats=500000,verex.certify=true"),
            ),
            ("invalid", Some("bogus")),
        ] {
            let mut cmd = Command::new(&exe);
            cmd.args([
                "--exact",
                "verex::tests::lean_child_respects_verex_options_and_certified_baseline_update_mode",
                "--include-ignored",
                "--nocapture",
            ])
            .env("VEREX_COMPILER_V2_CHILD_MODE_TEST_CASE", case)
            .env("UB", "1");
            match verex_options {
                Some(value) => {
                    cmd.env(VEREX_OPTIONS_ENV, value);
                },
                None => {
                    cmd.env_remove(VEREX_OPTIONS_ENV);
                },
            }
            let output = cmd.output()?;
            assert!(
                output.status.success(),
                "case {case} failed:\n{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }
}
