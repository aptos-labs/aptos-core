// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Parser for differential test files.
//!
//! # Directive semantics
//!
//! Directives are embedded as inline comments (`// DIRECTIVE: ...`).
//! A test file has at least one **publish** or **execute** step. Steps run in
//! file order. Each execute step requires at least one **check** directive.
//!
//! ## `// RUN: publish [--print(<sections>)]`
//!
//! The module source extends to the next `// RUN:` or end of file. A check
//! directive in this block is a parse error. Both VMs use the most recently
//! published version of each module.
//!
//! The Move compiler verifies its output during publish. An assembled
//! `.masm` module is verified when a VM loads it, or during publish if the
//! test requests a supported print section.
//!
//! The optional `--print(<csv>)` selects sections for the test's `.exp` snapshot.
//!
//! - `bytecode` disassembles Move bytecode. The harness rejects this section
//!   for `.masm` inputs, which already contain assembly.
//! - `stackless` shows the stackless execution IR.
//! - `micro-ops` shows the lowered micro-ops.
//! - `frame-layout` lists heap-pointer offsets and the `zero_frame` flag for
//!   each lowered function.
//!
//! Sections are emitted in the order above regardless of the order written
//! in `--print(...)`. Unknown tokens or an empty section list cause the
//! test to fail at parse time.
//!
//! ## `// RUN: execute <addr>::<module>::<func> [--type-args <t1>, <t2>, ...] [--args <v1>, <v2>, ...] [--heap-size <n>] [--perturb <spec>] [--commit]`
//!
//! Runs `<func>` on each VM selected by the checks.
//!
//! `--type-args` takes a nonempty, comma-separated list of Move types such as
//! `u64`, `vector<u8>`, or `0x1::string::String`. A struct's module address
//! must be hexadecimal with a `0x` prefix. Malformed types and empty list
//! elements are parse errors.
//!
//! A bare `--args` supplies no values. Empty elements and trailing commas are
//! parse errors. When the type argument count matches, the instantiated
//! signature determines the number and types of values. Use `true` or `false`
//! for `bool`, decimal literals for integers, and a `0x`-prefixed hex address
//! for `address`, `signer`, or `&signer`. Unsupported parameter types, invalid
//! literals, and the wrong number of values fail the test before either VM runs.
//!
//! With too few or too many type arguments, the harness checks only the syntax
//! of the `--args` list. Each selected VM attempts to load the function so the
//! test can check the loader error. The function body never runs in this case.
//!
//! Return values appear in declaration order as `results: <value>, <value>, ...`.
//! Move aborts appear as `aborted: ...`.
//! The harness can display `bool`, integers, `address`, `signer`, `vector<u8>`,
//! `vector<u64>`, and `0x1::string::String`. It rejects other return types
//! only after the VM produces its return values and events.
//!
//! VM errors during loading, execution, or collection of return values and
//! events appear as `error: <message>`. The harness uses the same format if a
//! VM accepts the wrong number of type arguments or returns the wrong number
//! of values, or if a MonoMove signer's return bytes cannot be converted to
//! V1's encoding. These harness diagnostics fail `CHECK-ERROR-PARITY`.
//!
//! If a value fails to decode as its declared return type, its slot displays
//! `<0x… does not decode as <kind>: <reason>>`. The harness still renders the
//! other results and events and processes writes for `--commit`.
//!
//! `--heap-size <n>` sets the MonoMove heap size in bytes, from 1 byte to 1 GiB.
//! A small heap forces garbage collection under allocation pressure. The V1
//! VM has no heap-size knob and ignores it.
//!
//! A step may specify `--perturb <spec>` once to override `MONO_PERTURB` for
//! MonoMove. `--perturb none` disables perturbation for that step. For example,
//! `--perturb poison,gc` poisons frame bytes and collects before allocations
//! that can trigger GC. V1 ignores this option. Builds without debug assertions
//! and baseline updates execute the step unperturbed. See
//! [`mono_move_core::PerturbConfig::parse`] for the spec grammar.
//!
//! `--commit` makes the step a transaction whose global-storage writes are
//! part of its output and outlive it. On success, the output gains a
//! `writes:` segment listing each write as `create`, `modify`, or `delete`
//! with its resource type, address, and bytes (or `writes: none`, or
//! `writes: error: <message>` if they could not be collected). The writes
//! are then committed to the storage both VMs read in later steps: V1's when
//! V1 ran, MonoMove's otherwise. Without it, the step's writes are discarded.
//!
//! Modifiers may appear in any order, each at most once.
//!
//! ## `// CHECK-GC-COUNT: <n>`
//!
//! Checks that MonoMove ran exactly `n` garbage collections during the step.
//! Use `--heap-size` to control when collections occur. A call rejected
//! during loading or argument placement has no count, even for a check of zero.
//!
//! ## `// CHECK: <literal>`
//!
//! Checks the preceding execute step. Both VMs' outputs must match the trimmed
//! literal exactly after trailing whitespace is removed from the output.
//!
//! ## `// CHECK-V1: <literal>` / `// CHECK-V2: <literal>`
//!
//! Like `CHECK`, but applies to only the V1 VM or the MonoMove VM (V2)
//! respectively. Use these when the two VMs intentionally diverge (e.g.,
//! different error messages for aborts).
//!
//! ## `// CHECK-SUBSTR: <pattern>` / `// CHECK-V1-SUBSTR: <pattern>` / `// CHECK-V2-SUBSTR: <pattern>`
//!
//! Like the exact-match variants above, but the pattern only needs to
//! appear as a substring of the actual output. Use this for abort
//! messages whose exact form includes volatile bits like a function-def
//! index or a code offset.
//!
//! ## `// CHECK-ERROR-PARITY`
//!
//! Takes no argument. Both VMs must raise an error. V1 supplies the expected
//! status code, sub-status, and message for comparison with MonoMove's mapped
//! error. Except for MonoMove loader errors, the location must also match,
//! including the function index and bytecode offset when present.
//!
//! The check fails if MonoMove cannot map its error to V1 or lacks a required
//! location. Use `CHECK:` for Move aborts, which both VMs render directly.
//!
//! Each check on an execute step is independent. Empty text patterns are parse
//! errors. A trimmed line matching `^//[/!]*\s*CHECK` (case-sensitive) must
//! be a recognized check directive. For example, `/// CHECK:` is a parse error.
//! A trimmed line matching `^//[/!]*\s*RUN` starts a directive unless an
//! alphanumeric character or `_` immediately follows `RUN`. The directive must
//! use `// RUN: publish` or `// RUN: execute`. Both `//RUN:` and `// RUN execute`
//! are parse errors. `// RUNTIME` is an ordinary comment.
//!
//! # Future extensions
//!
//! - Regex matching for CHECK patterns.

