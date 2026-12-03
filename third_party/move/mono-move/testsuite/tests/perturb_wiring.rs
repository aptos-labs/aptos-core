// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Checks that perturbations resolved by the harness reach the specializer and
//! runtime. Skipped passes affect the stackless IR and the code the loader
//! produces. Randomized frame layouts are reproducible for a given function
//! and seed, and can differ between functions with identical bodies.
//!
//! A layout change can shift a stack overflow. The raw attempt exposes the
//! shift, while `TransactionalSession::run` reports the unperturbed overflow.
//! Tests stop at the first perturbed configuration when debug assertions are
//! disabled or a baseline update is requested.

use bytes::Bytes;
use mono_move_core::{native::NativeExtensions, Function, PerturbConfig};
use mono_move_global_context::GlobalContext;
use mono_move_output::v1_error::describe_or_fallback;
use mono_move_testsuite::{
    compile, perturb, with_mono_function, InMemoryModuleProvider, RunError, SourceKind,
    TransactionalSession,
};
use move_binary_format::{access::ModuleAccess, compatibility::Compatibility, CompiledModule};
use move_command_line_common::testing::read_env_update_baseline;
use move_core_types::{
    account_address::AccountAddress, ident_str, identifier::IdentStr, language_storage::ModuleId,
    vm_status::StatusCode,
};
use move_transactional_test_runner::vm_test_harness::TestRunConfig;
use specializer::{
    stackless_exec_ir::{Instr, NamedSlot},
    FunctionIR, ModuleIR,
};
use std::collections::BTreeSet;

const SEEDS: std::ops::RangeInclusive<u64> = 1..=8;

/// `orphan` copies its parameter into a local that nothing reads, and passes
/// a copy of it to `id`, which copy propagation redirects to the parameter.
const DEAD_COPIES: &str = r#"
module 0x42::dead_copies

fun id(x: u64): u64
    move_loc x
    ret

public fun orphan(a: u64): u64
    local unread: u64
    copy_loc a
    st_loc unread
    copy_loc a
    call id
    ret
"#;

/// `add7` adds a constant. `products` computes temporaries whose lifetimes do
/// not overlap.
const ARITHMETIC: &str = r#"module 0x42::arithmetic {
    public fun add7(a: u64): u64 { a + 7 }
    public fun products(a: u64, b: u64): u64 {
        let first = (a + b) * (a + 1);
        let second = (b + 2) * (a + 3);
        let third = (a + 4) * (b + 5);
        first + second + third
    }
}"#;

/// Two functions with the same body and several locals of different sizes.
const TWINS: &str = r#"module 0x42::twins {
    public fun first(a: u64, b: u8): u128 {
        let wide = (a as u128) + 1;
        let small = b + 2;
        let word = a * 3;
        let flag = a > 5;
        if (flag) wide + (small as u128) + (word as u128) else wide
    }
    public fun second(a: u64, b: u8): u128 {
        let wide = (a as u128) + 1;
        let small = b + 2;
        let word = a * 3;
        let flag = a > 5;
        if (flag) wide + (small as u128) + (word as u128) else wide
    }
}"#;

/// `recurse` calls `ping` and `pong`, which call each other without bound and
/// have different frames.
const RECURSION: &str = r#"module 0x42::m {
    fun ping(n: u64): u64 { pong(n + 1) + 1 }
    fun pong(n: u64): u64 { let a = n + 3; let b = a + 5; let c = b + 7; ping(c) + a + b + c }
    public fun recurse(): u64 { ping(0) }
}"#;

/// Checks that the harness resolves `spec` to its parsed configuration. When
/// perturbations are disabled, checks for `PerturbConfig::NONE` and returns
/// `None` so the caller can skip assertions that require perturbation.
fn resolved(spec: &str) -> Option<PerturbConfig> {
    let resolved = perturb::resolve(Some(spec)).expect("the spec resolves");
    if !PerturbConfig::AVAILABLE || read_env_update_baseline() {
        assert_eq!(resolved, PerturbConfig::NONE, "{spec}");
        return None;
    }
    let expected = PerturbConfig::parse(spec).expect("the spec parses");
    assert_eq!(resolved, expected, "{spec}");
    Some(resolved)
}

