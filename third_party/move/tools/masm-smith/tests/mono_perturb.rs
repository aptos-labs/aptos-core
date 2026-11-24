// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Tests how `run_vm_diff` selects perturbations, applies them to source, and compares results.
//! Also checks when a finding from one item replaces a finding from a combined configuration.

#[path = "../fuzz/fuzz_targets/common/mono_perturb.rs"]
mod mono_perturb;

use mono_move_core::{OptPass, PerturbConfig, ResourceLimit};
use mono_perturb::{
    header_without_config_flags, narrow, source_without_config_flags, Arm, Cut, PerturbItem,
    Perturbation, Settings, SingleItems, TaskEnd, MAX_HEAP_SIZE, SMALL_HEAP_SIZES,
};
use std::collections::BTreeSet;

const INPUTS: u64 = 3000;

/// Spec keys that take a seed.
const SEEDED_KEYS: [&str; 3] = ["poison", "layout", "heap"];

fn drawn(runs: usize, perturb: bool) -> Arm {
    Arm::Drawn { runs, perturb }
}

fn spec_of(perturbation: &Perturbation) -> String {
    perturbation.spec().expect("the configuration has a spec")
}

/// The seed of the `key` item of `perturbation`'s spec, if it has one.
fn seed_of(perturbation: &Perturbation, key: &str) -> Option<u64> {
    perturbation.spec()?.split(',').find_map(|item| {
        let value = item.strip_prefix(key)?;
        match value.strip_prefix('=') {
            Some(seed) => Some(seed.parse().expect("a seed is a number")),
            None => value.is_empty().then_some(0),
        }
    })
}

/// Checks that `spec` parses back to a configuration that prints as `spec`.
fn assert_canonical(spec: &str) {
    if !PerturbConfig::AVAILABLE {
        return;
    }
    let config =
        PerturbConfig::parse(spec).unwrap_or_else(|err| panic!("{spec:?} does not parse: {err}"));
    assert_eq!(config.to_string(), spec);
}

#[test]
fn draws_cover_every_kind_pass_seed_and_heap_size() {
    let arm = drawn(1, true);
    let mut labels = BTreeSet::new();
    let mut heap_sizes = BTreeSet::new();
    let mut seeds: [BTreeSet<u64>; 3] = Default::default();
    for hash in 0..INPUTS {
        let perturbations = arm.perturbations(hash);
        assert_eq!(perturbations.len(), 1);
        let perturbation = &perturbations[0];
        assert_eq!(
            arm.perturbations(hash),
            perturbations,
            "same input, same draw"
        );
        labels.insert(perturbation.label());
        heap_sizes.extend(perturbation.heap_size);
        for (key, seen) in SEEDED_KEYS.into_iter().zip(&mut seeds) {
            seen.extend(seed_of(perturbation, key));
        }
        if let Some(spec) = perturbation.spec() {
            assert_canonical(&spec);
        }
    }
    let mut expected: BTreeSet<String> = [
        "small-heap",
        "small-heap,heap-guard",
        "gc",
        "poison",
        "layout",
        "heap",
        "heap,heap-dead",
        "heap,heap-guard",
        "heap,heap-dead,heap-guard",
        "poison,layout,gc,heap,heap-dead,heap-guard",
    ]
    .map(str::to_owned)
    .into();
    expected.extend(OptPass::ALL.map(|pass| format!("skip={pass}")));
    assert_eq!(labels, expected);
    assert_eq!(heap_sizes, BTreeSet::from(SMALL_HEAP_SIZES));
    // Each seeded key is in about two inputs in seven (its own kind and the combination), so in
    // about 850 of `INPUTS`.
    for (key, seen) in SEEDED_KEYS.into_iter().zip(&seeds) {
        assert!(seen.len() > 500, "{} {key} seeds", seen.len());
    }
}

#[test]
fn further_draws_are_distinct_and_keep_the_first() {
    for hash in 0..INPUTS / 10 {
        let one = drawn(1, true).perturbations(hash);
        let four = drawn(4, true).perturbations(hash);
        assert_eq!(four.len(), 4);
        assert_eq!(four[0], one[0]);
        for (index, perturbation) in four.iter().enumerate() {
            assert!(!four[..index].contains(perturbation), "{four:?}");
        }
    }
    assert!(drawn(0, true).perturbations(7).is_empty());
}

