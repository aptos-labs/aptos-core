# Tests for the Move Prover

This directory contains the unit tests for the Move Prover. Those tests are using baseline expectations of produced
prover output (no output on success, specific diagnosis on failure). In addition to the tests here, the prover's
stability also depends on verification tests of the Move standard library and the Diem framework, which are run via the
prover's integration into the Move CLI and configured outside this tree.

> NOTE: in order to run these tests locally, you must have installed tools and setup a few
> environment variables. See [`../doc/user/install.md`](../doc/user/install.md) for details. If the
> environment variables for configuring the prover are not set as described there, **all tests and this
> directory will trivially pass**.

> NOTE: these are baseline tests, with expectations of prover output stored in files ending in
> `.exp`. To update those files, use `UPBL=1 cargo test`. To update or test a single file, you can
> also provide a fragment of the Move source path.

## Running the Prover for Debugging on Sources in this Tree

> NOTE: in contrast to older versions, the prover does not longer automatically pick a configuration file via the MOVE_PROVER_CONFIG variable.

The sources in this tree can currently not be integrated with the Move package system, since some of them don't compile
in combination. To call the prover directly, skipping the package system, use a command as below:

```shell
alias mvp=cargo run -p move-prover -- --config=<my_config.toml>
```

The file at the path to `<my_config.toml>` should contain (at least) the following content:

```toml
language_version = "2.2"  # Or any other options
move_deps = [
  "/Users/<you>/aptos-core/third_party/move/move-stdlib/sources"
]
move_named_address_values = [
  "std=0x1",
  "extensions=0x2",
]
```

The prover dumps debug information to the `debug!` channel of the `log` crate. It shares the logging configuration with the Move compiler as described [here](../../move-compiler-v2/src/logging.rs). One uses the MVC_LOG environment variable to configure the logging. E.g., `MVC_LOG=debug` sends active debug prints to stderr, and `MVC_LOG=debug@my.log` to the given file. While the env var controls the level of logging, `mvp` (above alias) still need to be told to create `debug!` via the verbose flag. The below command line shows how to let `mvp` dump stackless bytecode of all prover phases except compiler; this is useful for targeted debugging of the prover:

```shell
MVC_LOG="move_compiler_v2=info,debug@prover.log" \
  mvp --verbose debug --dump-bytecode enum_invariants.move 
```


## Running Tests: Quick Guide

- In order to regenerate baseline files, use `UPBL=1 cargo test <optional test filter>`
- In order to narrow tests to a particular feature, use `MVP_TEST_FEATURE=<feature> cargo test`. If not set, all
  features will be tested for each test they are enabled for. (See discussion below about feature enabling).
- In order to run tests with consistency checking enabled, add `// flag: --check-inconsistency` to
  the test file or use `MVP_TEST_FLAGS=--check-inconsistency cargo test`.
- In order to run tests with a specific flag combination, use `MVP_TEST_FLAGS=<flags> cargo test`.
- In order to run the tests in the `tests/xsources` tree instead of the default locations, use
  `MVP_TEST_X=1 cargo test`.

Certain comments in the test sources are interpreted by the test driver as test directives. A directive is a single line
comment in the source of the form `// <directive>: <value>`. Directives can be repeated. The following directives are
supported:

- `// flag: <flags>` to run the test with the given flags in addition to the default flags.
- `// no_ci:` exclude this test from running in CI.
- `// exclude_for: <feature>` to exclude a test for a feature configured as "inclusive" (see below).
- `// also_include_for: <feature>` to include a test for a feature configured as
  "exclusive".

Features can be either inclusive or exclusive. For an inclusive feature all tests are run unless explicitly excluded
with `// exclude_for`. For an exclusive feature only those tests are run which have the directive `// also_include_for`.

Currently, the following features are available:

- `default`: runs tests with all default flags.
- `no_opaque`: runs tests in a special mode where the `opaque` pragma is ignored. This increases the load on the prover,
  and functions as a stress test.
