// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Patterns used to poison frames (`poison`), heap data (`heap`, `heap-dead`),
//! evacuated space (`gc`), and guards after heap objects (`heap-guard`).
//!
//! Frame and heap fills use eight-byte words relative to the frame pointer or
//! object payload. Word `k` uses output `k` of `PerturbRng::new(seed, stream)`,
//! counting from zero, with its high 16 bits replaced by [`POISON_MARK`]. No
//! user-space address on x86-64 or arm64 has those top bits, so a word with the
//! mark is never a real heap pointer. [`is_poison`] tests that mark before the
//! collector follows a frame root.

use mono_move_core::{FrameOffset, PerturbConfig, PerturbRng};
use std::mem::MaybeUninit;

/// The top 16 bits of every poison word.
const POISON_MARK: u64 = 0xA5A5;
const MARK_SHIFT: u32 = 48;
const WORD_SIZE: usize = 8;

/// Guard size and contents use fixed streams at the top of the `u64` range.
/// Frame and heap fills number their streams from zero.
const GUARD_SIZE_STREAM: u64 = u64::MAX;
const GUARD_WORDS_STREAM: u64 = u64::MAX - 1;
const MAX_GUARD_SIZE: usize = 3 * WORD_SIZE;

/// Byte used to scrub evacuated space under `gc`. Eight repeated bytes form
/// a word that [`is_poison`] recognizes if a stale pointer reads it.
pub(crate) const SCRUB_BYTE: u8 = 0xA5;

/// Whether `word` carries the poison mark.
#[inline(always)]
pub(crate) fn is_poison(word: u64) -> bool {
    word >> MARK_SHIFT == POISON_MARK
}

/// Whether the collector checks frame roots for the poison mark: true under
/// every perturbation that can leave the mark in a root. A new perturbation
/// that writes poison must turn the check on here.
#[inline(always)]
pub(crate) fn checks_roots(perturb: PerturbConfig) -> bool {
    perturb.poison_seed().is_some()
        || perturb.gc_before_alloc()
        || perturb.heap_seed().is_some()
        || perturb.heap_dead()
        || perturb.heap_guard()
}

/// Guard pattern shared by every object in a guarded heap. The `heap` seed
/// (zero if absent) determines both the length (8, 16, or 24 bytes) and the
/// contents, so a heap walk can check each guard against the same bytes.
/// The default guard is empty.
#[derive(Clone, Copy, Default)]
pub(crate) struct HeapGuard {
    bytes: [u8; MAX_GUARD_SIZE],
    size: usize,
}

impl HeapGuard {
    /// The guard of the heaps that run under `perturb`.
    #[cold]
    #[inline(never)]
    pub(crate) fn new(perturb: PerturbConfig) -> Self {
        let seed = perturb.heap_seed().unwrap_or(0);
        // `below(3)` is at most 2, so the size is at most `MAX_GUARD_SIZE`.
        let size = WORD_SIZE * (1 + PerturbRng::new(seed, GUARD_SIZE_STREAM).below(3) as usize);
        let mut words = [MaybeUninit::new(0); MAX_GUARD_SIZE];
        fill(&mut words, 0, seed, GUARD_WORDS_STREAM);
        // SAFETY: `fill` wrote every byte.
        let bytes = words.map(|byte| unsafe { byte.assume_init() });
        Self { bytes, size }
    }

    /// The guard's size in bytes: a multiple of the word size, so the object
    /// after a guard stays aligned.
    pub(crate) fn size(&self) -> usize {
        self.size
    }

    /// The guard's bytes.
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes[..self.size]
    }

    /// Writes the guard at `at` and returns the address just past it.
    ///
    /// # Safety
    ///
    /// `[at, at + self.size())` must be writable memory that no reference
    /// borrows.
    pub(crate) unsafe fn write(&self, at: *mut u8) -> *mut u8 {
        // SAFETY: forwarded from this function's contract. The guard's bytes
        // are a separate array, so the copy does not overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(self.bytes.as_ptr(), at, self.size);
            at.add(self.size)
        }
    }
}

/// Fills `bytes` from offset `start` in the little-endian word stream for
/// `seed` and `stream`. A partial fill writes the same bytes at those
/// offsets as a fill starting at zero.
fn fill(bytes: &mut [MaybeUninit<u8>], start: usize, seed: u64, stream: u64) {
    let mut rng = PerturbRng::new(seed, stream);
    rng.skip((start / WORD_SIZE) as u64);
    let mut phase = start % WORD_SIZE;
    let mut rest = bytes;
    while !rest.is_empty() {
        let word = (POISON_MARK << MARK_SHIFT) | (rng.next_u64() & ((1 << MARK_SHIFT) - 1));
        // `phase < WORD_SIZE`, so the count is at least 1 and the word has
        // that many bytes from `phase` on.
        let count = (WORD_SIZE - phase).min(rest.len());
        let (head, tail) = rest.split_at_mut(count);
        for (dst, src) in head.iter_mut().zip(&word.to_le_bytes()[phase..]) {
            dst.write(*src);
        }
        rest = tail;
        phase = 0;
    }
}

