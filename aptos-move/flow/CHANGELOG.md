# Changelog

All notable changes to the `aptos-move-flow` crate are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [2.2.0] - 2026-12-23

### Added
- `move_package_verify` accepts `functions`, a list of functions to verify
  together, as an alternative to `filter`.
- `move_package_query` accepts `module` to scope `module_summary` and `facts`
  to one module; an unqualified name must be unambiguous.
- `--aborts-if-is-strict` (or `MOVE_FLOW_ABORTS_IF_IS_STRICT`): WP inference
  reports an abort characterization it cannot make exact as an error instead of
  emitting `aborts_if_is_partial`.
- `move-flow mcp --package-root <dir>` refuses packages and local dependencies
  outside the given directory.
- `--platform codex` generates the plugin tree without the Claude Code plugin
  manifest.
- The prover supports `pragma split_vcs_by_assert`, which checks the conditions
  of one function one at a time, and `old(p)` of a value parameter in loop
  invariants.

### Changed
- `move_package_wp` returns the inferred specification blocks with their line
  numbers, and returns its warnings when it infers nothing.
- WP inference reads an opaque callee through its contract only, and a callee
  without a specification through its body when the body has no loops and no
  global memory access. It reports writes it cannot express as errors instead of
  dropping them, and limits the size of generated conditions.
- The inference skill no longer adds or changes callee contracts, and the skills
  make fewer routine status, manifest, and package-wide query calls.
- The prover checks callee `requires` at every call site and the frames of
  function-typed parameters at every use, and reports Boogie errors it
  previously dropped. Specifications that verified under 2.1.0 may now fail.
- `move-flow update` uses the released `self_update` crate instead of a fork.

### Fixed
- Packages the Move Prover accepts no longer fail to compile in the MCP tools
  with "function argument may modify resource ... not declared in
  `modifies_of`".
- Prover soundness: false specifications could verify through type reflection,
  type-parameter aliasing, enum field updates, opaque callees that change spec
  variables or global invariants, function-value results and frames,
  intermediate state labels, and schema include arguments.
- Receiver-style calls in schema includes, spec variable updates, and proof
  blocks resolve instead of producing invalid Boogie.

## [2.1.0] - 2026-09-21

### Added
- `move_spec_check` MCP tool: runs every acceptance check for a specification
  task (compilation, complete target verification, contract-category coverage,
  forbidden weakening) and, given a baseline package, reports whether the
  runtime implementation or the edit scope changed. Returns
  `CANDIDATE_ACCEPTED` when the task is done.
- Specification-inference tactics for `/move-inf`: `hybrid-guided` (default),
  `hybrid-flexible`, and `agent-only`. Hybrid plugins pick the tactic per
  invocation; `--inference-tactic` or `MOVE_FLOW_INFERENCE_TACTIC` sets the
  default, and `agent-only` generates a plugin without the WP tool.
- `move-flow experiment` subcommands (`inventory`, `check-package`, `infer`,
  `prove`, `check-candidate`, `compare-implementation`) with JSONL telemetry.
- Plugin generator options `--evaluation-mode`, `--feedback-level`,
  `--no-wp-simplification`, `--telemetry-jsonl`, and `--flow-source-commit`.
  The generated `move-flow-manifest.json` records the tactic, evaluation flag,
  rendered inference-skill hash, and MCP tool-inventory hash.
- `move_package_verify` and `move_package_wp` accept
  `address::module_name::function_name` filters (numeric or named address);
  an unqualified module name must be unambiguous.
- `move_package_verify` reports loop-invariant evidence and per-obligation
  timeout attribution; the verification skills cover quantifier-instantiation
  replays, lemmas, proof hints, triggers, and `[weight = N]`.
- Specification-inference evaluation study (corpus, sandboxed harness, scorer)
  under `evaluation/spec-inference`.

### Changed
- `move_package_verify` runs one bounded Boogie process per verification root
  and no longer applies `backend.shards` from `Prover.toml`.
- `move_package_verify` enforces a fixed aggregate diagnostic limit in addition
  to `error_limit`; `error_limit` must be in `[1, 20]` and `timeout` in
  `[1, 60]`.
- WP inference handles abort paths, guarded loops, ghost state, map membership,
  companion signatures, vector intrinsics, and sequential call pre-states.
- Generated hook commands receive the session environment and forward hook
  input with `printf` instead of `echo`.
- In an evaluation session the replay tool is not served and manifests naming
  remote (`git` or on-chain) dependencies are refused before any build.

### Fixed
- `/move-inf` failed to register because a leading Tera control tag pushed the
  skill frontmatter off line 1; rendering now refuses any skill or agent whose
  output does not begin with its frontmatter.

## [2.0.0] - 2026-07-11

### Changed
- **Breaking:** `facts` queries report function returns as `returnTypes`, an
  array with one entry per tuple element, instead of the optional
  `returnType` display string.
- **Breaking:** struct types in function signatures, struct fields,
  `resourceAccess`, and cross-module references are fully qualified
  (`address::module::Name`) in `facts` output.
- Package build failures in `move_package_query` return `invalid_params`
  instead of internal errors.

### Added
- Attribute arguments and assignment values are preserved in `facts` output
  (previously only attribute names were serialized).
- Compiler-synthesized lambda-lifted functions are tagged with
  `isLambdaLifted` and linked to their defining function via `definedIn`;
  `module_summary` carries the same flag.
- `move_package_query` is annotated read-only in its MCP tool annotations.

### Fixed
- The `facts` path is guarded against panics, matching `function_usage`.

## [1.1.0] - 2026-06-30

### Added
- `move-flow update [--check]` subcommand for self-updating from
  `aptos-labs/aptos-ai` GitHub releases.

## [1.0.4] - 2026-06-10

### Added
- Cross-platform GitHub Releases pipeline driven by the
  `.github/workflows/move-flow-release.yaml` workflow, producing prebuilt
  archives for `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`,
  `x86_64-apple-darwin`, `aarch64-apple-darwin`, and
  `x86_64-pc-windows-msvc`.

[Unreleased]: https://github.com/aptos-labs/aptos-core/compare/move-flow-v2.2.0...HEAD
[2.2.0]: https://github.com/aptos-labs/aptos-core/compare/move-flow-v2.1.0...move-flow-v2.2.0
[2.1.0]: https://github.com/aptos-labs/aptos-core/compare/move-flow-v2.0.0...move-flow-v2.1.0
[2.0.0]: https://github.com/aptos-labs/aptos-core/compare/move-flow-v1.1.0...move-flow-v2.0.0
[1.1.0]: https://github.com/aptos-labs/aptos-core/compare/move-flow-v1.0.4...move-flow-v1.1.0
[1.0.4]: https://github.com/aptos-labs/aptos-core/releases/tag/move-flow-v1.0.4