use anyhow::{anyhow, bail, ensure};
use move_command_line_common::{
    parser::{Parser, Token},
    types::TypeToken,
};
use move_core_types::{
    account_address::AccountAddress, identifier::Identifier, language_storage::TypeTag,
};

/// How an expected pattern is matched against actual VM output.
#[derive(Debug, Copy, Clone)]
pub enum MatchKind {
    /// The actual output (trimmed) must equal the pattern exactly.
    Exact,
    /// The actual output must contain the pattern as a substring. Useful
    /// for abort messages whose exact form includes volatile bits like a
    /// function-def index.
    Substring,
}

/// A check directive attached to an execution step.
#[derive(Debug)]
pub enum Check {
    /// V1 VM should produce this output.
    V1(String, MatchKind),
    /// MonoMove VM should produce this output.
    V2(String, MatchKind),
    /// MonoMove VM must have run exactly this many garbage collections.
    /// V2-only: the V1 VM has no GC. Pair with `--heap-size` to drive
    /// collections deterministically.
    GcCount(usize),
    /// Both VMs must fail with a VM error, and MonoMove's failure, mapped into
    /// V1 terms, must match the status, sub-status, message, and error location the
    /// V1 VM reported. Move aborts are not covered.
    ErrorParity,
}

/// A snapshot section requested via `// RUN: publish --print(...)`.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum PrintSection {
    /// Move bytecode disassembly. Selected by `--print(bytecode)`.
    Bytecode,
    /// Stackless execution IR. Selected by `--print(stackless)`.
    Stackless,
    /// Lowered micro-ops. Selected by `--print(micro-ops)`.
    MicroOps,
    /// Per-function GC frame layout.
    /// Selected by `--print(frame-layout)`.
    FrameLayout,
}