#[test]
fn draws_small_heaps_only_without_perturbation() {
    for hash in 0..INPUTS / 10 {
        let all = drawn(SMALL_HEAP_SIZES.len(), false).perturbations(hash);
        assert!(all.iter().all(Perturbation::is_small_heap_only), "{all:?}");
        let sizes: BTreeSet<usize> = all.iter().filter_map(|run| run.heap_size).collect();
        assert_eq!(sizes, BTreeSet::from(SMALL_HEAP_SIZES));
    }
}

#[test]
fn sweep_pairs_seeded_items_with_every_pass() {
    let arm = Arm::Sweep(OptPass::ALL.len());
    for hash in 0..INPUTS / 10 {
        let perturbations = arm.perturbations(hash);
        assert_eq!(
            arm.perturbations(hash),
            perturbations,
            "same input, same sweep"
        );
        let mut passes = BTreeSet::new();
        let mut seeds: [BTreeSet<u64>; 3] = Default::default();
        let mut combinations = BTreeSet::new();
        for (index, perturbation) in perturbations.iter().enumerate() {
            let spec = spec_of(perturbation);
            assert_canonical(&spec);
            assert_eq!(perturbation.heap_size, None);
            for (key, seen) in SEEDED_KEYS.into_iter().zip(&mut seeds) {
                let seed = seed_of(perturbation, key);
                assert!(seed.is_some(), "{spec} has no {key} seed");
                seen.extend(seed);
            }
            let items: Vec<&str> = spec.split(',').collect();
            let pass = items
                .iter()
                .find_map(|item| item.strip_prefix("skip="))
                .expect("every configuration skips");
            assert!(OptPass::from_name(pass).is_some(), "{spec}");
            passes.insert(pass.to_owned());
            // `gc`, `heap-dead` and `heap-guard` follow bits 0, 1 and 2 of the index.
            let unseeded = ["gc", "heap-dead", "heap-guard"].map(|item| items.contains(&item));
            for (bit, present) in unseeded.into_iter().enumerate() {
                assert_eq!(present, (index >> bit) & 1 == 1, "{spec} at {index}");
            }
            combinations.insert(unseeded);
        }
        assert_eq!(passes.len(), OptPass::ALL.len());
        assert_eq!(
            combinations.len(),
            8,
            "every combination of the unseeded items"
        );
        for (key, seen) in SEEDED_KEYS.into_iter().zip(&seeds) {
            assert_eq!(seen.len(), OptPass::ALL.len(), "{key} seeds repeat");
        }
    }
}

