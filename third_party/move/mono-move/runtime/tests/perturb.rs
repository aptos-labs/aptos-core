// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Interpreter tests of the runtime perturbations on hand-built functions:
//!
//! - `poison` fills each new frame past its parameters and, after a return,
//!   the callee area past the return values. A collection fails on a poisoned
//!   root before it moves anything.
//! - `gc` collects before every allocation.
//! - `heap` fills new heap objects, except the fields the allocator writes.
//! - `heap-dead` overwrites the bytes that die when a vector shrinks or grows.
//! - `heap-guard` puts guard bytes after every heap object and reports a
//!   changed guard.
//!
//! Without debug assertions, perturbations are unavailable, so tests that
//! require them return early.

mod common;

use mono_move_alloc::GlobalArenaPtr;
use mono_move_core::{
    interner::ModuleId,
    types::{InternedType, Type, EMPTY_TYPE_LIST},
    CallClosureOp, ClosureFuncRef, Code, CodeOffset, DescriptorId, FrameLayoutInfo,
    FrameOffset as FO, Function, FunctionDefinitionIndex, FunctionPtr, MicroOp, OwnedPointers,
    PackClosureOp, PerturbConfig, PointerMap, SafePointEntry, SizedSlot, SortedSafePointEntries,
    VMInternalError, FRAME_METADATA_SIZE, POINTER_VEC_DESCRIPTOR_ID, TRIVIAL_DESCRIPTOR_ID,
    VEC_DATA_OFFSET,
};
use mono_move_global_context::ExecutionGuard;
use mono_move_runtime::{
    error::RuntimeInvariantViolation, InterpreterContext, RuntimeError, VEC_LENGTH_OFFSET,
};
use move_core_types::{
    ability::AbilitySet, account_address::AccountAddress, function::ClosureMask,
};

/// The configuration `spec` parses to, or `None` in a build without debug
/// assertions.
fn perturbation(spec: &str) -> Option<PerturbConfig> {
    PerturbConfig::AVAILABLE.then(|| PerturbConfig::parse(spec).expect("the spec is well formed"))
}

/// Whether `word` carries the poison mark in its top 16 bits.
fn is_marked(word: u64) -> bool {
    word >> 48 == 0xA5A5
}

/// A function without parameters whose frame data takes `data_size` bytes and
/// whose callee region takes `callee_region_size` bytes.
fn function(code: Vec<MicroOp>, data_size: usize, callee_region_size: usize) -> Function {
    Function {
        func_ref: crate::program_func_ref!("test", "test"),
        def_idx: FunctionDefinitionIndex(0),
        has_module_lock: false,
        is_persistent: false,
        code: Code::from_vec(code),
        entry_gas: 0,
        param_slots: vec![],
        param_tys: vec![],
        return_slots: vec![],
        return_tys: EMPTY_TYPE_LIST,
        param_region_size: 0,
        param_and_local_sizes_sum: data_size,
        extended_frame_size: data_size + FRAME_METADATA_SIZE + callee_region_size,
        zero_frame: false,
        frame_layout: FrameLayoutInfo::empty(),
        safe_point_layouts: SortedSafePointEntries::empty(),
    }
}

/// Builds a flat frame map from strictly increasing, 8-byte-aligned byte offsets.
fn frame_slots(offsets: &[u32]) -> FrameLayoutInfo {
    FrameLayoutInfo::new(PointerMap::from_slots(offsets.to_vec()).expect("valid slots"))
}

/// Runs `entry` to success under `perturb` and returns the first `size` bytes
/// of its frame and its collection count.
fn run(entry: &Function, perturb: PerturbConfig, size: u32) -> (Vec<u8>, usize) {
    common::with_perturbed_test_interpreter(entry, perturb, |ctx, entry| {
        run_to_success(ctx, entry, size)
    })
}

/// [`run`] for the entry `build_entry` returns.
fn run_built(
    perturb: PerturbConfig,
    build_entry: impl FnOnce(&ExecutionGuard<'_>) -> Function,
    size: u32,
) -> (Vec<u8>, usize) {
    common::with_perturbed_test_interpreter_built(perturb, build_entry, |ctx, entry| {
        run_to_success(ctx, entry, size)
    })
}

/// Runs `entry` to success on `ctx` and returns the first `size` bytes of its
/// frame and the context's collection count.
fn run_to_success<'guard>(
    ctx: &mut InterpreterContext<'guard>,
    entry: &'guard Function,
    size: u32,
) -> (Vec<u8>, usize) {
    ctx.build_call(entry)
        .expect("the frame fits")
        .run()
        .expect("the call succeeds");
    (
        ctx.root_result_bytes_for_test(0, size).to_vec(),
        ctx.gc_count(),
    )
}

fn word_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("an 8-byte slice"),
    )
}

/// The word at `offset` in `bytes`, which must carry the poison mark.
#[track_caller]
fn assert_poison(bytes: &[u8], offset: usize) -> u64 {
    let word = word_at(bytes, offset);
    assert!(is_marked(word), "{word:#018x} is not poison");
    word
}

/// A function returning a slot it never wrote returns poison under `poison`,
/// and the zeroed slot otherwise.
#[test]
fn poison_fills_a_new_frame() {
    let Some(poison) = perturbation("poison") else {
        return;
    };
    let code = vec![
        MicroOp::Move8 {
            dst: FO(0),
            src: FO(8),
        },
        MicroOp::Return,
    ];
    let entry = Function {
        zero_frame: true,
        ..function(code, 16, 0)
    };

    let (plain, _) = run(&entry, PerturbConfig::NONE, 8);
    assert_eq!(word_at(&plain, 0), 0);
    let (poisoned, _) = run(&entry, poison, 8);
    assert_poison(&poisoned, 0);
}

