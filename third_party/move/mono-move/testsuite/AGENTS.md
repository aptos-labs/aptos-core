# mono-move-testsuite

End-to-end differential tests for the MonoMove VM: each Move source (or assembly) input runs on both the V1 VM and MonoMove (v2), and their behavior is compared. Inputs may also pin specializer golden output (bytecode, stackless IR, micro-ops, frame layout).

## Framework

`tests/differential.rs` builds one `libtest-mimic` trial per input it finds under `tests/test_cases/differential/`. Inputs are `.move` (compiled with `move-compiler-v2`) or `.masm` (assembled with `move-asm`), selected by extension.

## Directives

Each input drives the pipeline with `// RUN:` lines:

- `// RUN: publish [--print(<sections>)]` — compiles the source that follows and installs its modules for both VMs (republishing replaces them). `--print` renders specializer golden output into the `.exp`; sections are any of `bytecode` (`.move` inputs only), `stackless`, `micro-ops`, `frame-layout` (each function's frame pointer map and `zero_frame`). A function that cannot be lowered at publish time renders `skipped (<reason>)`. Printing uses a context of its own, never perturbed, so printed output does not depend on how earlier steps ran. The context keeps the types earlier prints of the test loaded, so descriptor ids continue from theirs, and starts over when a step publishes a module that an earlier step published, so no print lowers against a replaced module's definitions.
- `// RUN: execute <addr>::<mod>::<fn> [--type-args <t1>, ...] [--args <v1>, ...] [--heap-size <n>] [--perturb <spec>] [--commit]` paired with `// CHECK:` / `// CHECK-SUBSTR:` — runs the function on both the V1 VM and mono-move (v2) and checks they agree (and match the expected output). `--type-args` instantiates a generic function. `--args` takes literals for `bool`, integer, `address`, `signer`, and `&signer` parameters; results can be `bool`, integers, `address`, `signer`, `vector<u8>`, `vector<u64>`, or `0x1::string::String`. `--heap-size <n>` sizes the v2 heap in bytes to force garbage collection under allocation pressure (v1 has no such knob and ignores it). `--perturb <spec>` runs mono-move under a perturbation configuration that must not change the result, such as `poison,layout=7,gc,skip=dce` (grammar in `mono_move_core::PerturbConfig::parse`), in place of the `MONO_PERTURB` default (see Running Tests); it may appear once per step, and `--perturb none` runs the step unperturbed whatever `MONO_PERTURB` says. v1 ignores it, and so does a build without debug assertions, which runs the step unperturbed against the same checks. `--commit` adds a `writes:` segment (each resource write as `create`/`modify`/`delete`, or `none`) to the output and commits the writes to the storage later steps read (V1's when it ran), so a step can act on resources an earlier step left behind. Without it, the step's writes are discarded.
- `// CHECK-GC-COUNT: <n>` — asserts mono-move (v2) ran exactly `n` garbage collections during the preceding `execute`. v2-only (the V1 VM has no GC); pair with `--heap-size` to drive collections deterministically. Skipped when the step runs under a perturbation (from `--perturb` or `MONO_PERTURB`) that includes `gc`, which collects before every allocation, or skips a pass, which changes heap use. It checks nothing else about the run.
- `// CHECK-ERROR-PARITY` — asserts both VMs failed with a VM error and that v2's failure, mapped into v1 terms, matches the status code, sub-status, message, and error location v1 reported. Takes no argument: the expected value is v1's actual output. Move aborts are not covered (they carry no VM error to map, and `CHECK:` already compares them).
- `// CHECK-V1: <literal>` / `// CHECK-V2: <literal>` (and the `-SUBSTR:` variants) — like `CHECK` / `CHECK-SUBSTR:`, but apply to only one VM. Use to pin a deliberate, documented divergence between V1 and v2; a step runs only the VMs its checks need.

## Baseline (Golden) Files

Each input with a `--print` section has a `<name>.exp` baseline. Baselines are verified, or refreshed with `UPBL=1`; updates should be explainable for the change.

## Running Tests

```bash
cargo test -p mono-move-testsuite --test differential          # verify against baselines
UPBL=1 cargo test -p mono-move-testsuite --test differential   # update baselines
```

`MONO_PERTURB=<spec>` runs every mono-move run of the harnesses (differential, transactional, unit tests) under that perturbation configuration, unless a step sets its own `--perturb`, which replaces it. Only the harness reads it, once per process, and prints the active configuration. It is refused in a build without debug assertions, which cannot perturb. While a baseline update is requested (`UPBL`, `UB`) every run is unperturbed, so a perturbed run never writes a baseline: `MONO_PERTURB` is refused, and an explicit `--perturb` is checked but ignored.

Perturbations change frame sizes, heap use and gas charges, so they may move where a run stops at a resource limit (`mono_move_core::{ResourceLimit, run_with_limit_rule}`; `mono_move_output::v1_error::resource_limit` classifies an error). A stack overflow can move under `layout` or a skipped pass; an exhausted heap and running out of gas only under a skipped pass; `poison`, `gc`, `heap`, `heap-dead` and `heap-guard` move none. When a perturbed run stops at a limit its configuration can move, the step runs again unperturbed: if that run stops at the same limit, the limit only moved and the unperturbed result is checked; otherwise the perturbed result is checked. A limit only the perturbed run reaches is therefore reported. It can be a defect that shows up as runaway recursion or allocation, or a legitimate difference for a test that runs close to a limit. The rule does not cover the other direction: a perturbation can also move a limit away (a randomized frame that happens to be smaller), so a test whose expected result is a limit reached by bounded recursion can pass unperturbed and differ perturbed. A step that pins an exact limit, such as a recursion depth on either side of mono-move's stack boundary or a heap size that only just fits, should therefore carry `--perturb none`, so it runs unperturbed under every configuration. An allocation too large for any heap is not a resource limit here, since its size does not depend on the configuration. A failed run commits nothing, so repeating it is safe. `tests/perturb_wiring.rs` checks that configurations reach the VM and change what they should.

```bash
MONO_PERTURB=gc cargo test -p mono-move-testsuite --test differential
```

## Transactional Tests

`tests/transactional.rs` runs the compiler-v2 and move-vm transactional corpora on mono-move through the shared framework (`move-transactional-test-runner`), against V1-vm's canonical `.exp` baselines, which this suite cannot update. Trial selection comes from `move-transactional-test-matrix`; sources with a `--gas-budget` run stay ignored because the adapter currently runs unmetered. Trial names carry the corpus (`corpus=compiler-v2`, `corpus=move-vm`), so `-- 'corpus=move-vm'` selects one corpus. `//# run ... --perturb <spec>` runs that task under a perturbation configuration, as `--perturb` does for a differential step, so `--perturb none` runs it unperturbed; V1 ignores it.

A source whose MonoMove output legitimately differs is listed in the matrix crate's `mono_move_divergences` (with a category `Unsupported`, `Semantic`, or `Rendering`, and a reason) and runs against a MonoMove-owned override under `transactional-baselines/<corpus>/<path>.<config>.exp`, one per config. The manifest entry authorizes the overrides: add the entry, then run with `UB=1` to create or refresh the files. If MonoMove matches the canonical baseline under some configs only, list them with `.except(&["<config>"])` on the entry; those configs run against canonical and get no override. Startup rejects override files that no active trial reads, entries with no active trial, and overrides identical to the canonical baseline: the divergence has closed under that config, so `except` it and delete that override, or remove the entry and all its overrides if it closed everywhere.

```bash
cargo test -p mono-move-testsuite --test transactional          # verify
UB=1 cargo test -p mono-move-testsuite --test transactional     # create or refresh overrides
```

## Move Unit Tests

`tests/unit_tests.rs` (framework packages) and `tests/benches_e2e_unit_tests.rs` (`benches-e2e` packages) run each package's `#[test]`s on V1 and MonoMove through `move-unit-test`'s runner with the `mono-move-unit-test-backend` backend. A test fails if the two VMs disagree or MonoMove fails on its own; tests MonoMove cannot run yet are reported as unsupported, and tests whose runs cannot be compared (e.g. V1 writes different values on every run) as incomparable, each with a per-reason histogram (`--nocapture`). `tests/unit_test_fixtures.rs` covers the backend over the `tests/unit-test-fixtures` package.

```bash
cargo test -p mono-move-testsuite --test unit_tests -- --nocapture
```