/// A single step in a differential test.
#[derive(Debug)]
pub enum Step {
    Publish {
        sources: String,
        print: Vec<PrintSection>,
    },
    Execute {
        address: AccountAddress,
        module_name: Identifier,
        function_name: Identifier,
        /// Empty when the step omits `--type-args`.
        type_args: Vec<TypeTag>,
        args: Vec<String>,
        /// MonoMove heap size in bytes (`--heap-size`). `None` uses the
        /// default. A small heap forces GC under allocation pressure. Has no
        /// effect on the V1 VM.
        heap_size: Option<usize>,
        /// MonoMove perturbation spec (`--perturb`), unparsed. `None` uses the
        /// `MONO_PERTURB` default. Has no effect on the V1 VM.
        perturb: Option<String>,
        /// Whether the step's writes are rendered and committed
        /// (`--commit`).
        commit: bool,
        checks: Vec<Check>,
    },
}

/// Parse a `.move` test file into a sequence of steps.
pub fn parse(content: &str) -> anyhow::Result<Vec<Step>> {
    let mut steps = vec![];

    for raw_line in content.lines() {
        let line = raw_line.trim();

        if let Some(directive) = line.strip_prefix("// RUN:") {
            let directive = directive.trim();

            if let Some(rest) = directive.strip_prefix("publish") {
                steps.push(Step::Publish {
                    sources: String::new(),
                    print: parse_publish_modifiers(rest.trim())?,
                });
            } else if let Some(rest) = directive.strip_prefix("execute") {
                let rest = rest.trim();
                let step = parse_execute_step(rest)
                    .map_err(|err| anyhow!("Failed to parse execute step: {}", err))?;
                steps.push(step);
            } else {
                bail!("Unknown RUN directive: {}", directive);
            }
        } else if let Some(pattern) = line.strip_prefix("// CHECK-V1-SUBSTR:") {
            let pattern = check_pattern("CHECK-V1-SUBSTR", pattern)?;
            attach_check(&mut steps, Check::V1(pattern, MatchKind::Substring))?;
        } else if let Some(pattern) = line.strip_prefix("// CHECK-V2-SUBSTR:") {
            let pattern = check_pattern("CHECK-V2-SUBSTR", pattern)?;
            attach_check(&mut steps, Check::V2(pattern, MatchKind::Substring))?;
        } else if let Some(pattern) = line.strip_prefix("// CHECK-SUBSTR:") {
            let pattern = check_pattern("CHECK-SUBSTR", pattern)?;
            attach_check(&mut steps, Check::V1(pattern.clone(), MatchKind::Substring))?;
            attach_check(&mut steps, Check::V2(pattern, MatchKind::Substring))?;
        } else if let Some(pattern) = line.strip_prefix("// CHECK-V1:") {
            let pattern = check_pattern("CHECK-V1", pattern)?;
            attach_check(&mut steps, Check::V1(pattern, MatchKind::Exact))?;
        } else if let Some(pattern) = line.strip_prefix("// CHECK-V2:") {
            let pattern = check_pattern("CHECK-V2", pattern)?;
            attach_check(&mut steps, Check::V2(pattern, MatchKind::Exact))?;
        } else if let Some(pattern) = line.strip_prefix("// CHECK:") {
            let pattern = check_pattern("CHECK", pattern)?;
            attach_check(&mut steps, Check::V1(pattern.clone(), MatchKind::Exact))?;
            attach_check(&mut steps, Check::V2(pattern, MatchKind::Exact))?;
        } else if line == "// CHECK-ERROR-PARITY" {
            attach_check(&mut steps, Check::ErrorParity)?;
        } else if let Some(count) = line.strip_prefix("// CHECK-GC-COUNT:") {
            let count = count.trim();
            let count = count
                .parse::<usize>()
                .map_err(|err| anyhow!("invalid CHECK-GC-COUNT {:?}: {}", count, err))?;
            attach_check(&mut steps, Check::GcCount(count))?;
        } else if is_check_like(line) {
            bail!("Unknown CHECK directive: {}", line);
        } else if is_run_like(line) {
            bail!("Malformed RUN directive: {}", line);
        } else if let Some(Step::Publish { sources, .. }) = steps.last_mut() {
            sources.push_str(raw_line);
            sources.push('\n');
        }
    }

    ensure!(!steps.is_empty(), "The test has no // RUN: step");
    for step in &steps {
        match step {
            Step::Execute {
                address,
                module_name,
                function_name,
                checks,
                ..
            } => ensure!(
                !checks.is_empty(),
                "Execute step `{}::{}::{}` has no CHECK directive",
                address.to_hex_literal(),
                module_name,
                function_name
            ),
            Step::Publish { .. } => {},
        }
    }

    Ok(steps)
}