#[test]
fn renders_flags_labels_and_settings() {
    let combined = Perturbation::new(Some(512), vec![
        PerturbItem::HeapGuard,
        PerturbItem::Skip(OptPass::RenumberSlots),
        PerturbItem::Heap(9),
        PerturbItem::Gc,
        PerturbItem::HeapDead,
        PerturbItem::Skip(OptPass::DeadInstructions),
        PerturbItem::Layout(7),
        PerturbItem::Poison(3),
    ]);
    let spec = "poison=3,layout=7,gc,skip=dce+renumber,heap=9,heap-dead,heap-guard";
    assert_canonical(spec);
    assert_eq!(combined.spec().as_deref(), Some(spec));
    assert_eq!(combined.run_flags(), [
        ("--heap-size", "512".to_owned()),
        ("--perturb", spec.to_owned())
    ]);
    assert_eq!(
        combined.label(),
        "small-heap,poison,layout,gc,skip=dce+renumber,heap,heap-dead,heap-guard"
    );
    assert_eq!(
        combined.env_setting(),
        format!("MASM_SMITH_DIFF_HEAP_SIZE=512 MASM_SMITH_DIFF_PERTURB={spec}")
    );
    assert_eq!(
        combined.to_string(),
        format!("a 512-byte heap and --perturb {spec}")
    );

    let small_heap = Perturbation::new(Some(64), Vec::new());
    assert_eq!(small_heap.spec(), None);
    assert_eq!(small_heap.run_flags(), [("--heap-size", "64".to_owned())]);
    assert_eq!(small_heap.label(), "small-heap");
    assert_eq!(small_heap.env_setting(), "MASM_SMITH_DIFF_HEAP_SIZE=64");
    assert_eq!(small_heap.to_string(), "a 64-byte heap");

    // Seed 0 prints as the bare item, as `PerturbConfig` prints it.
    let poison = Perturbation::new(None, vec![PerturbItem::Poison(0)]);
    assert_eq!(spec_of(&poison), "poison");
    assert_canonical("poison");
    assert_eq!(poison.run_flags(), [("--perturb", "poison".to_owned())]);
    assert_eq!(poison.env_setting(), "MASM_SMITH_DIFF_PERTURB=poison");
    let heap = Perturbation::new(None, vec![PerturbItem::Heap(0), PerturbItem::Gc]);
    assert_eq!(spec_of(&heap), "gc,heap");
    assert_canonical("gc,heap");
    assert_eq!(heap.label(), "gc,heap");
    for (items, spec) in [
        (vec![PerturbItem::Heap(4)], "heap=4"),
        (
            vec![PerturbItem::Heap(4), PerturbItem::Skip(OptPass::SlotReuse)],
            "skip=slot-reuse,heap=4",
        ),
        (vec![PerturbItem::HeapDead], "heap-dead"),
        (vec![PerturbItem::HeapGuard], "heap-guard"),
        (
            vec![
                PerturbItem::HeapGuard,
                PerturbItem::HeapDead,
                PerturbItem::Heap(4),
            ],
            "heap=4,heap-dead,heap-guard",
        ),
        (
            vec![
                PerturbItem::HeapDead,
                PerturbItem::Skip(OptPass::DeadInstructions),
            ],
            "skip=dce,heap-dead",
        ),
        (
            vec![PerturbItem::HeapGuard, PerturbItem::Gc],
            "gc,heap-guard",
        ),
    ] {
        assert_eq!(spec_of(&Perturbation::new(None, items)), spec);
        assert_canonical(spec);
    }
    // A small heap and guards make one configuration: guards take no capacity.
    let guarded = Perturbation::new(Some(512), vec![PerturbItem::HeapGuard]);
    assert_eq!(guarded.run_flags(), [
        ("--heap-size", "512".to_owned()),
        ("--perturb", "heap-guard".to_owned())
    ]);
    assert_eq!(guarded.label(), "small-heap,heap-guard");
    assert_eq!(
        guarded.env_setting(),
        "MASM_SMITH_DIFF_HEAP_SIZE=512 MASM_SMITH_DIFF_PERTURB=heap-guard"
    );
}

#[test]
fn labels_name_the_kind_without_seeds() {
    let label = |items| Perturbation::new(None, items).label();
    assert_eq!(
        label(vec![
            PerturbItem::Poison(1),
            PerturbItem::Layout(2),
            PerturbItem::Gc
        ]),
        label(vec![
            PerturbItem::Gc,
            PerturbItem::Layout(99),
            PerturbItem::Poison(98)
        ])
    );
    assert_eq!(label(vec![PerturbItem::Layout(5)]), "layout");
    assert_eq!(
        label(vec![PerturbItem::Heap(5)]),
        label(vec![PerturbItem::Heap(0)])
    );
    assert_eq!(label(vec![PerturbItem::Heap(5)]), "heap");
    assert_eq!(
        label(vec![
            PerturbItem::HeapGuard,
            PerturbItem::Heap(5),
            PerturbItem::HeapDead
        ]),
        "heap,heap-dead,heap-guard"
    );
    assert_eq!(
        label(vec![PerturbItem::Skip(OptPass::FuseImmediate)]),
        "skip=fuse-imm"
    );
    assert_eq!(
        Perturbation::new(Some(96), Vec::new()).label(),
        Perturbation::new(Some(16384), Vec::new()).label()
    );
}