fn sole_module(source: &str, kind: SourceKind) -> CompiledModule {
    compile(source, kind)
        .expect("the source compiles")
        .pop()
        .expect("the source defines one module")
}

/// `source`'s module translated to stackless IR under `perturb`, handed to
/// `body`.
fn with_ir<R>(
    source: &str,
    kind: SourceKind,
    perturb: PerturbConfig,
    body: impl FnOnce(&ModuleIR) -> R,
) -> R {
    let ctx = GlobalContext::with_num_execution_workers(1);
    let guard = ctx
        .try_execution_context(0)
        .expect("a free execution guard");
    let module_ir = specializer::destack(sole_module(source, kind), &guard, perturb)
        .expect("the module translates");
    body(&module_ir)
}

fn function<'a>(module_ir: &'a ModuleIR, name: &str) -> &'a FunctionIR {
    module_ir
        .functions
        .iter()
        .flatten()
        .find(|func| module_ir.module.identifier_at(func.name_idx).as_str() == name)
        .unwrap_or_else(|| panic!("no function `{name}`"))
}

fn instrs(func: &FunctionIR) -> impl Iterator<Item = &Instr<NamedSlot>> {
    func.blocks.iter().flat_map(|block| block.instrs.iter())
}

/// Counts the copies and moves into home slots that no instruction of `func`
/// reads. Panics unless `func` holds only copies, moves, calls and returns.
fn dead_home_copies(func: &FunctionIR) -> usize {
    let reads = |instr: &Instr<NamedSlot>| -> Vec<NamedSlot> {
        if let Instr::Copy { src, .. } | Instr::Move { src, .. } = instr {
            vec![*src]
        } else if let Instr::Call { data } = instr {
            data.args.to_vec()
        } else if let Instr::Ret { srcs } = instr {
            srcs.to_vec()
        } else {
            panic!("the function holds only copies, moves, calls and returns")
        }
    };
    let read: BTreeSet<NamedSlot> = instrs(func).flat_map(reads).collect();
    instrs(func)
        .filter(|instr| {
            matches!(instr, Instr::Copy { dst: dst @ NamedSlot::Home(_), .. }
                | Instr::Move { dst: dst @ NamedSlot::Home(_), .. } if !read.contains(dst))
        })
        .count()
}

/// Counts distinct Transfer destinations written by a copy or move but unused
/// by the next call in the block. Writes after the last call also count.
/// Repeated writes to one slot count once between calls.
fn unread_transfer_writes(func: &FunctionIR) -> usize {
    let mut unread = 0;
    for block in &func.blocks {
        let mut pending = BTreeSet::new();
        for instr in block.instrs.iter() {
            if let Instr::Copy {
                dst: dst @ NamedSlot::Transfer(_),
                ..
            }
            | Instr::Move {
                dst: dst @ NamedSlot::Transfer(_),
                ..
            } = instr
            {
                pending.insert(*dst);
            } else if let Instr::Call { data } = instr {
                for arg in data.args.iter() {
                    pending.remove(arg);
                }
                unread += pending.len();
                pending.clear();
            }
        }
        unread += pending.len();
    }
    unread
}

/// Whether every call of `func` takes its arguments from home slots, which
/// copy propagation substitutes for the Transfer slots the arguments were
/// copied into.
fn calls_read_home_slots(func: &FunctionIR) -> bool {
    instrs(func).all(|instr| {
        if let Instr::Call { data } = instr {
            data.args
                .iter()
                .all(|arg| matches!(arg, NamedSlot::Home(_)))
        } else {
            true
        }
    })
}