/// After a callee returns one value, the caller reads the callee's next slot:
/// what the callee wrote there normally, poison under `poison`. The returned
/// value is intact either way.
#[test]
fn poison_covers_the_callee_frame_after_return() {
    let Some(poison) = perturbation("poison") else {
        return;
    };
    let callee = Function {
        return_slots: vec![SizedSlot {
            offset: FO(0),
            size: 8,
            align: 8,
        }],
        ..function(
            vec![
                MicroOp::StoreImm8 {
                    dst: FO(0),
                    imm: 7u64.to_le_bytes(),
                },
                MicroOp::StoreImm8 {
                    dst: FO(8),
                    imm: 42u64.to_le_bytes(),
                },
                MicroOp::Return,
            ],
            16,
            0,
        )
    };
    let callee = FunctionPtr::new(Box::new(callee));
    // The caller's frame is 16 data bytes plus metadata, so the callee's frame
    // starts at offset 40.
    let callee_fp = 16 + FRAME_METADATA_SIZE as u32;
    let entry = function(
        vec![
            MicroOp::CallByPtrExempt { ptr: callee },
            MicroOp::Move8 {
                dst: FO(0),
                src: FO(callee_fp + 8),
            },
            MicroOp::Move8 {
                dst: FO(8),
                src: FO(callee_fp),
            },
            MicroOp::Return,
        ],
        16,
        16,
    );

    let (plain, _) = run(&entry, PerturbConfig::NONE, 16);
    let (poisoned, _) = run(&entry, poison, 16);
    // SAFETY: both interpreters are gone, so nothing references the callee.
    // This is its only deallocation.
    unsafe { callee.free_unchecked() };

    assert_eq!([word_at(&plain, 0), word_at(&plain, 8)], [42, 7]);
    assert_poison(&poisoned, 0);
    assert_eq!(word_at(&poisoned, 8), 7);
}

/// Builds `[7]` and forces GC at instruction 5. Frame slot 8 roots the vector.
/// Slot 48 saves its pre-GC address outside all root layouts so the test can
/// tell whether it moved. Bytes 24..40 hold the vector reference and 40..48
/// hold the element. The function returns the length at offset 0. With
/// `unwritten_safe_point_slot`, the safe point also lists unwritten slot 16.
fn vector_then_collect(unwritten_safe_point_slot: bool) -> Function {
    #[rustfmt::skip]
    let code = vec![
        MicroOp::VecNew { dst: FO(8) },
        MicroOp::SlotBorrow { dst: FO(24), local: FO(8) },
        MicroOp::StoreImm8 { dst: FO(40), imm: 7u64.to_le_bytes() },
        MicroOp::VecPushBack {
            vec_ref: FO(24),
            elem: FO(40),
            elem_size: 8,
            descriptor_id: TRIVIAL_DESCRIPTOR_ID,
        },
        MicroOp::Move8 { dst: FO(48), src: FO(8) },
        MicroOp::ForceGC,
        MicroOp::VecLen { dst: FO(0), vec_ref: FO(24) },
        MicroOp::Return,
    ];
    let safe_points = if unwritten_safe_point_slot {
        vec![SafePointEntry {
            code_offset: CodeOffset(5),
            layout: frame_slots(&[16]),
        }]
    } else {
        vec![]
    };
    Function {
        zero_frame: true,
        frame_layout: frame_slots(&[8]),
        safe_point_layouts: SortedSafePointEntries::new(safe_points),
        ..function(code, 56, 0)
    }
}

/// Without perturbation the unwritten safe-point slot is zero, a null root,
/// and the collection moves the vector away from the address copied before it.
#[test]
fn unwritten_safe_point_slot_is_null_without_poison() {
    let (bytes, gc_count) = run(&vector_then_collect(true), PerturbConfig::NONE, 56);
    assert_eq!(word_at(&bytes, 0), 1);
    assert_eq!(gc_count, 1);
    assert_ne!(word_at(&bytes, 8), word_at(&bytes, 48));
}

/// A poisoned root at offset 16 must fail GC before the vector rooted at
/// offset 8 moves. A subsequent call on the same heap can allocate and collect.
#[test]
fn poisoned_root_fails_the_collection_before_anything_moves() {
    let Some(poison) = perturbation("poison") else {
        return;
    };
    let entry = vector_then_collect(true);
    let healthy = FunctionPtr::new(Box::new(vector_then_collect(false)));
    common::with_perturbed_test_interpreter(&entry, poison, |ctx, entry| {
        assert_fails_on_poisoned_root_16(ctx, entry);

        let root = word_at(ctx.root_result_bytes_for_test(8, 8), 0);
        assert_eq!(root, word_at(ctx.root_result_bytes_for_test(48, 8), 0));
        // SAFETY: the slot holds the address it had before the failed
        // collection, which relocated nothing, so it points at the live
        // vector `[7]` in the heap.
        let (len, elem) = unsafe {
            (
                mono_move_runtime::read_u64(root as *const u8, VEC_LENGTH_OFFSET),
                mono_move_runtime::read_u64(root as *const u8, VEC_DATA_OFFSET),
            )
        };
        assert_eq!((len, elem), (1, 7));

        // SAFETY: `healthy` is freed only after the interpreter is gone.
        let healthy = unsafe { healthy.as_ref_unchecked() };
        ctx.build_call(healthy)
            .expect("the frame fits")
            .run()
            .expect("a collection without poisoned roots succeeds");
        assert_eq!(word_at(ctx.root_result_bytes_for_test(0, 8), 0), 1);
        assert_eq!(ctx.gc_count(), 1);
    });
    // SAFETY: the interpreter is gone, so nothing references the function.
    // This is its only deallocation.
    unsafe { healthy.free_unchecked() };
}

/// A caller's frame layout lists a slot in its callee region, which a callee
/// that collects never writes. Poisoning the callee's frame nulls that slot,
/// so the collection succeeds.
#[test]
fn poisoning_a_callee_frame_nulls_the_caller_slots_in_it() {
    let Some(poison) = perturbation("poison") else {
        return;
    };
    let callee = FunctionPtr::new(Box::new(function(
        vec![MicroOp::ForceGC, MicroOp::Return],
        16,
        0,
    )));
    // The caller's frame is 8 data bytes plus metadata, so its callee region
    // starts at offset 32 and the pointer slot at 40 is the callee's offset 8.
    let entry = Function {
        zero_frame: true,
        frame_layout: frame_slots(&[8 + FRAME_METADATA_SIZE as u32 + 8]),
        ..function(
            vec![MicroOp::CallByPtrExempt { ptr: callee }, MicroOp::Return],
            8,
            16,
        )
    };

    let (_, gc_count) = run(&entry, poison, 8);
    // SAFETY: the interpreter is gone, so nothing references the callee. This
    // is its only deallocation.
    unsafe { callee.free_unchecked() };
    assert_eq!(gc_count, 1);
}