#[test]
fn splits_into_single_items() {
    let combined = Perturbation::new(Some(512), vec![
        PerturbItem::Poison(3),
        PerturbItem::Layout(7),
        PerturbItem::Gc,
        PerturbItem::Skip(OptPass::DeadInstructions),
        PerturbItem::Skip(OptPass::RenumberSlots),
        PerturbItem::Heap(9),
        PerturbItem::HeapDead,
        PerturbItem::HeapGuard,
    ]);
    assert_eq!(combined.item_count(), 9);
    let singles: Vec<String> = combined
        .single_items()
        .iter()
        .map(|single| {
            assert_eq!(single.item_count(), 1);
            single.env_setting()
        })
        .collect();
    assert_eq!(singles, [
        "MASM_SMITH_DIFF_HEAP_SIZE=512",
        "MASM_SMITH_DIFF_PERTURB=poison=3",
        "MASM_SMITH_DIFF_PERTURB=layout=7",
        "MASM_SMITH_DIFF_PERTURB=gc",
        "MASM_SMITH_DIFF_PERTURB=skip=dce",
        "MASM_SMITH_DIFF_PERTURB=skip=renumber",
        "MASM_SMITH_DIFF_PERTURB=heap=9",
        // Alone, `heap-dead` and `heap-guard` use seed 0, not the seed of `heap`.
        "MASM_SMITH_DIFF_PERTURB=heap-dead",
        "MASM_SMITH_DIFF_PERTURB=heap-guard",
    ]);
    let single = Perturbation::new(None, vec![PerturbItem::Gc]);
    assert_eq!(single.single_items(), std::slice::from_ref(&single));
}

#[test]
fn strips_configuration_flags_from_headers() {
    let base = "task 2 lines 7-7:  run 0x42::m::f --args 1 2";
    for header in [
        format!("{base} --heap-size 512"),
        format!("{base} --perturb poison=3,layout=7,gc"),
        format!("{base} --heap-size 512 --perturb skip=dce+renumber"),
        format!("{base} --perturb gc --heap-size 64"),
        format!("{base} --heap-size=512 --perturb=gc"),
    ] {
        assert_eq!(header_without_config_flags(&header), base, "{header}");
    }
    assert_eq!(
        header_without_config_flags("task 1 lines 3-3:  run --perturb gc 0x42::m::f"),
        "task 1 lines 3-3:  run 0x42::m::f"
    );
    assert_eq!(
        header_without_config_flags(
            "task 1 lines 3-3:  run --heap-size 256 --perturb gc --verbose -- 0x42::m::f"
        ),
        "task 1 lines 3-3:  run --verbose -- 0x42::m::f"
    );
    assert_eq!(header_without_config_flags(base), base);
}

/// Returns the one-based line numbers of non-blank `//#` commands. The runner uses these
/// commands to determine each task's source range.
fn command_lines(text: &str) -> Vec<usize> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| {
            line.trim_start()
                .strip_prefix("//#")
                .is_some_and(|command| !command.trim().is_empty())
        })
        .map(|(index, _)| index + 1)
        .collect()
}