/// Fills offsets `[start, end)` from `base` with the pattern of `seed` and
/// `stream`, on the grid of `base`. Does nothing when `start >= end`.
///
/// # Safety
///
/// `[base + start, base + end)` must be writable memory in the allocation
/// `base` points into, and no reference may borrow it.
pub(crate) unsafe fn fill_range(base: *mut u8, start: usize, end: usize, seed: u64, stream: u64) {
    if start >= end {
        return;
    }
    // SAFETY: `start < end` (checked above). The range is writable memory in
    // the allocation of `base` that no reference borrows (this function's
    // contract). Only `fill` uses the slice, which does not outlive this call,
    // so nothing else reads or writes the bytes while it lives.
    let bytes = unsafe { range_bytes(base, start, end) };
    fill(bytes, start, seed, stream);
}

/// Fills frame offsets `[start, end)` of the frame at `fp` with the pattern of
/// `seed` and `stream`, then writes null to each slot of `pointer_slots` that
/// lies wholly in that range. The GC reads those slots as pointers: it skips
/// null and rejects poison. Does nothing when `start >= end`.
///
/// # Safety
///
/// `[fp + start, fp + end)` must be writable stack memory that no reference
/// borrows.
pub(crate) unsafe fn poison_frame(
    fp: *mut u8,
    start: usize,
    end: usize,
    pointer_slots: &[FrameOffset],
    seed: u64,
    stream: u64,
) {
    // SAFETY: forwarded from this function's contract.
    unsafe {
        fill_range(fp, start, end, seed, stream);
        null_slots(fp, start, end, pointer_slots);
    }
}

/// Clears pointer slots wholly inside `[start, end)`, measured from `fp`.
/// Slots crossing either boundary retain all their bytes. The specializer's
/// layouts place no such slots across these boundaries.
///
/// # Safety
///
/// As for [`poison_frame`].
pub(crate) unsafe fn null_slots(
    fp: *mut u8,
    start: usize,
    end: usize,
    pointer_slots: &[FrameOffset],
) {
    if start >= end {
        return;
    }
    // SAFETY: `start < end` (checked above). The range is writable stack
    // memory that no reference borrows (this function's contract). Only
    // `null_slots_in` uses the slice, which does not outlive this call, so
    // nothing else reads or writes the bytes while it lives.
    let bytes = unsafe { range_bytes(fp, start, end) };
    null_slots_in(bytes, start, pointer_slots);
}

/// The bytes at offsets `[start, end)` from `base`.
///
/// # Safety
///
/// `start` must be less than `end`. The range must meet the conditions of
/// [`fill_range`], and nothing else may read or write the bytes while the
/// result lives.
unsafe fn range_bytes<'a>(base: *mut u8, start: usize, end: usize) -> &'a mut [MaybeUninit<u8>] {
    // SAFETY: `start < end`, so the length does not wrap. The range is
    // writable, and nothing else reads or writes it while the slice lives (the
    // caller's contract). `MaybeUninit` accepts whatever the bytes hold.
    unsafe { std::slice::from_raw_parts_mut(base.add(start) as *mut MaybeUninit<u8>, end - start) }
}