/// Parse the modifiers after the `publish` keyword. Currently only
/// `--print(<sections>)` is supported.
fn parse_publish_modifiers(rest: &str) -> anyhow::Result<Vec<PrintSection>> {
    if rest.is_empty() {
        return Ok(vec![]);
    }
    let inner = rest
        .strip_prefix("--print(")
        .and_then(|s| s.strip_suffix(')'))
        .ok_or_else(|| anyhow!("Unrecognized publish modifier: {}", rest))?;
    if inner.trim().is_empty() {
        bail!("`--print()` requires at least one section");
    }
    let mut sections = vec![];
    for raw in inner.split(',') {
        let token = raw.trim();
        let section = match token {
            "bytecode" => PrintSection::Bytecode,
            "stackless" => PrintSection::Stackless,
            "micro-ops" => PrintSection::MicroOps,
            "frame-layout" => PrintSection::FrameLayout,
            _ => bail!("Unknown print section: {:?}", token),
        };
        if sections.contains(&section) {
            bail!("Duplicate print section: {:?}", token);
        }
        sections.push(section);
    }
    Ok(sections)
}

/// Caps the memory a test can request for its heap. A collection needs a
/// second region of the same size.
const MAX_HEAP_SIZE: usize = 1 << 30;

/// Parses execution step.
fn parse_execute_step(line: &str) -> anyhow::Result<Step> {
    // The function id comes first; `--flag` modifiers follow in any order.
    let (id, modifiers) = match line.find("--") {
        Some(i) => (line[..i].trim(), line[i..].trim()),
        None => (line.trim(), ""),
    };

    let mut type_args = vec![];
    let mut args = vec![];
    let mut heap_size = None;
    let mut perturb = None;
    let mut commit = false;
    // Each modifier is `--<flag> <value>`. Split on the ` --` boundary (not bare
    // `--`) so a value containing `--` is not shredded, and match the flag name
    // as a whole token so a typo like `--heap-size9` is rejected rather than
    // silently parsed as `--heap-size 9`.
    if let Some(rest) = modifiers.strip_prefix("--") {
        let mut seen_flags = vec![];
        for group in rest.split(" --").map(str::trim) {
            let (flag, value) = match group.split_once(char::is_whitespace) {
                Some((flag, value)) => (flag, value.trim()),
                None => (group, ""),
            };
            if seen_flags.contains(&flag) {
                bail!("Duplicate execute modifier: --{}", flag);
            }
            seen_flags.push(flag);
            match flag {
                "type-args" => {
                    type_args = parse_type_args(value)
                        .map_err(|err| anyhow!("invalid --type-args {:?}: {:#}", value, err))?;
                },
                "args" => {
                    if !value.is_empty() {
                        args = value.split(',').map(|arg| arg.trim().to_string()).collect();
                        ensure!(
                            args.iter().all(|arg| !arg.is_empty()),
                            "Empty element in --args {:?}",
                            value
                        );
                    }
                },
                "heap-size" => {
                    let size = value
                        .parse::<usize>()
                        .map_err(|err| anyhow!("invalid --heap-size {:?}: {}", value, err))?;
                    ensure!(
                        (1..=MAX_HEAP_SIZE).contains(&size),
                        "--heap-size must be from 1 to {} bytes, got {}",
                        MAX_HEAP_SIZE,
                        size
                    );
                    heap_size = Some(size);
                },
                "perturb" => {
                    if value.is_empty() {
                        bail!("--perturb needs a spec");
                    }
                    perturb = Some(value.to_string());
                },
                "commit" => {
                    if !value.is_empty() {
                        bail!("--commit takes no value, got {:?}", value);
                    }
                    commit = true;
                },
                other => bail!("Unknown execute modifier: --{}", other),
            }
        }
    }

    let id = id.split("::").collect::<Vec<_>>();
    if id.len() != 3 {
        bail!("Expected <addr>::<module>::<func>, got {}", id.join("::"));
    }

    let address = AccountAddress::from_hex_literal(id[0])
        .map_err(|err| anyhow!("Failed to parse address: {}", err))?;
    let module_name =
        Identifier::new(id[1]).map_err(|err| anyhow!("Failed to parse module name: {}", err))?;
    let function_name =
        Identifier::new(id[2]).map_err(|err| anyhow!("Failed to parse function name: {}", err))?;

    Ok(Step::Execute {
        address,
        module_name,
        function_name,
        type_args,
        args,
        heap_size,
        perturb,
        commit,
        checks: vec![],
    })
}