/// Each case checks the stripped source and the source with `{flags}` reapplied. Stripping
/// must be idempotent, and applying flags must preserve non-blank command line numbers.
#[test]
fn strips_source_configuration_flags_and_applies_drawn_ones() {
    let cases = [
        // A flag at the end, in the middle, both, in the `=` form, and with CRLF line endings.
        (
            "//# run 0x42::m::f --args 1 --perturb gc\n",
            "//# run 0x42::m::f --args 1\n",
            "//# run{flags} 0x42::m::f --args 1\n",
        ),
        (
            "//# run 0x42::m::f --heap-size 512 --args 2\n",
            "//# run 0x42::m::f --args 2\n",
            "//# run{flags} 0x42::m::f --args 2\n",
        ),
        (
            "//# run --perturb poison=3 0x42::m::f --heap-size 64 --args 3\r\n",
            "//# run 0x42::m::f --args 3\r\n",
            "//# run{flags} 0x42::m::f --args 3\r\n",
        ),
        (
            "//# run 0x42::m::f --heap-size=96 --perturb=gc,layout=7\n",
            "//# run 0x42::m::f\n",
            "//# run{flags} 0x42::m::f\n",
        ),
        // Runs ending in `--signers` or `--type-args`, and one with no space after `//#` and no
        // line ending.
        (
            "//# run 0x42::m::f --signers 0x1 0x2\n",
            "//# run 0x42::m::f --signers 0x1 0x2\n",
            "//# run{flags} 0x42::m::f --signers 0x1 0x2\n",
        ),
        (
            "//# run 0x42::m::g --heap-size 64 --type-args u64 bool\n",
            "//# run 0x42::m::g --type-args u64 bool\n",
            "//# run{flags} 0x42::m::g --type-args u64 bool\n",
        ),
        (
            "//#run 0x42::m::g",
            "//#run 0x42::m::g",
            "//#run{flags} 0x42::m::g",
        ),
        // The drawn flags go before a `--` terminator, after which nothing is an option.
        (
            "//# run --verbose --heap-size 64 -- 0x42::m::f\n",
            "//# run --verbose -- 0x42::m::f\n",
            "//# run{flags} --verbose -- 0x42::m::f\n",
        ),
        // A script run: the script's text, comments included, is kept.
        (
            "//# run --signers 0x1 --perturb gc\nscript\n// --heap-size 64\nfun main(s: signer)\n",
            "//# run --signers 0x1\nscript\n// --heap-size 64\nfun main(s: signer)\n",
            "//# run{flags} --signers 0x1\nscript\n// --heap-size 64\nfun main(s: signer)\n",
        ),
        // A flag's value on the next line of the directive.
        (
            "//# run 0x42::m::f --perturb\n//#     skip=dce --args 4\n",
            "//# run 0x42::m::f\n//# --args 4\n",
            "//# run{flags} 0x42::m::f\n//# --args 4\n",
        ),
        // A line with only configuration flags becomes blank, which the runner skips, and gains
        // no drawn flags.
        (
            "//# run 0x42::m::f\n//# --heap-size 512\n",
            "//# run 0x42::m::f\n//#\n",
            "//# run{flags} 0x42::m::f\n//#\n",
        ),
        // A blank `//#` line before the run line stays in the directive.
        (
            "//#\n//#  \n//# run 0x42::m::f --heap-size=64\n",
            "//#\n//#  \n//# run 0x42::m::f\n",
            "//#\n//#  \n//# run{flags} 0x42::m::f\n",
        ),
        // Non-run directives and comments are kept, even with a `run` line inside a directive
        // that starts otherwise, or a directive split off by a whitespace-only line.
        (
            "//# publish --perturb gc\nmodule 0x42::m\n// --heap-size 64 in a comment\n",
            "//# publish --perturb gc\nmodule 0x42::m\n// --heap-size 64 in a comment\n",
            "//# publish --perturb gc\nmodule 0x42::m\n// --heap-size 64 in a comment\n",
        ),
        (
            "//# publish\n//# run 0x42::m::f --heap-size 64\n",
            "//# publish\n//# run 0x42::m::f --heap-size 64\n",
            "//# publish\n//# run 0x42::m::f --heap-size 64\n",
        ),
        (
            "//# run 0x42::m::f\n  \n//# --heap-size 64\n",
            "//# run 0x42::m::f\n  \n//# --heap-size 64\n",
            "//# run{flags} 0x42::m::f\n  \n//# --heap-size 64\n",
        ),
    ];
    let perturbation = Perturbation::new(Some(256), vec![PerturbItem::Gc]);
    for (source, stripped, applied) in cases {
        let applied = applied.replace("{flags}", " --heap-size 256 --perturb gc");
        assert_eq!(source_without_config_flags(source), stripped, "{source:?}");
        assert_eq!(
            source_without_config_flags(stripped),
            stripped,
            "{stripped:?}"
        );
        assert_eq!(perturbation.apply(stripped), applied, "{stripped:?}");
        assert_eq!(
            command_lines(&applied),
            command_lines(stripped),
            "{applied:?}"
        );
    }
    assert_eq!(
        Perturbation::new(None, vec![PerturbItem::Layout(7)]).apply("//# run 0x42::m::f\n"),
        "//# run --perturb layout=7 0x42::m::f\n"
    );
}