/// Four vector allocations collect at least four times under `gc` and never
/// without, on a heap far larger than they need, and the first vector
/// survives every collection.
#[test]
fn gc_collects_before_every_allocation() {
    let Some(gc) = perturbation("gc") else {
        return;
    };
    let vector_slots = [8, 16, 24, 32];
    let mut code = vec![];
    for slot in vector_slots {
        #[rustfmt::skip]
        code.extend([
            MicroOp::VecNew { dst: FO(slot) },
            MicroOp::SlotBorrow { dst: FO(40), local: FO(slot) },
            MicroOp::StoreImm8 { dst: FO(56), imm: u64::from(slot).to_le_bytes() },
            MicroOp::VecPushBack {
                vec_ref: FO(40),
                elem: FO(56),
                elem_size: 8,
                descriptor_id: TRIVIAL_DESCRIPTOR_ID,
            },
        ]);
    }
    code.extend([
        MicroOp::SlotBorrow {
            dst: FO(40),
            local: FO(8),
        },
        MicroOp::VecLen {
            dst: FO(0),
            vec_ref: FO(40),
        },
        MicroOp::Return,
    ]);
    let entry = Function {
        zero_frame: true,
        frame_layout: frame_slots(&vector_slots),
        ..function(code, 64, 0)
    };

    let (plain, plain_gc_count) = run(&entry, PerturbConfig::NONE, 8);
    let (collected, gc_count) = run(&entry, gc, 8);
    assert_eq!(word_at(&plain, 0), 1);
    assert_eq!(word_at(&collected, 0), 1);
    assert_eq!(plain_gc_count, 0);
    assert!(
        gc_count >= vector_slots.len(),
        "{gc_count} collections for {} allocations",
        vector_slots.len()
    );
}

/// The type of a closure without parameters or results.
fn no_argument_closure_ty() -> InternedType {
    static TY: Type = Type::Function {
        args: EMPTY_TYPE_LIST,
        results: EMPTY_TYPE_LIST,
        abilities: AbilitySet::EMPTY,
    };
    GlobalArenaPtr::from_static(&TY)
}

/// Publishes the descriptor of a 16-byte heap struct whose second word, at
/// offset 8, is a heap pointer.
fn holder_descriptor(guard: &ExecutionGuard<'_>) -> DescriptorId {
    static MODULE_ID: ModuleId =
        ModuleId::new(AccountAddress::ONE, GlobalArenaPtr::from_static("test"));
    let ty = guard.intern_nominal(
        GlobalArenaPtr::from_static(&MODULE_ID),
        GlobalArenaPtr::from_static("Holder"),
        EMPTY_TYPE_LIST,
    );
    guard.publish_struct_descriptor(
        ty,
        16,
        PointerMap::from_slots(vec![8]).expect("a valid slot"),
    )
}

/// A function whose frame data takes `data_size` bytes, of which offset 8
/// holds a heap pointer, and whose callee region takes `callee_region_size`.
fn function_with_root_at_8(
    code: Vec<MicroOp>,
    data_size: usize,
    callee_region_size: usize,
) -> Function {
    Function {
        zero_frame: true,
        frame_layout: frame_slots(&[8]),
        ..function(code, data_size, callee_region_size)
    }
}

/// Allocates a heap struct and returns its first word, which nothing wrote:
/// zero normally, poison under `heap`, a different poison under another seed,
/// and the same poison when run again.
#[test]
fn heap_fills_a_new_object() {
    let (Some(heap), Some(other_seed)) = (perturbation("heap"), perturbation("heap=1")) else {
        return;
    };
    let entry = |guard: &ExecutionGuard<'_>| {
        let holder = holder_descriptor(guard);
        #[rustfmt::skip]
        let code = vec![
            MicroOp::HeapNew { dst: FO(8), descriptor_id: holder },
            MicroOp::HeapMoveFrom8 { dst: FO(0), heap_ptr: FO(8), offset: 0 },
            MicroOp::Return,
        ];
        function_with_root_at_8(code, 16, 0)
    };

    let (plain, _) = run_built(PerturbConfig::NONE, entry, 8);
    assert_eq!(word_at(&plain, 0), 0);
    let (poisoned, _) = run_built(heap, entry, 8);
    let word = assert_poison(&poisoned, 0);
    let (again, _) = run_built(heap, entry, 8);
    assert_eq!(word_at(&again, 0), word, "the fill is deterministic");
    let (reseeded, _) = run_built(other_seed, entry, 8);
    let other_word = assert_poison(&reseeded, 0);
    assert_ne!(other_word, word, "another seed gives another fill");
}

/// Pushes one element onto an empty vector, then returns its length and the
/// word after the element, in the vector's unused capacity. Under `heap` the
/// length is still 1, because the allocator writes the length a new vector
/// starts with, while the capacity holds poison.
#[test]
fn heap_writes_the_length_of_a_new_vector() {
    let Some(heap) = perturbation("heap") else {
        return;
    };
    #[rustfmt::skip]
    let code = vec![
        MicroOp::VecNew { dst: FO(8) },
        MicroOp::SlotBorrow { dst: FO(16), local: FO(8) },
        MicroOp::StoreImm8 { dst: FO(32), imm: 7u64.to_le_bytes() },
        MicroOp::VecPushBack {
            vec_ref: FO(16),
            elem: FO(32),
            elem_size: 8,
            descriptor_id: TRIVIAL_DESCRIPTOR_ID,
        },
        MicroOp::VecLen { dst: FO(0), vec_ref: FO(16) },
        MicroOp::HeapMoveFrom8 {
            dst: FO(40),
            heap_ptr: FO(8),
            offset: (VEC_DATA_OFFSET + 8) as u32,
        },
        MicroOp::Return,
    ];
    let entry = function_with_root_at_8(code, 48, 0);

    let (plain, _) = run(&entry, PerturbConfig::NONE, 48);
    assert_eq!([word_at(&plain, 0), word_at(&plain, 40)], [1, 0]);
    let (poisoned, _) = run(&entry, heap, 48);
    assert_eq!(word_at(&poisoned, 0), 1);
    assert_poison(&poisoned, 40);
}