/// Copy propagation makes `orphan` pass the parameter directly, leaving an
/// unread Transfer copy. `skip=dce` retains the dead Home copy but still removes
/// the Transfer copy. With DCE enabled, both copies disappear.
#[test]
fn skipping_dce_keeps_dead_home_copies_but_no_unread_transfer_write() {
    let Some(skip_dce) = resolved("skip=dce") else {
        return;
    };
    for (perturb, expected_dead_home_copies) in [(PerturbConfig::NONE, 0), (skip_dce, 1)] {
        with_ir(DEAD_COPIES, SourceKind::Masm, perturb, |module_ir| {
            let orphan = function(module_ir, "orphan");
            assert!(calls_read_home_slots(orphan), "{module_ir}");
            assert_eq!(
                dead_home_copies(orphan),
                expected_dead_home_copies,
                "{module_ir}"
            );
            assert_eq!(unread_transfer_writes(orphan), 0, "{module_ir}");
        });
    }
}

/// With `fuse-imm` skipped, the constant is loaded into a slot and added from
/// there. Unperturbed, it is an immediate operand of the addition.
#[test]
fn skipping_fuse_imm_loads_the_constant_into_a_slot() {
    let Some(skip_fuse_imm) = resolved("skip=fuse-imm") else {
        return;
    };
    let shape = |module_ir: &ModuleIR| {
        let add7 = function(module_ir, "add7");
        let count = |wanted: fn(&Instr<NamedSlot>) -> bool| {
            instrs(add7).filter(|instr| wanted(instr)).count()
        };
        (
            count(|instr| matches!(instr, Instr::BinaryOpImm { .. })),
            count(|instr| matches!(instr, Instr::BinaryOp { .. })),
            count(|instr| matches!(instr, Instr::LdImm { .. } | Instr::LdConst { .. })),
        )
    };
    assert_eq!(
        with_ir(ARITHMETIC, SourceKind::Move, PerturbConfig::NONE, shape),
        (1, 0, 0)
    );
    assert_eq!(
        with_ir(ARITHMETIC, SourceKind::Move, skip_fuse_imm, shape),
        (0, 1, 1)
    );
}

/// With `slot-reuse` skipped, temporaries whose lifetimes do not overlap get
/// slots of their own, so the function uses more home slots.
#[test]
fn skipping_slot_reuse_gives_each_value_its_own_slot() {
    let Some(skip_slot_reuse) = resolved("skip=slot-reuse") else {
        return;
    };
    let slots = |module_ir: &ModuleIR| function(module_ir, "products").num_home_slots;
    let unperturbed = with_ir(ARITHMETIC, SourceKind::Move, PerturbConfig::NONE, slots);
    let skipped = with_ir(ARITHMETIC, SourceKind::Move, skip_slot_reuse, slots);
    assert!(
        skipped > unperturbed,
        "{skipped} home slots with slot reuse skipped, {unperturbed} without"
    );
}

/// What lowering decided about a function's frame: its micro-ops, which name
/// every slot offset, and its frame sizes.
#[derive(Debug, PartialEq, Eq)]
struct Frame {
    ops: Vec<String>,
    data_size: usize,
    extended_size: usize,
}

impl Frame {
    fn of(func: &Function) -> Self {
        Self {
            ops: func.code.ops().iter().map(ToString::to_string).collect(),
            data_size: func.param_and_local_sizes_sum,
            extended_size: func.extended_frame_size,
        }
    }
}

/// The frame of `0x42::<module>::<name>` in `source`, lowered through the
/// loader on a fresh context under `perturb`.
fn lowered_frame(
    source: &str,
    module: &IdentStr,
    name: &IdentStr,
    perturb: PerturbConfig,
) -> Frame {
    let mut ctx = GlobalContext::with_num_execution_workers(1);
    ctx.set_perturb_config(perturb);
    let guard = ctx
        .try_execution_context(0)
        .expect("a free execution guard");
    let mut module_provider = InMemoryModuleProvider::new();
    module_provider.add_modules(&compile(source, SourceKind::Move).expect("the source compiles"));
    with_mono_function(
        &guard,
        &module_provider,
        AccountAddress::from_hex_literal("0x42").expect("a valid address"),
        module,
        name,
        NativeExtensions::new(),
        None,
        |runner| Frame::of(runner.function()),
    )
    .expect("the function loads")
}

fn twin_frame(perturb: PerturbConfig, name: &IdentStr) -> Frame {
    lowered_frame(TWINS, ident_str!("twins"), name, perturb)
}