#[test]
fn cuts_only_differences_the_configuration_makes_expected() {
    let stack = TaskEnd::Status("CALL_STACK_OVERFLOW");
    let operand_stack = TaskEnd::Status("EXECUTION_STACK_OVERFLOW");
    let heap = TaskEnd::Status("MEMORY_LIMIT_EXCEEDED");
    let aborted = TaskEnd::Status("ABORTED");
    let gap = TaskEnd::Gap("unsupported by MonoVM: not all types are concrete");
    let other_gap = TaskEnd::Gap("unsupported by MonoVM: reference parameters");
    let ok = TaskEnd::Ok;

    let small_heap = Perturbation::new(Some(256), Vec::new());
    let poison = Perturbation::new(None, vec![PerturbItem::Poison(1)]);
    let gc = Perturbation::new(None, vec![PerturbItem::Gc]);
    let layout = Perturbation::new(None, vec![PerturbItem::Layout(1)]);
    let skip = Perturbation::new(None, vec![PerturbItem::Skip(OptPass::SlotReuse)]);
    let heap_poison = Perturbation::new(None, vec![PerturbItem::Heap(1)]);
    let heap_dead = Perturbation::new(None, vec![PerturbItem::HeapDead]);
    let heap_guard = Perturbation::new(None, vec![PerturbItem::HeapGuard]);
    let guarded_small_heap = Perturbation::new(Some(256), vec![PerturbItem::HeapGuard]);
    let combination = Perturbation::new(None, vec![
        PerturbItem::Poison(1),
        PerturbItem::Layout(2),
        PerturbItem::Gc,
        PerturbItem::Heap(3),
        PerturbItem::HeapDead,
        PerturbItem::HeapGuard,
    ]);
    let skip_with_others = Perturbation::new(Some(256), vec![
        PerturbItem::Poison(1),
        PerturbItem::Skip(OptPass::RenumberSlots),
    ]);

    let kind = |perturbation: &Perturbation, base, perturbed| {
        perturbation.cut(base, perturbed).map(|cut: Cut| cut.kind)
    };
    let cases = [
        // A feature gap only the perturbed run reports, only where a pass is skipped.
        (&skip, ok, gap, Some("unsupported")),
        (&skip, other_gap, gap, Some("unsupported")),
        (&skip_with_others, aborted, gap, Some("unsupported")),
        (&skip, gap, gap, None),
        (&skip, gap, ok, None),
        (&poison, aborted, gap, None),
        (&layout, ok, gap, None),
        (&gc, ok, gap, None),
        (&heap_poison, ok, gap, None),
        (&heap_dead, ok, gap, None),
        (&heap_guard, ok, gap, None),
        (&small_heap, ok, gap, None),
        (&small_heap, other_gap, gap, None),
        (&guarded_small_heap, ok, gap, None),
        (&combination, ok, gap, None),
        // Stack overflow only where frames change size, on either side.
        (&layout, ok, stack, Some("stack overflow")),
        (&layout, stack, ok, Some("stack overflow")),
        (&layout, operand_stack, stack, Some("stack overflow")),
        (&skip, aborted, stack, Some("stack overflow")),
        (&combination, ok, stack, Some("stack overflow")),
        (&layout, stack, stack, None),
        (&poison, ok, stack, None),
        (&gc, stack, ok, None),
        (&heap_poison, ok, stack, None),
        (&heap_dead, stack, ok, None),
        (&heap_guard, ok, stack, None),
        (&small_heap, ok, stack, None),
        (&guarded_small_heap, ok, stack, None),
        // Heap exhaustion where capacity or use changes.
        (&small_heap, ok, heap, Some("heap exhausted")),
        (&small_heap, heap, ok, None),
        (&skip, ok, heap, Some("heap exhausted")),
        (&skip, heap, aborted, Some("heap exhausted")),
        (&small_heap, heap, heap, None),
        (&gc, ok, heap, None),
        (&poison, heap, ok, None),
        (&layout, ok, heap, None),
        (&heap_poison, ok, heap, None),
        (&heap_poison, heap, ok, None),
        (&heap_dead, ok, heap, None),
        (&heap_guard, ok, heap, None),
        (&heap_guard, heap, ok, None),
        (&guarded_small_heap, ok, heap, Some("heap exhausted")),
        (&guarded_small_heap, heap, ok, None),
        (&combination, ok, heap, None),
        // Anything else is compared.
        (&skip, ok, aborted, None),
        (&combination, ok, TaskEnd::Error, None),
    ];
    for (perturbation, base, perturbed, expected) in cases {
        assert_eq!(
            kind(perturbation, base, perturbed),
            expected,
            "{} with {base} vs {perturbed}",
            perturbation.label()
        );
    }
    assert_eq!(
        layout.cut(ok, stack),
        Some(Cut {
            kind: "stack overflow",
            reason: "ok vs CALL_STACK_OVERFLOW".to_owned(),
        })
    );
    assert_eq!(
        skip.cut(ok, gap),
        Some(Cut {
            kind: "unsupported",
            reason: "unsupported by MonoVM: not all types are concrete".to_owned(),
        })
    );
}