/// Packs a closure that captures nothing, deep-copies it, collects and calls
/// it, under `heap` and without. The deep copy and the collection follow the
/// closure's captured-data pointer, so both rely on the allocator writing it
/// as null.
#[test]
fn heap_keeps_a_non_capturing_closure_usable() {
    let Some(heap) = perturbation("heap") else {
        return;
    };
    let callee = FunctionPtr::new(Box::new(Function {
        return_slots: vec![SizedSlot {
            offset: FO(0),
            size: 8,
            align: 8,
        }],
        ..function(
            vec![
                MicroOp::StoreImm8 {
                    dst: FO(0),
                    imm: 42u64.to_le_bytes(),
                },
                MicroOp::Return,
            ],
            8,
            0,
        )
    }));
    // The caller's frame is 16 data bytes plus metadata, so the callee's frame,
    // and its return value, start at offset 40.
    let callee_fp = 16 + FRAME_METADATA_SIZE as u32;
    let entry = function_with_root_at_8(
        vec![
            MicroOp::PackClosure(Box::new(PackClosureOp {
                dst: FO(8),
                func_ref: ClosureFuncRef::Resolved(callee),
                mask: ClosureMask::empty(),
                persistent: false,
                captured_data_descriptor_id: None,
                values_size: 0,
                captured_layout_id: None,
                captured: vec![],
            })),
            MicroOp::DeepCopyHeapPtrs {
                base: FO(8),
                pointers: OwnedPointers::OneSlot(0),
            },
            MicroOp::ForceGC,
            MicroOp::CallClosure(Box::new(CallClosureOp {
                closure_src: FO(8),
                closure_ty: no_argument_closure_ty(),
                provided_args: vec![],
            })),
            MicroOp::Move8 {
                dst: FO(0),
                src: FO(callee_fp),
            },
            MicroOp::Return,
        ],
        16,
        8,
    );

    let (plain, plain_gc_count) = run(&entry, PerturbConfig::NONE, 8);
    let (poisoned, gc_count) = run(&entry, heap, 8);
    // SAFETY: both interpreters are gone, so nothing references the callee.
    // This is its only deallocation.
    unsafe { callee.free_unchecked() };
    assert_eq!([word_at(&plain, 0), word_at(&poisoned, 0)], [42, 42]);
    assert_eq!([plain_gc_count, gc_count], [1, 1]);
}

/// Allocates a heap struct, writes its first word but not its pointer field,
/// collects, and returns both words. Under `heap` the collection succeeds and
/// leaves the poison in the field, which the collector skips as it skips null.
#[test]
fn heap_poison_in_a_pointer_field_survives_a_collection() {
    let Some(heap) = perturbation("heap") else {
        return;
    };
    let entry = |guard: &ExecutionGuard<'_>| {
        let holder = holder_descriptor(guard);
        #[rustfmt::skip]
        let code = vec![
            MicroOp::HeapNew { dst: FO(8), descriptor_id: holder },
            MicroOp::HeapMoveToImm8 { heap_ptr: FO(8), offset: 0, imm: 7 },
            MicroOp::ForceGC,
            MicroOp::HeapMoveFrom8 { dst: FO(0), heap_ptr: FO(8), offset: 0 },
            MicroOp::HeapMoveFrom8 { dst: FO(16), heap_ptr: FO(8), offset: 8 },
            MicroOp::Return,
        ];
        function_with_root_at_8(code, 24, 0)
    };

    let (plain, plain_gc_count) = run_built(PerturbConfig::NONE, entry, 24);
    assert_eq!([word_at(&plain, 0), word_at(&plain, 16)], [7, 0]);
    assert_eq!(plain_gc_count, 1);
    let (poisoned, gc_count) = run_built(heap, entry, 24);
    assert_eq!(word_at(&poisoned, 0), 7);
    assert_poison(&poisoned, 16);
    assert_eq!(gc_count, 1);
}

/// Copies the never-written pointer field of a heap struct into a frame root
/// and collects. Without perturbation the field is null and the collection
/// succeeds; under `heap` the root holds poison and the collection fails on
/// it before it runs.
#[test]
fn heap_poison_copied_into_a_root_fails_the_collection() {
    let Some(heap) = perturbation("heap") else {
        return;
    };
    let entry = |guard: &ExecutionGuard<'_>| {
        let holder = holder_descriptor(guard);
        #[rustfmt::skip]
        let code = vec![
            MicroOp::HeapNew { dst: FO(8), descriptor_id: holder },
            MicroOp::HeapMoveFrom8 { dst: FO(16), heap_ptr: FO(8), offset: 8 },
            MicroOp::ForceGC,
            MicroOp::Return,
        ];
        Function {
            zero_frame: true,
            frame_layout: frame_slots(&[8, 16]),
            ..function(code, 24, 0)
        }
    };

    let (_, plain_gc_count) = run_built(PerturbConfig::NONE, entry, 8);
    assert_eq!(plain_gc_count, 1);
    common::with_perturbed_test_interpreter_built(heap, entry, |ctx, entry| {
        assert_fails_on_poisoned_root_16(ctx, entry)
    });
}

/// Runs `entry` on `ctx`, which has not collected yet, and checks that the
/// call fails on the poison in the GC root at frame offset 16 before the
/// collection starts.
#[track_caller]
fn assert_fails_on_poisoned_root_16<'guard>(
    ctx: &mut InterpreterContext<'guard>,
    entry: &'guard Function,
) {
    let message = invariant_violation_message(ctx, entry);
    assert!(
        message.starts_with("GC root at frame offset 16 holds the poison value 0xa5a5"),
        "{message}"
    );
    assert_eq!(ctx.gc_count(), 0);
}

/// Runs `entry`, which must fail with an `Unreachable` invariant violation,
/// and returns the violation's message.
fn invariant_violation_message<'guard>(
    ctx: &mut InterpreterContext<'guard>,
    entry: &'guard Function,
) -> String {
    let err = ctx
        .build_call(entry)
        .expect("the frame fits")
        .run()
        .err()
        .expect("the call fails")
        .into_error();
    unreachable_message(&err)
}