/// Bounds parser recursion while allowing tests to exceed V1's type depth limit.
const MAX_TYPE_ARG_NESTING: usize = 64;

/// Parses a comma-separated list of Move types. Struct addresses must use the `0x` prefix.
fn parse_type_args(list: &str) -> anyhow::Result<Vec<TypeTag>> {
    let tokens = TypeToken::tokenize(list)?
        .into_iter()
        .filter(|(token, _)| !token.is_whitespace())
        .collect::<Vec<_>>();
    // The type parser recurses once per level, so bound the depth first.
    let mut depth: usize = 0;
    for (token, text) in &tokens {
        match token {
            TypeToken::Lt => {
                depth = depth.saturating_add(1);
                ensure!(
                    depth <= MAX_TYPE_ARG_NESTING,
                    "types nest more than {} levels deep",
                    MAX_TYPE_ARG_NESTING
                );
            },
            TypeToken::Gt => depth = depth.saturating_sub(1),
            // Require the same hex prefix as address literals in `--args`.
            TypeToken::AddressIdent => ensure!(
                text.starts_with("0x"),
                "address {} must be a 0x-prefixed hex number",
                text
            ),
            TypeToken::Whitespace | TypeToken::Ident | TypeToken::ColonColon | TypeToken::Comma => {
            },
        }
    }
    let mut parser = Parser::new(tokens);
    let mut type_args = vec![];
    loop {
        type_args.push(parser.parse_type()?.into_type_tag(&|_| None)?);
        if parser.peek_tok().is_none() {
            return Ok(type_args);
        }
        parser.advance(TypeToken::Comma)?;
    }
}