/// A context set to skip `fuse-imm` lowers `add7` through the loader into
/// other micro-ops than an unperturbed one.
#[test]
fn a_skipped_pass_reaches_lowering_through_the_loader() {
    let Some(skip_fuse_imm) = resolved("skip=fuse-imm") else {
        return;
    };
    let module = ident_str!("arithmetic");
    let add7 = ident_str!("add7");
    let unperturbed = lowered_frame(ARITHMETIC, module, add7, PerturbConfig::NONE);
    let skipped = lowered_frame(ARITHMETIC, module, add7, skip_fuse_imm);
    assert_ne!(skipped.ops, unperturbed.ops);
}

/// A randomized slot layout changes a lowered frame for some seed, gives the
/// same frame for the same seed every time, and shuffles two functions with
/// the same body differently for some seed.
#[test]
fn layout_changes_frames_deterministically_and_per_function() {
    let first = ident_str!("first");
    let second = ident_str!("second");
    let unperturbed = twin_frame(PerturbConfig::NONE, first);
    assert_eq!(
        twin_frame(PerturbConfig::NONE, second),
        unperturbed,
        "the twins lower alike unperturbed"
    );
    let mut changed = 0;
    let mut differ_between_twins = 0;
    for seed in SEEDS {
        let Some(layout) = resolved(&format!("layout={seed}")) else {
            return;
        };
        let frame = twin_frame(layout, first);
        assert_eq!(twin_frame(layout, first), frame, "layout={seed}");
        changed += usize::from(frame != unperturbed);
        differ_between_twins += usize::from(twin_frame(layout, second) != frame);
    }
    assert!(changed > 0, "no seed in {SEEDS:?} changes the frame");
    assert!(
        differ_between_twins > 0,
        "no seed in {SEEDS:?} shuffles the twins differently"
    );
}

/// The error and error location of the stack overflow `outcome` reports.
/// Checks that the error's V1 status is `CALL_STACK_OVERFLOW`.
fn overflow_of(outcome: Result<impl std::fmt::Debug, RunError>) -> String {
    match outcome {
        Err(RunError::Vm(error)) => {
            assert_eq!(
                describe_or_fallback(&error).status,
                StatusCode::CALL_STACK_OVERFLOW,
                "{error}"
            );
            format!("{error} at {:?}", error.location())
        },
        other => panic!("expected a stack overflow, got {other:?}"),
    }
}

/// At least one layout seed must change where `run_attempt` overflows during
/// unbounded recursion. For every seed, `run` must report the unperturbed
/// overflow location.
#[test]
fn layout_moves_a_stack_overflow_that_the_limit_rule_reports_unperturbed() {
    let mut session =
        TransactionalSession::new(&TestRunConfig::default().vm_config, PerturbConfig::NONE);
    let module = sole_module(RECURSION, SourceKind::Move);
    let mut bytes = vec![];
    module.serialize(&mut bytes).expect("the module serializes");
    let address = AccountAddress::from_hex_literal("0x42").expect("a valid address");
    session
        .publish(&address, Compatibility::full_check(), vec![Bytes::from(
            bytes,
        )])
        .expect("the module publishes");
    let id = ModuleId::new(address, ident_str!("m").to_owned());
    let recurse = ident_str!("recurse");
    let unperturbed =
        overflow_of(session.run_attempt(&id, recurse, &[], &[], &[], None, PerturbConfig::NONE));
    // Without perturbation, `run` reports what `run_attempt` reports, in every
    // build.
    assert_eq!(
        overflow_of(session.run(&id, recurse, &[], &[], &[], None, PerturbConfig::NONE)),
        unperturbed
    );
    let mut moved = 0;
    for seed in SEEDS {
        let Some(layout) = resolved(&format!("layout={seed}")) else {
            return;
        };
        let attempt = overflow_of(session.run_attempt(&id, recurse, &[], &[], &[], None, layout));
        moved += usize::from(attempt != unperturbed);
        let reported = overflow_of(session.run(&id, recurse, &[], &[], &[], None, layout));
        assert_eq!(reported, unperturbed, "layout={seed}");
    }
    assert!(moved > 0, "no seed in {SEEDS:?} moves the stack overflow");
}