#[test]
fn narrows_to_a_single_item_only_at_the_same_task() {
    let mut consumed = Vec::new();
    let result = narrow(
        3,
        [("poison", None), ("layout", Some(3)), ("gc", Some(3))]
            .into_iter()
            .inspect(|(item, _)| consumed.push(*item)),
    );
    assert_eq!(result, SingleItems::Reproduce("layout"));
    assert_eq!(consumed, ["poison", "layout"], "stops at the first match");
    assert_eq!(
        narrow(3, [("poison", Some(1)), ("layout", None), ("gc", Some(3))]),
        SingleItems::Reproduce("gc")
    );
    assert_eq!(
        narrow(3, [("poison", None), ("layout", Some(5)), ("gc", Some(1))]),
        SingleItems::FindOther("layout")
    );
    assert_eq!(
        narrow(3, [("poison", None), ("layout", None)]),
        SingleItems::FindNone
    );
    assert_eq!(narrow::<&str>(3, []), SingleItems::FindNone);
}

#[test]
fn cuts_match_the_limits_each_item_changes() {
    if !PerturbConfig::AVAILABLE {
        return;
    }
    let items = [
        PerturbItem::Poison(1),
        PerturbItem::Layout(1),
        PerturbItem::Gc,
        PerturbItem::Heap(1),
        PerturbItem::HeapDead,
        PerturbItem::HeapGuard,
    ]
    .into_iter()
    .chain(OptPass::ALL.map(PerturbItem::Skip));
    for item in items {
        let perturbation = Perturbation::new(None, vec![item]);
        let spec = spec_of(&perturbation);
        let config = PerturbConfig::parse(&spec)
            .unwrap_or_else(|err| panic!("{spec:?} does not parse: {err}"));
        for (limit, status, kind) in [
            (
                ResourceLimit::Stack,
                "CALL_STACK_OVERFLOW",
                "stack overflow",
            ),
            (
                ResourceLimit::Heap,
                "MEMORY_LIMIT_EXCEEDED",
                "heap exhausted",
            ),
        ] {
            assert_eq!(
                perturbation
                    .cut(TaskEnd::Ok, TaskEnd::Status(status))
                    .map(|cut| cut.kind),
                limit.changed_by(config).then_some(kind),
                "{spec} with ok vs {status}"
            );
        }
    }
}