/// The message of `err`, which must be an `Unreachable` invariant violation.
fn unreachable_message(err: &VMInternalError) -> String {
    let Some(RuntimeError::InvariantViolation(RuntimeInvariantViolation::Unreachable(message))) =
        err.downcast_ref::<RuntimeError>()
    else {
        panic!("not an invariant violation: {err:?}");
    };
    message.clone()
}

/// Pushes 7 and 9 onto an empty vector, pops 9, and returns the length, the
/// popped value and the slot it left, read past the length. The slot keeps 9
/// normally and holds poison under `heap-dead`.
#[test]
fn heap_dead_fills_the_popped_slot() {
    let Some(heap_dead) = perturbation("heap-dead") else {
        return;
    };
    #[rustfmt::skip]
    let code = vec![
        MicroOp::VecNew { dst: FO(8) },
        MicroOp::SlotBorrow { dst: FO(16), local: FO(8) },
        MicroOp::StoreImm8 { dst: FO(32), imm: 7u64.to_le_bytes() },
        MicroOp::VecPushBack {
            vec_ref: FO(16),
            elem: FO(32),
            elem_size: 8,
            descriptor_id: TRIVIAL_DESCRIPTOR_ID,
        },
        MicroOp::StoreImm8 { dst: FO(32), imm: 9u64.to_le_bytes() },
        MicroOp::VecPushBack {
            vec_ref: FO(16),
            elem: FO(32),
            elem_size: 8,
            descriptor_id: TRIVIAL_DESCRIPTOR_ID,
        },
        MicroOp::VecPopBack { dst: FO(40), vec_ref: FO(16), elem_size: 8 },
        MicroOp::VecLen { dst: FO(0), vec_ref: FO(16) },
        MicroOp::HeapMoveFrom8 {
            dst: FO(48),
            heap_ptr: FO(8),
            offset: (VEC_DATA_OFFSET + 8) as u32,
        },
        MicroOp::Return,
    ];
    let entry = function_with_root_at_8(code, 56, 0);

    let (plain, _) = run(&entry, PerturbConfig::NONE, 56);
    assert_eq!(
        [word_at(&plain, 0), word_at(&plain, 40), word_at(&plain, 48)],
        [1, 9, 9]
    );
    let (poisoned, _) = run(&entry, heap_dead, 56);
    assert_eq!([word_at(&poisoned, 0), word_at(&poisoned, 40)], [1, 9]);
    assert_poison(&poisoned, 48);
}

/// The fifth push grows a four-element vector. An untracked copy of the old
/// address lets the test read that buffer directly. Its length stays four in
/// both runs. Its first element is normally 10 and is poisoned under `heap-dead`.
#[test]
fn heap_dead_fills_the_buffer_a_vector_grew_out_of() {
    let Some(heap_dead) = perturbation("heap-dead") else {
        return;
    };
    let mut code = vec![MicroOp::VecNew { dst: FO(8) }, MicroOp::SlotBorrow {
        dst: FO(16),
        local: FO(8),
    }];
    for value in 10..15u64 {
        if value == 14 {
            code.push(MicroOp::Move8 {
                dst: FO(40),
                src: FO(8),
            });
        }
        #[rustfmt::skip]
        code.extend([
            MicroOp::StoreImm8 { dst: FO(32), imm: value.to_le_bytes() },
            MicroOp::VecPushBack {
                vec_ref: FO(16),
                elem: FO(32),
                elem_size: 8,
                descriptor_id: TRIVIAL_DESCRIPTOR_ID,
            },
        ]);
    }
    #[rustfmt::skip]
    code.extend([
        MicroOp::VecLen { dst: FO(0), vec_ref: FO(16) },
        MicroOp::HeapMoveFrom8 {
            dst: FO(48),
            heap_ptr: FO(40),
            offset: VEC_LENGTH_OFFSET as u32,
        },
        MicroOp::HeapMoveFrom8 {
            dst: FO(56),
            heap_ptr: FO(40),
            offset: VEC_DATA_OFFSET as u32,
        },
        MicroOp::Return,
    ]);
    let entry = function_with_root_at_8(code, 64, 0);

    let (plain, _) = run(&entry, PerturbConfig::NONE, 64);
    assert_eq!(
        [word_at(&plain, 0), word_at(&plain, 48), word_at(&plain, 56)],
        [5, 4, 10]
    );
    let (poisoned, _) = run(&entry, heap_dead, 64);
    assert_eq!([word_at(&poisoned, 0), word_at(&poisoned, 48)], [5, 4]);
    assert_poison(&poisoned, 56);
}

/// The start of the error message for a changed guard after the first object
/// on the heap: a 16-byte heap struct, 24 bytes with its header.
const FIRST_GUARD_CHANGED: &str =
    "heap guard after the object at buffer offset 0 (size 24) changed at guard byte";

/// Allocates a 16-byte heap struct and writes a word at offset 16, just past
/// its end, then collects if `collect`.
fn write_past_holder(guard: &ExecutionGuard<'_>, collect: bool) -> Function {
    let holder = holder_descriptor(guard);
    #[rustfmt::skip]
    let mut code = vec![
        MicroOp::HeapNew { dst: FO(8), descriptor_id: holder },
        MicroOp::HeapMoveToImm8 { heap_ptr: FO(8), offset: 16, imm: 0x0707_0707_0707_0707 },
    ];
    if collect {
        code.push(MicroOp::ForceGC);
    }
    code.push(MicroOp::Return);
    function_with_root_at_8(code, 16, 0)
}