/// Strips the line comment prefix, any additional `/` or `!` markers, and
/// leading whitespace from the body.
fn comment_body(line: &str) -> Option<&str> {
    line.strip_prefix("//")
        .map(|rest| rest.trim_start_matches(['/', '!']).trim_start())
}

/// Recognizes the `CHECK` prefix even in doc comments or with missing or extra whitespace.
fn is_check_like(line: &str) -> bool {
    comment_body(line).is_some_and(|body| body.starts_with("CHECK"))
}

/// Matches `RUN` at the start of a comment body unless the next character is
/// alphanumeric or `_`.
fn is_run_like(line: &str) -> bool {
    comment_body(line)
        .and_then(|body| body.strip_prefix("RUN"))
        .is_some_and(|rest| !rest.starts_with(|next: char| next.is_alphanumeric() || next == '_'))
}

/// An empty substring would match every output, so text checks require a nonempty pattern.
fn check_pattern(directive: &str, pattern: &str) -> anyhow::Result<String> {
    let pattern = pattern.trim();
    ensure!(!pattern.is_empty(), "{} has an empty pattern", directive);
    Ok(pattern.to_string())
}

/// Attach a check to the last execution step.
fn attach_check(steps: &mut [Step], check: Check) -> anyhow::Result<()> {
    match steps.last_mut() {
        Some(Step::Execute { checks, .. }) => {
            checks.push(check);
            Ok(())
        },
        Some(Step::Publish { .. }) => {
            bail!("CHECK directive inside a publish block: it must follow // RUN: execute")
        },
        None => bail!("CHECK directive must follow // RUN: execute"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn execute_parse_error(execute_line: &str) -> String {
        let err = parse(execute_line).expect_err("the execute directive is rejected");
        format!("{:#}", err)
    }

    fn parse_error(content: &str) -> String {
        let err = parse(content).expect_err("the test source is rejected");
        format!("{:#}", err)
    }

    #[test]
    fn empty_middle_element_fails_to_parse() {
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::args::add --args 7,,8"),
            "Failed to parse execute step: Empty element in --args \"7,,8\""
        );
    }

    #[test]
    fn trailing_comma_fails_to_parse() {
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::args::add --args 7,"),
            "Failed to parse execute step: Empty element in --args \"7,\""
        );
    }

    #[test]
    fn repeated_execute_modifier_fails_to_parse() {
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::args::add --args 1 --args 7, 8"),
            "Failed to parse execute step: Duplicate execute modifier: --args"
        );
    }

    #[test]
    fn repeated_unknown_execute_modifier_fails_as_unknown() {
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::args::add --heapsize 9 --heapsize 9"),
            "Failed to parse execute step: Unknown execute modifier: --heapsize"
        );
    }

    #[test]
    fn type_args_parse_to_type_tags() {
        let steps = parse(
            "// RUN: execute 0x42::m::f --type-args u64, i64, 0x1::string::String, \
             vector<0x42::m::Pair<u8, bool>>\n// CHECK: results:\n",
        )
        .expect("the test source parses");
        let [Step::Execute { type_args, .. }] = steps.as_slice() else {
            panic!("the source has one execute step: {:?}", steps);
        };
        let type_args = type_args
            .iter()
            .map(TypeTag::to_canonical_string)
            .collect::<Vec<_>>();
        assert_eq!(type_args, [
            "u64",
            "i64",
            "0x1::string::String",
            "vector<0x42::m::Pair<u8, bool>>"
        ]);
    }

    #[test]
    fn trailing_comma_in_type_args_fails_to_parse() {
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::m::f --type-args u64,"),
            "Failed to parse execute step: invalid --type-args \"u64,\": unexpected end of tokens"
        );
    }

    #[test]
    fn empty_middle_type_arg_fails_to_parse() {
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::m::f --type-args u64,,u8"),
            "Failed to parse execute step: invalid --type-args \"u64,,u8\": unexpected token ,, \
             expected type"
        );
    }

    #[test]
    fn bare_type_args_fails_to_parse() {
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::m::f --type-args"),
            "Failed to parse execute step: invalid --type-args \"\": unexpected end of tokens"
        );
    }

    #[test]
    fn unknown_type_arg_fails_to_parse() {
        let message = execute_parse_error("// RUN: execute 0x42::m::f --type-args nope");
        assert!(
            message.starts_with("Failed to parse execute step: invalid --type-args \"nope\": "),
            "{}",
            message
        );
    }

    #[test]
    fn type_arg_address_without_hex_prefix_fails_to_parse() {
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::m::f --type-args 42::m::Marker"),
            "Failed to parse execute step: invalid --type-args \"42::m::Marker\": address 42 \
             must be a 0x-prefixed hex number"
        );
    }

    #[test]
    fn repeated_type_args_fails_to_parse() {
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::m::f --type-args u64 --type-args u8"),
            "Failed to parse execute step: Duplicate execute modifier: --type-args"
        );
    }

    #[test]
    fn zero_heap_size_fails_to_parse() {
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::m::f --heap-size 0"),
            "Failed to parse execute step: --heap-size must be from 1 to 1073741824 bytes, got 0"
        );
    }

    #[test]
    fn oversized_heap_size_fails_to_parse() {
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::m::f --heap-size 1073741825"),
            "Failed to parse execute step: --heap-size must be from 1 to 1073741824 bytes, got \
             1073741825"
        );
    }

    #[test]
    fn unknown_check_directive_fails_to_parse() {
        let execute = "// RUN: execute 0x42::m::f\n// CHECK: results:\n";
        assert_eq!(
            parse_error(&format!("{}// CHECK-V3: results:\n", execute)),
            "Unknown CHECK directive: // CHECK-V3: results:"
        );
        assert_eq!(
            parse_error(&format!("{}// CHECK-ERROR-PARITY results:\n", execute)),
            "Unknown CHECK directive: // CHECK-ERROR-PARITY results:"
        );
        assert_eq!(
            parse_error("// RUN: publish\nmodule 0x42::m {}\n// CHECKED\n"),
            "Unknown CHECK directive: // CHECKED"
        );
    }

    #[test]
    fn misspelled_check_prefix_fails_to_parse() {
        let execute = "// RUN: execute 0x42::m::f\n// CHECK: results:\n";
        for check in [
            "//CHECK: results:",
            "///CHECK: results:",
            "/// CHECK: results:",
            "//! CHECK: results:",
        ] {
            assert_eq!(
                parse_error(&format!("{}{}\n", execute, check)),
                format!("Unknown CHECK directive: {}", check)
            );
        }
        assert_eq!(
            parse_error("// RUN: publish\nmodule 0x42::m {}\n//  CHECK: results:\n"),
            "Unknown CHECK directive: //  CHECK: results:"
        );
    }

    #[test]
    fn misspelled_run_prefix_fails_to_parse() {
        let execute = "// RUN: execute 0x42::m::f\n// CHECK: results:\n";
        for run in [
            "//RUN: execute 0x42::m::g",
            "/// RUN: execute 0x42::m::g",
            "//! RUN: execute 0x42::m::g",
            "// RUN execute 0x42::m::g",
            "// RUN",
        ] {
            assert_eq!(
                parse_error(&format!("{}{}\n// CHECK: results:\n", execute, run)),
                format!("Malformed RUN directive: {}", run)
            );
        }
        assert_eq!(
            parse_error("// RUN: publish\nmodule 0x42::m {}\n//  RUN: publish\n"),
            "Malformed RUN directive: //  RUN: publish"
        );
    }

    #[test]
    fn unknown_run_subcommand_fails_to_parse() {
        assert_eq!(
            parse_error("// RUN: exec 0x42::m::f\n// CHECK: results:\n"),
            "Unknown RUN directive: exec 0x42::m::f"
        );
    }

    #[test]
    fn source_comment_starting_with_run_parses() {
        let source = "// RUNTIME note\n// RUN_ALL note\n// RUN2 note\nmodule 0x42::m {}\n";
        let steps = parse(&format!("// RUN: publish\n{}", source)).expect("the test source parses");
        let [Step::Publish { sources, .. }] = steps.as_slice() else {
            panic!("the source has one publish step: {:?}", steps);
        };
        assert_eq!(sources, source);
    }

    #[test]
    fn test_without_run_step_fails_to_parse() {
        assert_eq!(
            parse_error("module 0x42::m {}\n"),
            "The test has no // RUN: step"
        );
    }

    #[test]
    fn deeply_nested_type_arg_fails_to_parse() {
        let nested = format!("{}u8{}", "vector<".repeat(65), ">".repeat(65));
        assert_eq!(
            execute_parse_error(&format!(
                "// RUN: execute 0x42::m::f --type-args {}",
                nested
            )),
            format!(
                "Failed to parse execute step: invalid --type-args {:?}: types nest more than 64 \
                 levels deep",
                nested
            )
        );
    }

    #[test]
    fn trailing_bare_modifier_marker_fails_to_parse() {
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::args::add --args 1 --"),
            "Failed to parse execute step: Unknown execute modifier: --"
        );
    }

    #[test]
    fn empty_check_pattern_fails_to_parse() {
        let execute = "// RUN: execute 0x42::m::f\n";
        assert_eq!(
            parse_error(&format!("{}// CHECK-SUBSTR:\n", execute)),
            "CHECK-SUBSTR has an empty pattern"
        );
        assert_eq!(
            parse_error(&format!("{}// CHECK:   \n", execute)),
            "CHECK has an empty pattern"
        );
    }

    #[test]
    fn check_inside_publish_block_fails_to_parse() {
        let content = "\
// RUN: publish
module 0x42::first { public fun f(): u64 { 1 } }
// RUN: execute 0x42::first::f
// CHECK: results: 1
// RUN: publish
module 0x42::second { public fun g(): u64 { 2 } }
// CHECK: results: 2
";
        assert_eq!(
            parse_error(content),
            "CHECK directive inside a publish block: it must follow // RUN: execute"
        );
    }

    #[test]
    fn execute_without_check_at_end_of_file_fails_to_parse() {
        let content = "\
// RUN: publish
module 0x42::store { public fun put() {} public fun get() {} }
// RUN: execute 0x42::store::put --commit
// CHECK: writes: none
// RUN: execute 0x42::store::get
";
        assert_eq!(
            parse_error(content),
            "Execute step `0x42::store::get` has no CHECK directive"
        );
    }

    #[test]
    fn execute_without_check_before_another_step_fails_to_parse() {
        let content = "\
// RUN: publish
module 0x42::store { public fun put() {} public fun get() {} }
// RUN: execute 0x42::store::put --commit
// RUN: execute 0x42::store::get
// CHECK: results:
";
        assert_eq!(
            parse_error(content),
            "Execute step `0x42::store::put` has no CHECK directive"
        );
    }

    #[test]
    fn execute_step_takes_one_perturbation_spec() {
        let step =
            parse_execute_step("0x42::m::f --perturb poison,gc").expect("one `--perturb` parses");
        let Step::Execute { perturb, .. } = step else {
            panic!("an execute step");
        };
        assert_eq!(perturb.as_deref(), Some("poison,gc"));

        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::m::f --perturb gc --perturb poison"),
            "Failed to parse execute step: Duplicate execute modifier: --perturb"
        );
        assert_eq!(
            execute_parse_error("// RUN: execute 0x42::m::f --perturb"),
            "Failed to parse execute step: --perturb needs a spec"
        );
    }
}