/// Zeroes complete pointer slots in the frame range starting at `start` and
/// covered by `bytes`. Byte writes also support unaligned slots.
fn null_slots_in(bytes: &mut [MaybeUninit<u8>], start: usize, pointer_slots: &[FrameOffset]) {
    for slot in pointer_slots {
        let Some(index) = usize::from(*slot).checked_sub(start) else {
            continue;
        };
        let Some(slot_end) = index.checked_add(WORD_SIZE) else {
            continue;
        };
        if let Some(slot_bytes) = bytes.get_mut(index..slot_end) {
            slot_bytes.fill(MaybeUninit::new(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNTOUCHED: u8 = 0x11;

    /// A buffer of `len` bytes, all [`UNTOUCHED`] except `[start, end)`, which
    /// is filled with the pattern of `seed` and `stream`.
    fn filled(len: usize, start: usize, end: usize, seed: u64, stream: u64) -> Vec<u8> {
        let mut bytes = vec![MaybeUninit::new(UNTOUCHED); len];
        fill(&mut bytes[start..end], start, seed, stream);
        bytes
            .into_iter()
            // SAFETY: every byte was initialized above.
            .map(|byte| unsafe { byte.assume_init() })
            .collect()
    }

    fn words(bytes: &[u8]) -> Vec<u64> {
        bytes
            .chunks_exact(WORD_SIZE)
            .map(|chunk| u64::from_le_bytes(chunk.try_into().expect("an 8-byte chunk")))
            .collect()
    }

    #[test]
    fn every_full_word_carries_the_mark() {
        for (seed, stream) in [(0, 0), (7, 3), (u64::MAX, u64::MAX)] {
            let bytes = filled(256, 0, 256, seed, stream);
            for word in words(&bytes) {
                assert!(is_poison(word), "{word:#018x} lacks the mark");
            }
        }
    }

    #[test]
    fn words_are_the_generator_values_under_the_mark() {
        let bytes = filled(64, 0, 64, 9, 4);
        let mut rng = PerturbRng::new(9, 4);
        for word in words(&bytes) {
            assert_eq!(word << 16, rng.next_u64() << 16);
        }
    }

    #[test]
    fn is_deterministic_for_a_seed_and_stream() {
        assert_eq!(filled(96, 5, 91, 3, 8), filled(96, 5, 91, 3, 8));
    }

    #[test]
    fn different_streams_and_seeds_differ() {
        let base = filled(64, 0, 64, 3, 8);
        assert_ne!(filled(64, 0, 64, 3, 9), base);
        assert_ne!(filled(64, 0, 64, 4, 8), base);
    }

    #[test]
    fn low_bits_vary_between_words() {
        let words = words(&filled(64, 0, 64, 0, 0));
        for (index, word) in words.iter().enumerate() {
            assert!(
                !words[..index].contains(word),
                "{word:#018x} repeats in one fill"
            );
        }
    }

    #[test]
    fn ragged_edges_follow_the_grid_and_stay_in_range() {
        let full = filled(64, 0, 64, 5, 2);
        for (start, end) in [(3, 29), (8, 16), (13, 14), (1, 63), (7, 9), (0, 5)] {
            let partial = filled(64, start, end, 5, 2);
            assert_eq!(partial[start..end], full[start..end], "[{start}, {end})");
            assert!(
                partial[..start]
                    .iter()
                    .chain(&partial[end..])
                    .all(|byte| *byte == UNTOUCHED),
                "[{start}, {end}) writes outside its range"
            );
        }
    }

    #[test]
    fn poison_frame_nulls_the_pointer_slots_in_range() {
        let mut frame = [UNTOUCHED; 64];
        let fp = frame.as_mut_ptr();
        // Nulled: 16, and 41, which is not 8-byte aligned. Not nulled: 0
        // (before the first range), 56 (past the second) and 24 (straddles 30,
        // the end of the first).
        let slots = [0, 16, 24, 41, 56].map(FrameOffset);
        // SAFETY: both ranges lie in `frame`, which nothing else borrows.
        unsafe {
            poison_frame(fp, 12, 30, &slots, 1, 1);
            poison_frame(fp, 36, 52, &slots, 1, 2);
        }
        assert_eq!(frame[16..24], [0; 8]);
        assert_eq!(frame[41..49], [0; 8]);
        assert_eq!(frame[..12], [UNTOUCHED; 12]);
        assert_eq!(frame[30..36], [UNTOUCHED; 6]);
        assert_eq!(frame[52..], [UNTOUCHED; 12]);
        assert_eq!(frame[12..16], filled(64, 12, 16, 1, 1)[12..16]);
        assert_eq!(frame[24..30], filled(64, 24, 30, 1, 1)[24..30]);
        assert_eq!(frame[36..41], filled(64, 36, 41, 1, 2)[36..41]);
        assert_eq!(frame[49..52], filled(64, 49, 52, 1, 2)[49..52]);
    }

    #[test]
    fn null_slots_writes_only_whole_slots_in_range() {
        let mut frame = [UNTOUCHED; 64];
        let slots = [3, 20, 30, 50].map(FrameOffset);
        // SAFETY: the range lies in `frame`, which nothing else borrows.
        unsafe { null_slots(frame.as_mut_ptr(), 10, 40, &slots) };
        let mut expected = [UNTOUCHED; 64];
        expected[20..28].fill(0);
        expected[30..38].fill(0);
        assert_eq!(frame, expected);
    }

    #[test]
    fn poison_frame_ignores_an_empty_range() {
        let mut frame = [UNTOUCHED; 64];
        // SAFETY: the range is empty, so nothing is written.
        unsafe { poison_frame(frame.as_mut_ptr(), 8, 8, &[FrameOffset(8)], 0, 0) };
        assert_eq!(frame, [UNTOUCHED; 64]);
    }

    #[test]
    fn heap_guards_are_marked_words_of_a_drawn_size() {
        if !PerturbConfig::AVAILABLE {
            return;
        }
        let mut sizes = std::collections::BTreeSet::new();
        for seed in 0..64u64 {
            let perturb = PerturbConfig::parse(&format!("heap={seed},heap-guard"))
                .expect("the spec is well formed");
            let guard = HeapGuard::new(perturb);
            assert!([8, 16, 24].contains(&guard.size()), "{}", guard.size());
            assert!(words(guard.bytes()).into_iter().all(is_poison));
            let again = HeapGuard::new(perturb);
            assert_eq!(
                again.bytes(),
                guard.bytes(),
                "the guard depends on the seed alone"
            );
            sizes.insert(guard.size());
        }
        assert_eq!(sizes.len(), 3, "every size is drawn for some seed");
    }

    #[test]
    fn scrubbed_words_are_poison() {
        assert!(is_poison(u64::from_le_bytes([SCRUB_BYTE; 8])));
        assert!(!is_poison(0));
        assert!(!is_poison(0x0000_7FFF_FFFF_F000));
        assert!(!is_poison(0xFFFF_8000_0000_0000));
    }
}