/// A write just past the end of a heap object goes unnoticed without
/// perturbation. Under `heap-guard` it changes the object's guard, which the
/// next collection reports before it moves anything: no collection is
/// counted, and the damage stays, so a later call that collects on the same
/// heap reports it again.
#[test]
fn heap_guard_catches_a_write_past_an_object_at_the_next_collection() {
    let Some(heap_guard) = perturbation("heap-guard") else {
        return;
    };
    let (_, plain_gc_count) = run_built(
        PerturbConfig::NONE,
        |guard| write_past_holder(guard, true),
        8,
    );
    assert_eq!(plain_gc_count, 1);

    let collecting = FunctionPtr::new(Box::new(vector_then_collect(false)));
    common::with_perturbed_test_interpreter_built(
        heap_guard,
        |guard| write_past_holder(guard, true),
        |ctx, entry| {
            let message = invariant_violation_message(ctx, entry);
            assert!(message.starts_with(FIRST_GUARD_CHANGED), "{message}");
            assert_eq!(ctx.gc_count(), 0, "the collection did not start");

            // SAFETY: `collecting` is freed only after the interpreter is gone.
            let collecting = unsafe { collecting.as_ref_unchecked() };
            let message = invariant_violation_message(ctx, collecting);
            assert!(message.starts_with(FIRST_GUARD_CHANGED), "{message}");
            assert_eq!(ctx.gc_count(), 0);
        },
    );
    // SAFETY: the interpreter is gone, so nothing references the function.
    // This is its only deallocation.
    unsafe { collecting.free_unchecked() };
}

/// Allocates a 16-byte heap struct, writes a word just past its end, then
/// pops from an empty vector, which fails the call with a VM error.
fn write_past_holder_then_fail(guard: &ExecutionGuard<'_>) -> Function {
    let holder = holder_descriptor(guard);
    #[rustfmt::skip]
    let code = vec![
        MicroOp::HeapNew { dst: FO(8), descriptor_id: holder },
        MicroOp::HeapMoveToImm8 { heap_ptr: FO(8), offset: 16, imm: 0x0707_0707_0707_0707 },
        MicroOp::VecNew { dst: FO(16) },
        MicroOp::SlotBorrow { dst: FO(24), local: FO(16) },
        MicroOp::VecPopBack { dst: FO(40), vec_ref: FO(24), elem_size: 8 },
        MicroOp::Return,
    ];
    Function {
        zero_frame: true,
        frame_layout: frame_slots(&[8, 16]),
        ..function(code, 48, 0)
    }
}

/// A call that writes past the end of an object and then fails with a VM
/// error reports the error without perturbation, and the session finishes.
/// Under `heap-guard` the call reports the changed guard, and finishing the
/// session reports it again instead of copying objects out of the damaged
/// heap.
#[test]
fn heap_guard_reports_a_write_past_an_object_in_a_call_that_fails() {
    let Some(heap_guard) = perturbation("heap-guard") else {
        return;
    };
    let ((), finished) = common::with_perturbed_test_interpreter_finished(
        PerturbConfig::NONE,
        write_past_holder_then_fail,
        |ctx, entry| {
            let err = ctx
                .build_call(entry)
                .expect("the frame fits")
                .run()
                .err()
                .expect("the pop fails")
                .into_error();
            assert!(
                matches!(
                    err.downcast_ref::<RuntimeError>(),
                    Some(RuntimeError::PopFromEmptyVector)
                ),
                "{err:?}"
            );
        },
    );
    finished.expect("the session finishes");

    let (message, finished) = common::with_perturbed_test_interpreter_finished(
        heap_guard,
        write_past_holder_then_fail,
        invariant_violation_message,
    );
    assert!(message.starts_with(FIRST_GUARD_CHANGED), "{message}");
    let message = unreachable_message(&finished.expect_err("the guard changed"));
    assert!(message.starts_with(FIRST_GUARD_CHANGED), "{message}");
}

/// Without a collection after it, the write past the end of an object is
/// reported when the call ends.
#[test]
fn heap_guard_catches_a_write_past_an_object_when_the_call_ends() {
    let Some(heap_guard) = perturbation("heap-guard") else {
        return;
    };
    let (_, plain_gc_count) = run_built(
        PerturbConfig::NONE,
        |guard| write_past_holder(guard, false),
        8,
    );
    assert_eq!(plain_gc_count, 0);
    common::with_perturbed_test_interpreter_built(
        heap_guard,
        |guard| write_past_holder(guard, false),
        |ctx, entry| {
            let message = invariant_violation_message(ctx, entry);
            assert!(message.starts_with(FIRST_GUARD_CHANGED), "{message}");
            assert_eq!(ctx.gc_count(), 0);
        },
    );
}

#[test]
fn heap_guard_reads_past_an_object_as_poison() {
    let Some(heap_guard) = perturbation("heap-guard") else {
        return;
    };
    let entry = |guard: &ExecutionGuard<'_>| {
        let holder = holder_descriptor(guard);
        #[rustfmt::skip]
        let code = vec![
            MicroOp::HeapNew { dst: FO(8), descriptor_id: holder },
            MicroOp::HeapMoveFrom8 { dst: FO(0), heap_ptr: FO(8), offset: 16 },
            MicroOp::Return,
        ];
        function_with_root_at_8(code, 16, 0)
    };
    let (guarded, _) = run_built(heap_guard, entry, 8);
    assert_poison(&guarded, 0);
}