- `cvc5`: runs tests configured to use the cvc5 solver as a backend.
- `lean`: runs tests with the Lean-based Verex verifier (`--lean`), only on request; CI requests it in the Lean
  workflow. See below.

## Conventions

There is a convention for test cases under this directory. In general, there are two kinds of test cases, which can be
mixed in a file. The first type of test cases are "correct" Move functions which are expected to be proven so. Another
type of test cases are incorrect Move functions which are expected to be disproven, with the created errors stored in
so-called 'expectation baseline files' (`.exp`). The incorrect functions have suffix `_incorrect` in their names, by
convention. It is expected that only errors for functions with this suffix appear in `.exp` files.

## Verex Verifier Tests

`MVP_TEST_FEATURE=lean cargo test -p move-prover --test testsuite` verifies each test with the Verex verifier
(`$VEREX_ROOT/verex-move`). Set `VEREX_ROOT` to the root of a Verex checkout (`VEREX_ROOT` is required for
the `lean` feature even when `VEREX_MOVE_EXE` is also set; if `APTOS_CORE_ROOT` is set it must match this
workspace root). With `VEREX_ROOT` set, the gate builds and snapshots the verifier (unless `VEREX_MOVE_EXE`
is set); a missing Lean toolchain, invalid `VEREX_ROOT`, mismatched `APTOS_CORE_ROOT`, or failed build fails
the requested gate. When neither `VEREX_ROOT` nor `VEREX_MOVE_EXE` is set, the `lean` trials are visibly
ignored with the standard message on stderr (passing `--ignored` runs them and fails with that message).
Listing tests or selecting no tests needs no verifier.
Its messages differ from Boogie's, so its baselines are `.lean_exp` files stored in the Verex overlay
`$VEREX_ROOT/overlay/aptos-core/` (authoritative per directory, with `.overlay` markers; `UB=1`/`UPBL=1`
always writes to the overlay, and a stale copy beside a source in `aptos-core` is reported as an error).
`MVP_TEST_FILTERS=part1,part2` selects several fixtures in one process, sharing one snapshot.

- Automatic verification uses the verifier's default heartbeat cap. A function that
  verifies but needs more raises its own budget with `pragma heartbeats = N;` in its spec block.
  `MVP_TEST_FLAGS=--heartbeats=N` runs with another default budget.
- A function the automatic verification does not prove, e.g. where Boogie relies on a Move `proof` block or on
  nonlinear arithmetic, is proved in a proof file `foo.proof.lean` for `foo.move` under
  `$VEREX_ROOT/overlay/aptos-core/` (or beside the test in non-overlayed directories / user packages), whose
  header names the test (`verex proofs for "foo.move"`). The failure message names the logical file, and
  `verify f by verex_obligations` there shows the obligations left. Only a file declaring a single module can
  have one. A run writes the test's rendering to `.verex/foo.move.lean`; to open an overlay proof file in the
  Lean editor, generate an untracked local workspace in `$VEREX_ROOT/overlay/aptos-core` with
  `"$VEREX_ROOT/scripts/verex-editor-workspace.py" "$VEREX_ROOT/overlay/aptos-core"`.
- The run uses every core, and each verifier process takes up to about 2 GB of memory.

## Debugging Long Running Tests

By default, the prover uses a timeout of 40 seconds, which can be changed by the `-T=<seconds>`
flag. Healthy tests should never take that long to finish. To avoid flakes in continuous integration, you should test
your tests to be able to pass at least with `-T=20`. To do so use

```shell script
MVP_TEST_FLAGS="-T=20" cargo test -p move-prover
```

## Inconsistency Check

If the flag `--check-inconsistency` is given, the prover not only verifies a target, but also checks if there is any
inconsistent assumption in the verification.

To enable it for a single test, put the flag directive at the head of the test source:

```move
// flag: --check-inconsistency
```

To enable it for a whole run, pass it through `MVP_TEST_FLAGS`:

```shell script
MVP_TEST_FLAGS=--check-inconsistency cargo test -p move-prover
```

A run with the check enabled takes noticeably longer than one without, since each target gets a
second verification condition. That difference is a useful confirmation that the flag actually took
effect.