#[test]
fn settings_select_the_arm() {
    let select = |settings: &Settings| Arm::from_settings(settings, || None);
    let refused = |settings: &Settings, cannot_perturb: Option<&str>| {
        Arm::from_settings(settings, || cannot_perturb.map(str::to_owned))
            .expect_err("the settings are refused")
    };
    let heap_size = Settings {
        heap_size: Some(512),
        ..Settings::default()
    };

    assert_eq!(select(&Settings::default()), Ok((drawn(1, true), None)));
    let runs = Settings {
        runs: Some(3),
        ..Settings::default()
    };
    assert_eq!(select(&runs), Ok((drawn(3, true), None)));
    assert_eq!(
        select(&heap_size),
        Ok((Arm::Fixed(Perturbation::new(Some(512), Vec::new())), None))
    );
    assert_eq!(
        select(&Settings {
            sweep: Some(8),
            ..Settings::default()
        }),
        Ok((Arm::Sweep(8), None))
    );

    let reason = "this binary cannot perturb";
    let (arm, note) = Arm::from_settings(&runs, || Some(reason.to_owned()))
        .expect("small heaps need no perturbation");
    assert_eq!(arm, drawn(3, false));
    let note = note.expect("the fallback is announced");
    assert!(note.starts_with(reason), "{note}");
    assert!(note.contains("small-heap configurations only"), "{note}");
    assert_eq!(
        Arm::from_settings(&heap_size, || Some(reason.to_owned())),
        Ok((Arm::Fixed(Perturbation::new(Some(512), Vec::new())), None))
    );

    let mono_perturb = Settings {
        mono_perturb: Some("gc".to_owned()),
        ..Settings::default()
    };
    let message = Arm::from_settings(&mono_perturb, || panic!("not asked once refused"))
        .expect_err("MONO_PERTURB is refused");
    assert!(message.contains("MONO_PERTURB=\"gc\""), "{message}");

    let sweep_with = |settings: Settings| Settings {
        sweep: Some(8),
        ..settings
    };
    for (settings, unset) in [
        (sweep_with(heap_size.clone()), "MASM_SMITH_DIFF_HEAP_SIZE"),
        (
            sweep_with(Settings {
                perturb: Some("gc".to_owned()),
                ..Settings::default()
            }),
            "MASM_SMITH_DIFF_PERTURB",
        ),
        (sweep_with(runs.clone()), "MASM_SMITH_DIFF_PERTURB_RUNS"),
    ] {
        let message = refused(&settings, None);
        assert!(
            message.contains(&format!("{unset} must be unset")),
            "{message}"
        );
    }
    let message = refused(&sweep_with(Settings::default()), Some(reason));
    assert!(
        message.starts_with("MASM_SMITH_DIFF_SWEEP needs"),
        "{message}"
    );
    assert!(message.ends_with(reason), "{message}");

    let perturb = |spec: &str| Settings {
        perturb: Some(spec.to_owned()),
        ..Settings::default()
    };
    let message = refused(&perturb("gc"), Some(reason));
    assert!(
        message.starts_with("MASM_SMITH_DIFF_PERTURB needs"),
        "{message}"
    );
    let message = refused(
        &Settings {
            runs: Some(2),
            ..heap_size.clone()
        },
        None,
    );
    assert!(message.contains("cannot be combined"), "{message}");
    // A configured heap may be as large as the normal run's, not larger.
    let largest = Settings {
        heap_size: Some(MAX_HEAP_SIZE),
        ..Settings::default()
    };
    assert_eq!(
        select(&largest),
        Ok((
            Arm::Fixed(Perturbation::new(Some(MAX_HEAP_SIZE), Vec::new())),
            None
        ))
    );
    let message = refused(
        &Settings {
            heap_size: Some(MAX_HEAP_SIZE + 1),
            ..Settings::default()
        },
        None,
    );
    assert!(
        message.contains("exceeds MonoMove's default heap"),
        "{message}"
    );
    let message = refused(
        &Settings {
            runs: Some(SMALL_HEAP_SIZES.len() + 1),
            ..Settings::default()
        },
        Some(reason),
    );
    assert!(
        message.contains("distinct small-heap configurations"),
        "{message}"
    );

    if !PerturbConfig::AVAILABLE {
        return;
    }
    assert_eq!(
        select(&perturb("skip=renumber+dce, gc,poison=4")),
        Ok((
            Arm::Fixed(Perturbation::new(None, vec![
                PerturbItem::Poison(4),
                PerturbItem::Gc,
                PerturbItem::Skip(OptPass::DeadInstructions),
                PerturbItem::Skip(OptPass::RenumberSlots),
            ])),
            None
        ))
    );
    for (spec, items) in [
        ("heap", vec![PerturbItem::Heap(0)]),
        ("heap=3", vec![PerturbItem::Heap(3)]),
        ("heap,gc", vec![PerturbItem::Gc, PerturbItem::Heap(0)]),
        ("poison=5,layout=6,gc,heap=7", vec![
            PerturbItem::Poison(5),
            PerturbItem::Layout(6),
            PerturbItem::Gc,
            PerturbItem::Heap(7),
        ]),
        ("heap-dead", vec![PerturbItem::HeapDead]),
        ("heap-guard,gc", vec![
            PerturbItem::Gc,
            PerturbItem::HeapGuard,
        ]),
        ("heap=3,heap-dead,heap-guard", vec![
            PerturbItem::Heap(3),
            PerturbItem::HeapDead,
            PerturbItem::HeapGuard,
        ]),
    ] {
        assert_eq!(
            select(&perturb(spec)),
            Ok((Arm::Fixed(Perturbation::new(None, items)), None)),
            "{spec}"
        );
    }
    assert_eq!(
        select(&Settings {
            heap_size: Some(96),
            runs: Some(1),
            ..perturb("layout=9")
        }),
        Ok((
            Arm::Fixed(Perturbation::new(Some(96), vec![PerturbItem::Layout(9)])),
            None
        ))
    );
    assert_eq!(
        select(&Settings {
            heap_size: Some(512),
            ..perturb("heap-guard")
        }),
        Ok((
            Arm::Fixed(Perturbation::new(Some(512), vec![PerturbItem::HeapGuard])),
            None
        ))
    );
    let message = refused(&perturb("bogus"), None);
    assert!(
        message.starts_with("MASM_SMITH_DIFF_PERTURB=\"bogus\": "),
        "{message}"
    );
    let message = refused(&perturb(""), None);
    assert!(message.contains("turns no perturbation on"), "{message}");
}