/// Builds four vectors and pushes onto each in three rounds, collecting after
/// each round. Without perturbation, under `heap-guard` and under
/// `heap=9,gc,heap-guard`, checks the first vector's length, the last element
/// of each vector, and that at least three collections ran.
#[test]
fn heap_guard_keeps_live_data_across_collections() {
    let (Some(heap_guard), Some(gc_heap_guard)) = (
        perturbation("heap-guard"),
        perturbation("heap=9,gc,heap-guard"),
    ) else {
        return;
    };
    let vector_slots = [8u32, 16, 24, 32];
    let mut code = vec![];
    for round in 0..3u64 {
        for slot in vector_slots {
            #[rustfmt::skip]
            code.extend([
                MicroOp::SlotBorrow { dst: FO(40), local: FO(slot) },
                MicroOp::StoreImm8 { dst: FO(56), imm: (u64::from(slot) * 10 + round).to_le_bytes() },
                MicroOp::VecPushBack {
                    vec_ref: FO(40),
                    elem: FO(56),
                    elem_size: 8,
                    descriptor_id: TRIVIAL_DESCRIPTOR_ID,
                },
            ]);
        }
        code.push(MicroOp::ForceGC);
    }
    // Returns the length of the first vector and the last element of each.
    code.push(MicroOp::SlotBorrow {
        dst: FO(40),
        local: FO(8),
    });
    code.push(MicroOp::VecLen {
        dst: FO(0),
        vec_ref: FO(40),
    });
    let mut init = vector_slots
        .map(|slot| MicroOp::VecNew { dst: FO(slot) })
        .to_vec();
    init.extend(code);
    let mut code = init;
    for (index, slot) in vector_slots.into_iter().enumerate() {
        #[rustfmt::skip]
        code.extend([
            MicroOp::SlotBorrow { dst: FO(40), local: FO(slot) },
            MicroOp::StoreImm8 { dst: FO(56), imm: 2u64.to_le_bytes() },
            MicroOp::VecLoadElem {
                dst: FO(64 + 8 * index as u32),
                vec_ref: FO(40),
                idx: FO(56),
                elem_size: 8,
            },
        ]);
    }
    code.push(MicroOp::Return);
    let entry = Function {
        zero_frame: true,
        frame_layout: frame_slots(&vector_slots),
        ..function(code, 96, 0)
    };

    let expected = [82, 162, 242, 322];
    for perturb in [PerturbConfig::NONE, heap_guard, gc_heap_guard] {
        let (bytes, gc_count) = run(&entry, perturb, 96);
        assert_eq!(word_at(&bytes, 0), 3, "{perturb}");
        let last = [64, 72, 80, 88].map(|offset| word_at(&bytes, offset));
        assert_eq!(last, expected, "{perturb}");
        assert!(gc_count >= 3, "{perturb}: {gc_count} collections");
    }
}

/// Measures the guard size for this seed by subtracting the first vector's
/// size (header, length, and four elements) from the distance between two
/// consecutive vector allocations.
fn guard_size(perturb: PerturbConfig) -> usize {
    #[rustfmt::skip]
    let code = vec![
        MicroOp::VecNew { dst: FO(8) },
        MicroOp::SlotBorrow { dst: FO(24), local: FO(8) },
        MicroOp::StoreImm8 { dst: FO(40), imm: 1u64.to_le_bytes() },
        MicroOp::VecPushBack {
            vec_ref: FO(24),
            elem: FO(40),
            elem_size: 8,
            descriptor_id: TRIVIAL_DESCRIPTOR_ID,
        },
        MicroOp::VecNew { dst: FO(16) },
        MicroOp::SlotBorrow { dst: FO(24), local: FO(16) },
        MicroOp::VecPushBack {
            vec_ref: FO(24),
            elem: FO(40),
            elem_size: 8,
            descriptor_id: TRIVIAL_DESCRIPTOR_ID,
        },
        MicroOp::Return,
    ];
    let entry = Function {
        zero_frame: true,
        frame_layout: frame_slots(&[8, 16]),
        ..function(code, 48, 0)
    };
    let (bytes, _) = run(&entry, perturb, 24);
    let first_vector_size = 8 + 8 + 4 * 8;
    (word_at(&bytes, 16) - word_at(&bytes, 8)) as usize - first_vector_size
}

/// Allocation-heavy code: `rounds` times, pushes a value onto one of four
/// live vectors, which grow past several buffers, and builds a one-element
/// vector that the next round drops. Returns the four lengths and last
/// elements.
fn churn(rounds: u64) -> Function {
    let live_slots = [8u32, 16, 24, 32];
    let mut code: Vec<MicroOp> = live_slots
        .map(|slot| MicroOp::VecNew { dst: FO(slot) })
        .to_vec();
    for round in 0..rounds {
        let slot = live_slots[(round % 4) as usize];
        #[rustfmt::skip]
        code.extend([
            MicroOp::StoreImm8 { dst: FO(64), imm: (round * 3 + 1).to_le_bytes() },
            MicroOp::SlotBorrow { dst: FO(48), local: FO(slot) },
            MicroOp::VecPushBack {
                vec_ref: FO(48),
                elem: FO(64),
                elem_size: 8,
                descriptor_id: TRIVIAL_DESCRIPTOR_ID,
            },
            MicroOp::VecNew { dst: FO(40) },
            MicroOp::SlotBorrow { dst: FO(48), local: FO(40) },
            MicroOp::VecPushBack {
                vec_ref: FO(48),
                elem: FO(64),
                elem_size: 8,
                descriptor_id: TRIVIAL_DESCRIPTOR_ID,
            },
        ]);
    }
    for (index, slot) in live_slots.into_iter().enumerate() {
        let result = 72 + 16 * index as u32;
        #[rustfmt::skip]
        code.extend([
            MicroOp::SlotBorrow { dst: FO(48), local: FO(slot) },
            MicroOp::VecLen { dst: FO(result), vec_ref: FO(48) },
            MicroOp::VecPopBack { dst: FO(result + 8), vec_ref: FO(48), elem_size: 8 },
        ]);
    }
    code.push(MicroOp::Return);
    Function {
        zero_frame: true,
        frame_layout: frame_slots(&[8, 16, 24, 32, 40]),
        ..function(code, 136, 0)
    }
}

/// How a sized run ended: its result bytes, or the allocation it ran out of
/// heap at, as the requested size and the location of the failing
/// instruction.
#[derive(Debug, PartialEq, Eq)]
enum SizedOutcome {
    Returned(Vec<u8>),
    OutOfHeap { requested: usize, location: String },
}

/// Runs `entry`, whose results are 64 bytes at offset 72, on a heap of
/// `heap_size` bytes under `perturb`, and returns how the call ended and the
/// number of collections. Fails on any error other than running out of heap.
fn run_sized(entry: &Function, perturb: PerturbConfig, heap_size: usize) -> (SizedOutcome, usize) {
    common::with_perturbed_test_interpreter_sized(entry, perturb, heap_size, |ctx, entry| {
        let outcome = match ctx.build_call(entry).expect("the frame fits").run() {
            Ok(_) => SizedOutcome::Returned(ctx.root_result_bytes_for_test(72, 64).to_vec()),
            Err(err) => {
                let err = err.into_error();
                let Some(RuntimeError::OutOfHeapMemory { requested }) =
                    err.downcast_ref::<RuntimeError>()
                else {
                    panic!("{perturb} on a heap of {heap_size} bytes: {err:?}");
                };
                SizedOutcome::OutOfHeap {
                    requested: *requested,
                    location: format!("{:?}", err.location()),
                }
            },
        };
        (outcome, ctx.gc_count())
    })
}

/// Guard bytes must preserve the collection count, returned bytes, and the
/// size and location of any allocation that exhausts the heap. Compare runs
/// with and without guards for each guard size (8, 16, and 24 bytes), including
/// unaligned heap capacities. Repeat with forced GC enabled in both runs.
#[test]
fn heap_guard_keeps_collections_and_exhaustion_where_they_were() {
    if !PerturbConfig::AVAILABLE {
        return;
    }
    let mut seeds_by_guard_size = std::collections::BTreeMap::new();
    for seed in 0..64u64 {
        let perturb = perturbation(&format!("heap={seed},heap-guard")).expect("debug build");
        seeds_by_guard_size
            .entry(guard_size(perturb))
            .or_insert(seed);
    }
    assert_eq!(seeds_by_guard_size.keys().copied().collect::<Vec<_>>(), [
        8, 16, 24
    ]);

    let entry = churn(80);
    let mut exhausted = false;
    let mut returned_after_collecting = false;
    for heap_size in [300, 777, 1001, 1500, 2049, 4093, 8192] {
        let plain = run_sized(&entry, PerturbConfig::NONE, heap_size);
        let gc = run_sized(&entry, perturbation("gc").expect("debug build"), heap_size);
        match plain.0 {
            SizedOutcome::OutOfHeap { .. } => exhausted = true,
            SizedOutcome::Returned(_) => returned_after_collecting |= plain.1 > 0,
        }
        let mut specs = vec!["heap-guard".to_string()];
        specs.extend(
            seeds_by_guard_size
                .values()
                .map(|seed| format!("heap={seed},heap-dead,heap-guard")),
        );
        for spec in specs {
            let guarded = run_sized(&entry, perturbation(&spec).expect("debug build"), heap_size);
            assert_eq!(guarded, plain, "{spec} on a heap of {heap_size} bytes");
            let guarded_gc = run_sized(
                &entry,
                perturbation(&format!("{spec},gc")).expect("debug build"),
                heap_size,
            );
            assert_eq!(
                guarded_gc.0, gc.0,
                "{spec},gc on a heap of {heap_size} bytes"
            );
            assert_eq!(
                guarded_gc.1, gc.1,
                "{spec},gc on a heap of {heap_size} bytes"
            );
        }
    }
    assert!(exhausted, "some heap size runs out");
    assert!(
        returned_after_collecting,
        "some heap size returns after collecting"
    );
}

/// Leaves the old buffer of a four-element vector of vectors in a frame root
/// after growth, pops every element from the new buffer, then allocates
/// `churn_rounds` more vectors. GC can still reach the inner vectors through
/// the old buffer. `heap-dead` must preserve those pointers so the collection
/// count and outcome match the unperturbed run.
fn stale_root_to_grown_vector_of_vectors(churn_rounds: u64) -> Function {
    let outer = 8u32;
    let inner = 16u32;
    let kept = 24u32;
    let popped = 32u32;
    let scratch = 40u32;
    let value = 64u32;
    let reference = 48u32;
    let push = |vec_slot: u32, elem: u32, descriptor_id| {
        [
            MicroOp::SlotBorrow {
                dst: FO(reference),
                local: FO(vec_slot),
            },
            MicroOp::VecPushBack {
                vec_ref: FO(reference),
                elem: FO(elem),
                elem_size: 8,
                descriptor_id,
            },
        ]
    };
    let mut code = vec![MicroOp::VecNew { dst: FO(outer) }, MicroOp::StoreImm8 {
        dst: FO(value),
        imm: 5u64.to_le_bytes(),
    }];
    for round in 0..5u32 {
        if round == 4 {
            code.push(MicroOp::Move8 {
                dst: FO(kept),
                src: FO(outer),
            });
        }
        code.push(MicroOp::VecNew { dst: FO(inner) });
        for _ in 0..5 {
            code.extend(push(inner, value, TRIVIAL_DESCRIPTOR_ID));
        }
        code.extend(push(outer, inner, POINTER_VEC_DESCRIPTOR_ID));
    }
    for _ in 0..5 {
        code.extend([
            MicroOp::SlotBorrow {
                dst: FO(reference),
                local: FO(outer),
            },
            MicroOp::VecPopBack {
                dst: FO(popped),
                vec_ref: FO(reference),
                elem_size: 8,
            },
        ]);
    }
    for _ in 0..churn_rounds {
        code.push(MicroOp::VecNew { dst: FO(scratch) });
        for _ in 0..5 {
            code.extend(push(scratch, value, TRIVIAL_DESCRIPTOR_ID));
        }
    }
    code.extend([
        MicroOp::SlotBorrow {
            dst: FO(reference),
            local: FO(outer),
        },
        MicroOp::VecLen {
            dst: FO(72),
            vec_ref: FO(reference),
        },
        MicroOp::Return,
    ]);
    Function {
        zero_frame: true,
        frame_layout: frame_slots(&[outer, inner, kept, popped, scratch]),
        ..function(code, 136, 0)
    }
}

/// On small heaps, a stale root to the buffer a vector of vectors grew out
/// of keeps the inner vectors alive under `heap-dead` as without it: the
/// collection count and the outcome are the same.
#[test]
fn heap_dead_keeps_the_pointers_a_stale_root_still_reaches() {
    let Some(heap_dead) = perturbation("heap-dead") else {
        return;
    };
    let entry = stale_root_to_grown_vector_of_vectors(12);
    let mut exhausted = false;
    let mut returned_after_collecting = false;
    for heap_size in (400..1400).step_by(40) {
        let plain = run_sized(&entry, PerturbConfig::NONE, heap_size);
        match plain.0 {
            SizedOutcome::OutOfHeap { .. } => exhausted = true,
            SizedOutcome::Returned(_) => returned_after_collecting |= plain.1 > 0,
        }
        let poisoned = run_sized(&entry, heap_dead, heap_size);
        assert_eq!(poisoned, plain, "heap-dead on a heap of {heap_size} bytes");
    }
    assert!(exhausted, "some heap size runs out");
    assert!(
        returned_after_collecting,
        "some heap size returns after collecting"
    );
}
