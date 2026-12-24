// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Perturbations vary how MonoMove executes a program so tests can compare its
//! result with an unperturbed run. Two differences can arise in correct code.
//!
//! - Changes in frame size, heap use, or gas charges can affect when a run
//!   reaches a [`ResourceLimit`]. [`run_with_limit_rule`] selects the result
//!   to check when a perturbed run reaches such a limit.
//! - Skipping a pass can retain a home slot that would otherwise disappear.
//!   Lowering can then encounter an unsupported type when laying out that slot.
//!
//! Without debug assertions, [`PerturbConfig`] is zero-sized and its accessors
//! return constants. [`PerturbConfig::parse`] accepts only the empty spec and
//! `none`. A gate is therefore a plain `if` on an accessor with no `cfg`: in
//! those builds the condition is constant, and the compiler removes the
//! perturbed branch, so release builds carry no perturbation code.

use std::fmt;
use thiserror::Error;

/// The perturbations enabled for a run. Without debug assertions, this type is
/// zero-sized and its only value is [`Self::NONE`].
///
/// [`Display`](fmt::Display) produces a canonical spec that [`Self::parse`]
/// reads back as the same configuration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PerturbConfig {
    #[cfg(debug_assertions)]
    enabled: Perturbations,
}

/// The perturbations a [`PerturbConfig`] turns on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Perturbations {
    /// Frame poisoning, with the seed of its fill pattern.
    poison_seed: Option<u64>,
    /// Randomized slot layout, with its seed.
    layout_seed: Option<u64>,
    /// A collection before every allocation that may collect.
    gc_before_alloc: bool,
    /// The skipped passes, one bit per [`OptPass`] (see [`OptPass::bit`]).
    skipped_passes: u16,
    /// Heap poisoning of new objects, with the seed of its fill pattern.
    heap_seed: Option<u64>,
    /// Heap poisoning of bytes that die inside a live object.
    heap_dead: bool,
    /// Guard bytes after every heap object, checked at every collection.
    heap_guard: bool,
}

const _: () = assert!(
    PerturbConfig::AVAILABLE || size_of::<PerturbConfig>() == 0,
    "a build without debug assertions carries no perturbation data"
);
const _: () = assert!(
    PerturbConfig::AVAILABLE || size_of::<PerturbCounter>() == 0,
    "a build without debug assertions counts no perturbation events"
);
const _: () = assert!(
    PerturbConfig::AVAILABLE || size_of::<PerturbCell<Option<usize>>>() == 0,
    "a build without debug assertions stores no perturbation state"
);
const _: () = assert!(
    PerturbConfig::AVAILABLE || size_of::<PerturbStash<Vec<u8>>>() == 0,
    "a build without debug assertions parks no perturbation values"
);
const _: () = assert!(
    OptPass::ALL.len() <= u16::BITS as usize,
    "every pass has a bit in `Perturbations::skipped_passes`"
);

impl PerturbConfig {
    /// Whether this build can run perturbations: exactly the builds with debug
    /// assertions.
    pub const AVAILABLE: bool = cfg!(debug_assertions);
    /// Every perturbation off.
    pub const NONE: Self = Self {
        #[cfg(debug_assertions)]
        enabled: Perturbations::NONE,
    };

    /// The seed of the frame poisoning fill, if frame poisoning is on.
    #[inline(always)]
    pub fn poison_seed(self) -> Option<u64> {
        self.enabled().poison_seed
    }

    /// The seed of the slot layout, if slot layout is randomized.
    #[inline(always)]
    pub fn layout_seed(self) -> Option<u64> {
        self.enabled().layout_seed
    }

    /// Whether every allocation that may collect collects first.
    #[inline(always)]
    pub fn gc_before_alloc(self) -> bool {
        self.enabled().gc_before_alloc
    }

    /// Whether the specializer skips `pass`.
    #[inline(always)]
    pub fn skips(self, pass: OptPass) -> bool {
        self.enabled().skipped_passes & pass.bit() != 0
    }

    /// The passes the specializer skips, in [`OptPass::ALL`] order.
    #[inline(always)]
    pub fn skipped_passes(self) -> impl Iterator<Item = OptPass> {
        OptPass::ALL
            .into_iter()
            .filter(move |pass| self.skips(*pass))
    }

    /// The seed of the fill pattern of new heap objects, if heap poisoning is
    /// on.
    #[inline(always)]
    pub fn heap_seed(self) -> Option<u64> {
        self.enabled().heap_seed
    }

    /// Whether bytes that die inside a live heap object are overwritten with
    /// poison. The fill uses the seed of [`Self::heap_seed`], or 0 without it.
    #[inline(always)]
    pub fn heap_dead(self) -> bool {
        self.enabled().heap_dead
    }

    /// Whether every heap object is followed by guard bytes that each
    /// collection checks. The guard is drawn from the seed of
    /// [`Self::heap_seed`], or 0 without it.
    #[inline(always)]
    pub fn heap_guard(self) -> bool {
        self.enabled().heap_guard
    }

    /// Parses a spec such as `poison,layout=7,gc,skip=dce+copy-prop,heap`.
    ///
    /// List each key at most once. Separate items with commas in any order.
    /// Leading and trailing ASCII whitespace around each item is ignored.
    ///
    /// - `poison[=<seed>]` fills frame bytes with poison.
    /// - `layout=<seed>` randomizes the slot layout.
    /// - `gc` collects before every allocation that can trigger GC.
    /// - `skip=<pass>[+<pass>...]` skips the named passes (see [`OptPass::name`]).
    /// - `heap[=<seed>]` poisons new heap objects.
    /// - `heap-dead` poisons bytes that become unused inside a live object.
    /// - `heap-guard` adds guard bytes after every object and checks them at
    ///   each collection.
    ///
    /// Seeds contain only decimal digits and must fit in a `u64`. Bare `poison`
    /// and `heap` use seed zero. `heap-dead` and `heap-guard` use the `heap`
    /// seed, or zero when `heap` is absent.
    ///
    /// The empty string and `none` both select [`Self::NONE`]. `none` must
    /// appear alone. Without debug assertions, all other specs return
    /// [`PerturbSpecError::Unavailable`].
    pub fn parse(spec: &str) -> Result<Self, PerturbSpecError> {
        if spec.is_empty() || spec.trim_ascii() == "none" {
            return Ok(Self::NONE);
        }
        #[cfg(debug_assertions)]
        {
            Perturbations::parse(spec).map(|enabled| Self { enabled })
        }
        #[cfg(not(debug_assertions))]
        {
            Err(PerturbSpecError::Unavailable)
        }
    }

    /// The perturbations turned on: always [`Perturbations::NONE`] without
    /// debug assertions.
    #[inline(always)]
    const fn enabled(self) -> Perturbations {
        #[cfg(debug_assertions)]
        {
            self.enabled
        }
        #[cfg(not(debug_assertions))]
        {
            Perturbations::NONE
        }
    }
}

/// Prints enabled keys in the order `poison`, `layout`, `gc`, `skip`, `heap`,
/// `heap-dead`, `heap-guard`, with skipped passes in [`OptPass::ALL`] order.
/// `poison` and `heap` omit a zero seed. `layout` always includes its seed.
/// [`PerturbConfig::NONE`] prints as the empty string.
impl fmt::Display for PerturbConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut items = Vec::new();
        match self.poison_seed() {
            Some(0) => items.push("poison".to_string()),
            Some(seed) => items.push(format!("poison={seed}")),
            None => {},
        }
        if let Some(seed) = self.layout_seed() {
            items.push(format!("layout={seed}"));
        }
        if self.gc_before_alloc() {
            items.push("gc".to_string());
        }
        let skipped = self.skipped_passes().map(OptPass::name).collect::<Vec<_>>();
        if !skipped.is_empty() {
            items.push(format!("skip={}", skipped.join("+")));
        }
        match self.heap_seed() {
            Some(0) => items.push("heap".to_string()),
            Some(seed) => items.push(format!("heap={seed}")),
            None => {},
        }
        if self.heap_dead() {
            items.push("heap-dead".to_string());
        }
        if self.heap_guard() {
            items.push("heap-guard".to_string());
        }
        formatter.write_str(&items.join(","))
    }
}

impl Perturbations {
    const NONE: Self = Self {
        poison_seed: None,
        layout_seed: None,
        gc_before_alloc: false,
        skipped_passes: 0,
        heap_seed: None,
        heap_dead: false,
        heap_guard: false,
    };
}

#[cfg(debug_assertions)]
impl Perturbations {
    /// Parses the item list after [`PerturbConfig::parse`] handles the empty spec and `none`.
    fn parse(spec: &str) -> Result<Self, PerturbSpecError> {
        let mut enabled = Self::NONE;
        for item in spec.split(',') {
            let item = item.trim_ascii();
            if item.is_empty() {
                return Err(PerturbSpecError::EmptyItem);
            }
            let (key, value) = match item.split_once('=') {
                Some((key, value)) => (key, Some(value)),
                None => (item, None),
            };
            // Each key sets its own field in `enabled`. If that field is
            // already set, the key is a duplicate.
            match key {
                "poison" => Self::set_optional_seed(&mut enabled.poison_seed, "poison", value)?,
                "layout" => {
                    if enabled.layout_seed.is_some() {
                        return Err(PerturbSpecError::DuplicateKey("layout"));
                    }
                    let value = Self::required_value("layout", value)?;
                    enabled.layout_seed = Some(Self::parse_seed("layout", value)?);
                },
                "gc" => Self::set_flag(&mut enabled.gc_before_alloc, "gc", value)?,
                "skip" => {
                    if enabled.skipped_passes != 0 {
                        return Err(PerturbSpecError::DuplicateKey("skip"));
                    }
                    for name in Self::required_value("skip", value)?.split('+') {
                        let pass = OptPass::from_name(name)
                            .ok_or_else(|| PerturbSpecError::UnknownPass(name.to_string()))?;
                        enabled.skipped_passes |= pass.bit();
                    }
                },
                "heap" => Self::set_optional_seed(&mut enabled.heap_seed, "heap", value)?,
                "heap-dead" => Self::set_flag(&mut enabled.heap_dead, "heap-dead", value)?,
                "heap-guard" => Self::set_flag(&mut enabled.heap_guard, "heap-guard", value)?,
                _ => return Err(PerturbSpecError::UnknownItem(item.to_string())),
            }
        }
        Ok(enabled)
    }

    /// Sets `flag` for a bare `key`. Rejects duplicate keys and explicit values.
    fn set_flag(
        flag: &mut bool,
        key: &'static str,
        value: Option<&str>,
    ) -> Result<(), PerturbSpecError> {
        if *flag {
            return Err(PerturbSpecError::DuplicateKey(key));
        }
        if value.is_some() {
            return Err(PerturbSpecError::UnexpectedValue(key));
        }
        *flag = true;
        Ok(())
    }

    /// Parses the seed for `key`. A bare key uses seed zero.
    fn set_optional_seed(
        seed: &mut Option<u64>,
        key: &'static str,
        value: Option<&str>,
    ) -> Result<(), PerturbSpecError> {
        if seed.is_some() {
            return Err(PerturbSpecError::DuplicateKey(key));
        }
        *seed = Some(match value {
            Some(value) => Self::parse_seed(key, value)?,
            None => 0,
        });
        Ok(())
    }

    /// Returns `value`, or [`PerturbSpecError::MissingValue`] if `value` is
    /// absent or empty.
    fn required_value<'a>(
        key: &'static str,
        value: Option<&'a str>,
    ) -> Result<&'a str, PerturbSpecError> {
        match value {
            Some(value) if !value.is_empty() => Ok(value),
            Some(_) | None => Err(PerturbSpecError::MissingValue(key)),
        }
    }

    /// Parses the seed `value` of `key`: decimal digits only, so no sign.
    fn parse_seed(key: &'static str, value: &str) -> Result<u64, PerturbSpecError> {
        let bad_number = || PerturbSpecError::BadNumber {
            key,
            value: value.to_string(),
        };
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(bad_number());
        }
        value.parse().map_err(|_| bad_number())
    }
}

/// A specializer optimization that a [`PerturbConfig`] can skip. Skipping one
/// must leave a valid program with the same result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptPass {
    /// `identity-moves`: removal of moves and copies from a slot to itself.
    IdentityMoves,
    /// `copy-prop`: forward copy propagation.
    CopyPropagation,
    /// `dce` removes dead copies and moves. Even with this pass skipped, dead
    /// writes to Transfer slots must be removed so each binding has one read.
    DeadInstructions,
    /// `renumber`: compaction of home slots that optimization left unused.
    ///
    /// With it skipped, unused locals keep their slots, so their types are still
    /// discovered and laid out: a perturbed run can load a module or meet an
    /// unsupported type that the normal run never touches.
    RenumberSlots,
    /// `fuse-field-chain`: fusion of a chain of field borrows into one step.
    FuseFieldChain,
    /// `fuse-field`: fusion of a field borrow with its read or write.
    FuseField,
    /// `fuse-local-field`: fusion of a local's borrow with a field operation.
    FuseLocalField,
    /// `fuse-imm`: fusion of a loaded constant into the binary operation that
    /// uses it.
    FuseImmediate,
    /// `fuse-cmp-branch`: fusion of a comparison with the branch on its result.
    FuseCompareBranch,
    /// `slot-reuse`: reuse of freed slots by the slot allocator.
    SlotReuse,
    /// `stloc-coalesce`: allocation of a value stored to a local in that local.
    StLocCoalesce,
    /// `local-coalesce`: allocation of a copy out of a local in that local.
    LocalCoalesce,
}

impl OptPass {
    /// Every pass, in declaration order.
    pub const ALL: [OptPass; 12] = [
        OptPass::IdentityMoves,
        OptPass::CopyPropagation,
        OptPass::DeadInstructions,
        OptPass::RenumberSlots,
        OptPass::FuseFieldChain,
        OptPass::FuseField,
        OptPass::FuseLocalField,
        OptPass::FuseImmediate,
        OptPass::FuseCompareBranch,
        OptPass::SlotReuse,
        OptPass::StLocCoalesce,
        OptPass::LocalCoalesce,
    ];

    /// The pass's name in a spec.
    pub const fn name(self) -> &'static str {
        match self {
            OptPass::IdentityMoves => "identity-moves",
            OptPass::CopyPropagation => "copy-prop",
            OptPass::DeadInstructions => "dce",
            OptPass::RenumberSlots => "renumber",
            OptPass::FuseFieldChain => "fuse-field-chain",
            OptPass::FuseField => "fuse-field",
            OptPass::FuseLocalField => "fuse-local-field",
            OptPass::FuseImmediate => "fuse-imm",
            OptPass::FuseCompareBranch => "fuse-cmp-branch",
            OptPass::SlotReuse => "slot-reuse",
            OptPass::StLocCoalesce => "stloc-coalesce",
            OptPass::LocalCoalesce => "local-coalesce",
        }
    }

    /// The pass with spec name `name`, if any.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|pass| pass.name() == name)
    }

    /// The pass's bit in `Perturbations::skipped_passes`.
    const fn bit(self) -> u16 {
        1 << self as u16
    }
}

impl fmt::Display for OptPass {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// A resource limit a run can stop at. Where a run reaches one depends on
/// frame sizes, heap use or gas charges, not only on the program, so a
/// perturbation can affect when or whether execution reaches the limit
/// (see [`ResourceLimit::changed_by`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceLimit {
    /// The stack overflowed: `CALL_STACK_OVERFLOW` in V1.
    Stack,
    /// The heap was exhausted: one case of `MEMORY_LIMIT_EXCEEDED` in V1.
    Heap,
    /// The gas budget ran out: `OUT_OF_GAS` in V1.
    Gas,
}

impl ResourceLimit {
    /// Every resource limit.
    pub const ALL: [ResourceLimit; 3] = [
        ResourceLimit::Stack,
        ResourceLimit::Heap,
        ResourceLimit::Gas,
    ];

    /// Whether `perturb` can change when or whether execution reaches this limit.
    ///
    /// A randomized layout or a skipped pass can change frame sizes and thus
    /// stack use. Only skipped passes can change when the heap or gas runs out.
    /// They can keep a pointer reachable longer, allocate an extra copy, or
    /// change the optimized code used to compute gas charges.
    ///
    /// All other perturbations preserve these limits. Without debug assertions,
    /// this method always returns `false`.
    #[inline]
    pub fn changed_by(self, perturb: PerturbConfig) -> bool {
        let skips_a_pass = perturb.skipped_passes().next().is_some();
        match self {
            ResourceLimit::Stack => perturb.layout_seed().is_some() || skips_a_pass,
            ResourceLimit::Heap | ResourceLimit::Gas => skips_a_pass,
        }
    }

    /// Whether `perturb` can change when or whether execution reaches any
    /// resource limit (see [`Self::changed_by`]).
    #[inline]
    pub fn any_changed_by(perturb: PerturbConfig) -> bool {
        Self::ALL.into_iter().any(|limit| limit.changed_by(perturb))
    }
}

/// Runs the step under `perturb`. If `limit` identifies a resource limit that
/// the run might reach at a different point or avoid without `perturb`
/// (see [`ResourceLimit::changed_by`]), retries once
/// with [`PerturbConfig::NONE`].
///
/// Returns the unperturbed result only when both runs reach the same kind of
/// limit. Otherwise the perturbed result stands, including a limit reached
/// only under perturbation. A successful perturbed run never triggers a retry,
/// even if the unperturbed run would have reached a limit.
pub fn run_with_limit_rule<T>(
    perturb: PerturbConfig,
    mut run: impl FnMut(PerturbConfig) -> T,
    limit: impl Fn(&T) -> Option<ResourceLimit>,
) -> T {
    let perturbed = run(perturb);
    // Skip result classification when the configuration preserves every limit.
    if !ResourceLimit::any_changed_by(perturb) {
        return perturbed;
    }
    let Some(perturbed_limit) = limit(&perturbed).filter(|reached| reached.changed_by(perturb))
    else {
        return perturbed;
    };
    let unperturbed = run(PerturbConfig::NONE);
    if limit(&unperturbed) == Some(perturbed_limit) {
        unperturbed
    } else {
        perturbed
    }
}

/// Why a perturbation spec does not parse.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum PerturbSpecError {
    /// This build has no debug assertions, so it has no perturbations.
    #[error("perturbation needs a build with debug assertions")]
    Unavailable,
    /// An item is empty, for example after a trailing comma.
    #[error("empty item in perturbation spec (look for a stray comma)")]
    EmptyItem,
    /// An item names no perturbation.
    #[error(
        "unknown perturbation `{0}`: expected `poison`, `poison=<seed>`, `layout=<seed>`, `gc`, \
         `skip=<pass>[+<pass>...]`, `heap`, `heap=<seed>`, `heap-dead` or `heap-guard` (`none` \
         must be the whole spec)"
    )]
    UnknownItem(String),
    /// A key appears in more than one item.
    #[error("`{0}` appears more than once")]
    DuplicateKey(&'static str),
    /// A seed is not a decimal `u64`.
    #[error("`{key}` takes a decimal u64, got `{value}`")]
    BadNumber { key: &'static str, value: String },
    /// A skipped pass name is unknown.
    #[error("unknown pass `{0}`: expected one of {names}", names = pass_names())]
    UnknownPass(String),
    /// A key that needs a value has none.
    #[error("`{0}` needs a value")]
    MissingValue(&'static str),
    /// A key that takes no value has one.
    #[error("`{0}` takes no value")]
    UnexpectedValue(&'static str),
}

/// Every pass name, quoted and comma-separated.
fn pass_names() -> String {
    OptPass::ALL.map(|pass| format!("`{pass}`")).join(", ")
}

/// Deterministic pseudo-random numbers for perturbation choices (SplitMix64).
///
/// Implemented here, not taken from a crate, because perturbation needs three
/// properties together:
///
/// - A seed gives the same sequence in every version, so a seed in a test or
///   in a saved fuzz finding keeps reproducing the same run.
/// - [`Self::skip`] jumps to any output in constant time, so a poison fill
///   that starts inside an object writes the same bytes as a fill of the whole
///   object.
/// - Each `(seed, stream)` pair gives an independent sequence.
#[derive(Clone, Debug)]
pub struct PerturbRng {
    state: u64,
}

impl PerturbRng {
    /// The SplitMix64 state increment: the golden ratio as a 64-bit fraction.
    const GAMMA: u64 = 0x9E37_79B9_7F4A_7C15;

    /// A generator for `seed` and `stream`, whose state is a hash of the pair.
    /// A different stream or seed gives an unrelated sequence.
    pub fn new(seed: u64, stream: u64) -> Self {
        let mixed_seed = Self { state: seed }.next_u64();
        let state = Self {
            state: mixed_seed ^ stream,
        }
        .next_u64();
        Self { state }
    }

    /// The next value of the sequence.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(Self::GAMMA);
        let mut mixed = self.state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    /// Skips the next `count` values, in constant time: each value advances
    /// the state by the same increment.
    pub fn skip(&mut self, count: u64) {
        self.state = self.state.wrapping_add(Self::GAMMA.wrapping_mul(count));
    }

    /// A value below `bound`, or 0 when `bound` is 0.
    pub fn below(&mut self, bound: u64) -> u64 {
        let product = u128::from(self.next_u64()) * u128::from(bound);
        // The high half of a product of two 64-bit values fits in 64 bits.
        (product >> 64) as u64
    }
}

/// A count of perturbation events (for example poisoned frames), used as the
/// stream of a [`PerturbRng`]. Zero-sized in builds without debug assertions.
#[derive(Clone, Copy, Debug, Default)]
pub struct PerturbCounter(PerturbCell<u64>);

impl PerturbCounter {
    /// A count of zero.
    pub const ZERO: Self = Self(PerturbCell::new(0));

    /// Returns the current count and advances it (wrapping). Always 0 without
    /// debug assertions.
    #[inline(always)]
    pub fn advance(&mut self) -> u64 {
        let current = self.0.get();
        self.0.set(current.wrapping_add(1));
        current
    }
}

/// A field for state that only perturbations use, such as the guard
/// `heap-guard` writes after every heap object. Without debug assertions it is
/// zero-sized, stores nothing, and reads as `T::default()`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PerturbCell<T: Copy + Default> {
    #[cfg(debug_assertions)]
    value: T,
    #[cfg(not(debug_assertions))]
    value: std::marker::PhantomData<T>,
}

impl<T: Copy + Default> PerturbCell<T> {
    /// A cell holding `value`, or nothing without debug assertions.
    #[inline(always)]
    pub const fn new(value: T) -> Self {
        #[cfg(debug_assertions)]
        {
            Self { value }
        }
        #[cfg(not(debug_assertions))]
        {
            let _ = value;
            Self {
                value: std::marker::PhantomData,
            }
        }
    }

    /// The value held, or `T::default()` without debug assertions.
    #[inline(always)]
    pub fn get(&self) -> T {
        #[cfg(debug_assertions)]
        {
            self.value
        }
        #[cfg(not(debug_assertions))]
        {
            T::default()
        }
    }

    /// Replaces the value held. Does nothing without debug assertions.
    #[inline(always)]
    pub fn set(&mut self, value: T) {
        #[cfg(debug_assertions)]
        {
            self.value = value;
        }
        #[cfg(not(debug_assertions))]
        {
            let _ = value;
        }
    }
}

/// Optional state retained between perturbations, such as a heap's spare
/// semispace. `T` need not implement `Copy` or `Default`. Without debug
/// assertions the stash is zero-sized and always empty.
#[derive(Debug)]
pub struct PerturbStash<T> {
    #[cfg(debug_assertions)]
    value: Option<T>,
    #[cfg(not(debug_assertions))]
    value: std::marker::PhantomData<T>,
}

impl<T> PerturbStash<T> {
    /// An empty stash.
    pub const EMPTY: Self = Self {
        #[cfg(debug_assertions)]
        value: None,
        #[cfg(not(debug_assertions))]
        value: std::marker::PhantomData,
    };

    /// Takes the value parked here, leaving the stash empty. Always `None`
    /// without debug assertions.
    #[inline(always)]
    pub fn take(&mut self) -> Option<T> {
        #[cfg(debug_assertions)]
        {
            self.value.take()
        }
        #[cfg(not(debug_assertions))]
        {
            None
        }
    }

    /// Parks `value` here, dropping the value parked before, if any. Drops
    /// `value` without debug assertions.
    #[inline(always)]
    pub fn put(&mut self, value: T) {
        #[cfg(debug_assertions)]
        {
            self.value = Some(value);
        }
        #[cfg(not(debug_assertions))]
        {
            drop(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The configuration `spec` parses to. Without debug assertions, checks
    /// that parsing fails as unavailable and returns `None`.
    fn parsed(spec: &str) -> Option<PerturbConfig> {
        let result = PerturbConfig::parse(spec);
        if PerturbConfig::AVAILABLE {
            Some(result.unwrap_or_else(|err| panic!("{spec:?} does not parse: {err}")))
        } else {
            assert_eq!(result, Err(PerturbSpecError::Unavailable), "{spec:?}");
            None
        }
    }

    /// Checks that `spec` is rejected with `expected`, or as unavailable
    /// without debug assertions.
    fn assert_rejected(spec: &str, expected: PerturbSpecError) {
        let expected = if PerturbConfig::AVAILABLE {
            expected
        } else {
            PerturbSpecError::Unavailable
        };
        assert_eq!(PerturbConfig::parse(spec), Err(expected), "{spec:?}");
    }

    fn skipped(config: PerturbConfig) -> Vec<OptPass> {
        config.skipped_passes().collect()
    }

    #[test]
    fn empty_spec_is_none() {
        let none = PerturbConfig::NONE;
        assert_eq!(PerturbConfig::parse(""), Ok(none));
        assert_eq!(PerturbConfig::default(), none);
        assert_eq!(none.poison_seed(), None);
        assert_eq!(none.layout_seed(), None);
        assert!(!none.gc_before_alloc());
        assert!(skipped(none).is_empty());
        assert_eq!(none.heap_seed(), None);
        assert!(!none.heap_dead());
        assert!(!none.heap_guard());
        assert_eq!(none.to_string(), "");
    }

    #[test]
    fn none_spec_is_none_and_stands_alone() {
        for spec in ["none", " none\t"] {
            assert_eq!(
                PerturbConfig::parse(spec),
                Ok(PerturbConfig::NONE),
                "{spec:?}"
            );
        }
        let unknown_item = |item: &str| PerturbSpecError::UnknownItem(item.to_string());
        assert_rejected("none,gc", unknown_item("none"));
        assert_rejected("gc,none", unknown_item("none"));
        assert_rejected("none,none", unknown_item("none"));
        assert_rejected("none=1", unknown_item("none=1"));
        assert_rejected("NONE", unknown_item("NONE"));
    }

    #[test]
    fn parses_each_item() {
        if let Some(config) = parsed("poison") {
            assert_eq!(config.poison_seed(), Some(0));
            assert_eq!(config.layout_seed(), None);
            assert!(!config.gc_before_alloc());
            assert!(skipped(config).is_empty());
            assert_eq!(config.heap_seed(), None);
        }
        if let Some(config) = parsed("poison=42") {
            assert_eq!(config.poison_seed(), Some(42));
        }
        if let Some(config) = parsed("poison=18446744073709551615") {
            assert_eq!(config.poison_seed(), Some(u64::MAX));
        }
        if let Some(config) = parsed("layout=7") {
            assert_eq!(config.layout_seed(), Some(7));
            assert_eq!(config.poison_seed(), None);
            assert!(!config.gc_before_alloc());
        }
        if let Some(config) = parsed("gc") {
            assert!(config.gc_before_alloc());
            assert_eq!(config.poison_seed(), None);
            assert_eq!(config.layout_seed(), None);
            assert!(skipped(config).is_empty());
        }
        if let Some(config) = parsed("skip=dce+copy-prop") {
            assert_eq!(skipped(config), [
                OptPass::CopyPropagation,
                OptPass::DeadInstructions
            ]);
            assert!(!config.gc_before_alloc());
            assert_eq!(config.heap_seed(), None);
        }
        if let Some(config) = parsed("heap") {
            assert_eq!(config.heap_seed(), Some(0));
            assert_eq!(config.poison_seed(), None);
            assert_eq!(config.layout_seed(), None);
            assert!(!config.gc_before_alloc());
            assert!(skipped(config).is_empty());
        }
        if let Some(config) = parsed("heap=42") {
            assert_eq!(config.heap_seed(), Some(42));
            assert_eq!(config.poison_seed(), None);
        }
        if let Some(config) = parsed("heap=18446744073709551615") {
            assert_eq!(config.heap_seed(), Some(u64::MAX));
            assert!(!config.heap_dead());
        }
        if let Some(config) = parsed("heap-dead") {
            assert!(config.heap_dead());
            assert!(!config.heap_guard());
            assert_eq!(config.heap_seed(), None);
            assert_eq!(config.poison_seed(), None);
            assert!(!config.gc_before_alloc());
            assert!(skipped(config).is_empty());
        }
        if let Some(config) = parsed("heap-guard") {
            assert!(config.heap_guard());
            assert!(!config.heap_dead());
            assert_eq!(config.heap_seed(), None);
            assert!(!config.gc_before_alloc());
            assert!(skipped(config).is_empty());
        }
    }

    #[test]
    fn parses_combinations_in_any_order() {
        let expected = parsed("poison=3,layout=7,gc,skip=dce,heap=5,heap-dead,heap-guard");
        for spec in [
            "heap-guard,heap-dead,heap=5,skip=dce,gc,layout=7,poison=3",
            " gc , poison=3,\tlayout=7 ,heap=5, heap-dead ,skip=dce,heap-guard\n",
        ] {
            assert_eq!(parsed(spec), expected, "{spec:?}");
        }
        if let Some(config) = expected {
            assert_eq!(config.poison_seed(), Some(3));
            assert_eq!(config.layout_seed(), Some(7));
            assert!(config.gc_before_alloc());
            assert_eq!(skipped(config), [OptPass::DeadInstructions]);
            assert_eq!(config.heap_seed(), Some(5));
            assert!(config.heap_dead());
            assert!(config.heap_guard());
        }
    }

    #[test]
    fn rejects_malformed_specs() {
        let bad_number = |key, value: &str| PerturbSpecError::BadNumber {
            key,
            value: value.to_string(),
        };
        let unknown_item = |item: &str| PerturbSpecError::UnknownItem(item.to_string());
        let unknown_pass = |pass: &str| PerturbSpecError::UnknownPass(pass.to_string());

        assert_rejected("gc,", PerturbSpecError::EmptyItem);
        assert_rejected(",gc", PerturbSpecError::EmptyItem);
        assert_rejected("gc,,poison", PerturbSpecError::EmptyItem);
        assert_rejected(" ", PerturbSpecError::EmptyItem);
        assert_rejected("bogus", unknown_item("bogus"));
        assert_rejected("GC", unknown_item("GC"));
        assert_rejected("gc,stack", unknown_item("stack"));
        assert_rejected("poison =1", unknown_item("poison =1"));
        assert_rejected("HEAP", unknown_item("HEAP"));
        assert_rejected("heap =1", unknown_item("heap =1"));
        assert_rejected("poison,poison=1", PerturbSpecError::DuplicateKey("poison"));
        assert_rejected(
            "layout=1,layout=1",
            PerturbSpecError::DuplicateKey("layout"),
        );
        assert_rejected("gc,gc", PerturbSpecError::DuplicateKey("gc"));
        assert_rejected(
            "skip=dce,skip=renumber",
            PerturbSpecError::DuplicateKey("skip"),
        );
        assert_rejected("heap,gc,heap=1", PerturbSpecError::DuplicateKey("heap"));
        assert_rejected(
            "heap-dead,heap,heap-dead",
            PerturbSpecError::DuplicateKey("heap-dead"),
        );
        assert_rejected(
            "heap-dead=1",
            PerturbSpecError::UnexpectedValue("heap-dead"),
        );
        assert_rejected("heap-dead=", PerturbSpecError::UnexpectedValue("heap-dead"));
        assert_rejected("heap_dead", unknown_item("heap_dead"));
        assert_rejected(
            "heap-guard,gc,heap-guard",
            PerturbSpecError::DuplicateKey("heap-guard"),
        );
        assert_rejected(
            "heap-guard=8",
            PerturbSpecError::UnexpectedValue("heap-guard"),
        );
        assert_rejected("poison=", bad_number("poison", ""));
        assert_rejected("poison=-1", bad_number("poison", "-1"));
        assert_rejected("poison=+1", bad_number("poison", "+1"));
        assert_rejected("layout=0x10", bad_number("layout", "0x10"));
        assert_rejected("layout=1.5", bad_number("layout", "1.5"));
        assert_rejected(
            "layout=18446744073709551616",
            bad_number("layout", "18446744073709551616"),
        );
        assert_rejected("heap=", bad_number("heap", ""));
        assert_rejected("heap=-1", bad_number("heap", "-1"));
        assert_rejected("heap=0x10", bad_number("heap", "0x10"));
        assert_rejected(
            "heap=18446744073709551616",
            bad_number("heap", "18446744073709551616"),
        );
        assert_rejected("skip=bogus", unknown_pass("bogus"));
        assert_rejected("skip=dce+", unknown_pass(""));
        assert_rejected("skip=DCE", unknown_pass("DCE"));
        assert_rejected("layout", PerturbSpecError::MissingValue("layout"));
        assert_rejected("layout=", PerturbSpecError::MissingValue("layout"));
        assert_rejected("skip", PerturbSpecError::MissingValue("skip"));
        assert_rejected("skip=", PerturbSpecError::MissingValue("skip"));
        assert_rejected("gc=1", PerturbSpecError::UnexpectedValue("gc"));
        assert_rejected("gc=", PerturbSpecError::UnexpectedValue("gc"));
    }

    #[test]
    fn error_messages_explain_the_failure() {
        let message = PerturbSpecError::UnknownPass("bogus".to_string()).to_string();
        assert!(message.contains("`bogus`"), "{message}");
        for pass in OptPass::ALL {
            assert!(message.contains(&format!("`{pass}`")), "{message}");
        }
        let message = PerturbSpecError::Unavailable.to_string();
        assert!(message.contains("debug assertions"), "{message}");
        let message = PerturbSpecError::UnknownItem("bogus".to_string()).to_string();
        for form in [
            "`bogus`",
            "`poison`",
            "`poison=<seed>`",
            "`layout=<seed>`",
            "`gc`",
            "`skip=<pass>[+<pass>...]`",
            "`heap`",
            "`heap=<seed>`",
            "`heap-dead`",
            "`heap-guard`",
            "`none` must be the whole spec",
        ] {
            assert!(message.contains(form), "{message}");
        }
    }

    #[test]
    fn display_is_canonical_and_round_trips() {
        let all_passes = OptPass::ALL.map(OptPass::name).join("+");
        let all_passes_reversed = OptPass::ALL
            .into_iter()
            .rev()
            .map(OptPass::name)
            .collect::<Vec<_>>()
            .join("+");
        for (spec, canonical) in [
            ("poison", "poison".to_string()),
            ("poison=0", "poison".to_string()),
            ("poison=9", "poison=9".to_string()),
            ("layout=0", "layout=0".to_string()),
            ("gc", "gc".to_string()),
            (
                "skip=local-coalesce+identity-moves",
                "skip=identity-moves+local-coalesce".to_string(),
            ),
            ("skip=dce+dce", "skip=dce".to_string()),
            ("heap", "heap".to_string()),
            ("heap=0", "heap".to_string()),
            ("heap=9", "heap=9".to_string()),
            (
                "skip=dce,gc,layout=7,poison=3",
                "poison=3,layout=7,gc,skip=dce".to_string(),
            ),
            (
                "heap=4,skip=dce,poison",
                "poison,skip=dce,heap=4".to_string(),
            ),
            (
                "heap,skip=dce,gc,layout=7,poison=3",
                "poison=3,layout=7,gc,skip=dce,heap".to_string(),
            ),
            ("heap-dead", "heap-dead".to_string()),
            ("heap-dead,heap=0", "heap,heap-dead".to_string()),
            ("heap-guard", "heap-guard".to_string()),
            (
                "heap-guard,heap-dead,heap=2",
                "heap=2,heap-dead,heap-guard".to_string(),
            ),
            (
                "heap-guard,heap-dead,heap,skip=dce,gc,layout=7,poison=3",
                "poison=3,layout=7,gc,skip=dce,heap,heap-dead,heap-guard".to_string(),
            ),
            (
                &format!("skip={all_passes_reversed}"),
                format!("skip={all_passes}"),
            ),
        ] {
            if let Some(config) = parsed(spec) {
                assert_eq!(config.to_string(), canonical, "{spec:?}");
                assert_eq!(PerturbConfig::parse(&canonical), Ok(config), "{spec:?}");
            }
        }
        let none = PerturbConfig::NONE;
        assert_eq!(PerturbConfig::parse(&none.to_string()), Ok(none));
    }

    #[test]
    fn names_every_pass() {
        assert_eq!(OptPass::ALL.map(OptPass::name), [
            "identity-moves",
            "copy-prop",
            "dce",
            "renumber",
            "fuse-field-chain",
            "fuse-field",
            "fuse-local-field",
            "fuse-imm",
            "fuse-cmp-branch",
            "slot-reuse",
            "stloc-coalesce",
            "local-coalesce",
        ]);
        for (index, pass) in OptPass::ALL.into_iter().enumerate() {
            assert_eq!(pass as usize, index, "`ALL` is in declaration order");
            assert_eq!(OptPass::from_name(pass.name()), Some(pass));
            if let Some(config) = parsed(&format!("skip={pass}")) {
                assert_eq!(skipped(config), [pass]);
            }
        }
        assert_eq!(OptPass::from_name("bogus"), None);
    }

    #[test]
    fn only_layout_and_skipped_passes_change_limits() {
        for limit in ResourceLimit::ALL {
            assert!(!limit.changed_by(PerturbConfig::NONE), "{limit:?}");
        }
        if !PerturbConfig::AVAILABLE {
            return;
        }
        for (spec, changes_stack, changes_heap_and_gas) in [
            ("poison", false, false),
            ("gc", false, false),
            ("poison=3,gc", false, false),
            ("layout=1", true, false),
            ("poison,layout=1,gc", true, false),
            ("skip=renumber", true, true),
            ("skip=slot-reuse", true, true),
            ("poison,gc,skip=dce", true, true),
        ] {
            let perturb = PerturbConfig::parse(spec).expect("the spec parses");
            assert_eq!(
                ResourceLimit::Stack.changed_by(perturb),
                changes_stack,
                "{spec}"
            );
            assert_eq!(
                ResourceLimit::Heap.changed_by(perturb),
                changes_heap_and_gas,
                "{spec}"
            );
            assert_eq!(
                ResourceLimit::Gas.changed_by(perturb),
                changes_heap_and_gas,
                "{spec}"
            );
        }
    }

    #[test]
    fn limit_rule_keeps_a_limit_only_the_perturbed_run_reaches() {
        if !PerturbConfig::AVAILABLE {
            return;
        }
        let layout = PerturbConfig::parse("layout=1").expect("the spec parses");
        let poison = PerturbConfig::parse("poison").expect("the spec parses");
        let stack = Some(ResourceLimit::Stack);
        let heap = Some(ResourceLimit::Heap);
        for (perturb, perturbed, unperturbed, expected, expected_runs) in [
            (layout, None, None, "perturbed", 1),
            (poison, stack, None, "perturbed", 1),
            (layout, stack, stack, "unperturbed", 2),
            (layout, stack, None, "perturbed", 2),
            (layout, stack, heap, "perturbed", 2),
        ] {
            let mut runs = 0;
            let result = run_with_limit_rule(
                perturb,
                |config| {
                    runs += 1;
                    if config == PerturbConfig::NONE {
                        ("unperturbed", unperturbed)
                    } else {
                        ("perturbed", perturbed)
                    }
                },
                |(_, limit)| *limit,
            );
            let case = format!("{perturb}: {perturbed:?} then {unperturbed:?}");
            assert_eq!(result.0, expected, "{case}");
            assert_eq!(runs, expected_runs, "{case}");
        }
    }

    fn first_values(mut rng: PerturbRng, count: usize) -> Vec<u64> {
        (0..count).map(|_| rng.next_u64()).collect()
    }

    #[test]
    fn rng_step_is_splitmix64() {
        // The published SplitMix64 sequence from state 0.
        assert_eq!(first_values(PerturbRng { state: 0 }, 3), [
            0xE220_A839_7B1D_CDAF,
            0x6E78_9E6A_A1B9_65F4,
            0x06C4_5D18_8009_454F,
        ]);
    }

    #[test]
    fn rng_sequence_is_pinned() {
        assert_eq!(first_values(PerturbRng::new(7, 0), 4), [
            0x9C01_4791_61BC_5D78,
            0x68BF_FCD4_B372_EF48,
            0xFF2A_2AF9_7C9C_6861,
            0x19F4_E3DB_1165_03DC,
        ]);
        assert_eq!(first_values(PerturbRng::new(7, 1), 4), [
            0x7010_C70C_013E_27EC,
            0x2816_8CCA_C4EC_E17B,
            0x1709_95DB_5519_3DA0,
            0x3719_A1FD_752D_14E2,
        ]);
        assert_eq!(first_values(PerturbRng::new(8, 0), 4), [
            0xC3DF_AC2B_24AC_86AE,
            0x68B0_D03B_7161_DBE6,
            0x53D0_D969_1FB7_7936,
            0x1521_04C7_3A79_9D85,
        ]);
    }

    /// For the seed whose first SplitMix64 output is 0, streams 0 and 1 are
    /// not copies of each other shifted by one step.
    #[test]
    fn rng_streams_of_a_degenerate_seed_are_unrelated() {
        let seed = 0u64.wrapping_sub(PerturbRng::GAMMA);
        assert_eq!(PerturbRng { state: seed }.next_u64(), 0);
        let stream_zero = first_values(PerturbRng::new(seed, 0), 6);
        let stream_one = first_values(PerturbRng::new(seed, 1), 6);
        assert_ne!(stream_zero[1..], stream_one[..5]);
        assert_ne!(stream_one[1..], stream_zero[..5]);
        assert_ne!(stream_zero, stream_one);
    }

    #[test]
    fn rng_streams_and_seeds_give_different_sequences() {
        let seed = 42;
        let stream = 5;
        let base = first_values(PerturbRng::new(seed, stream), 8);
        assert_eq!(first_values(PerturbRng::new(seed, stream), 8), base);
        assert_ne!(first_values(PerturbRng::new(seed, stream + 1), 8), base);
        assert_ne!(first_values(PerturbRng::new(seed + 1, stream), 8), base);
        assert_ne!(
            first_values(PerturbRng::new(0, 1), 8),
            first_values(PerturbRng::new(1, 0), 8)
        );
    }

    #[test]
    fn rng_skip_matches_stepping() {
        for (seed, stream, count) in [(0, 0, 0), (7, 3, 1), (9, 4, 5), (u64::MAX, 2, 1000)] {
            let mut stepped = PerturbRng::new(seed, stream);
            for _ in 0..count {
                stepped.next_u64();
            }
            let mut skipped = PerturbRng::new(seed, stream);
            skipped.skip(count);
            assert_eq!(
                first_values(skipped, 4),
                first_values(stepped, 4),
                "seed {seed}, stream {stream}, {count} values skipped"
            );
        }
        let mut rng = PerturbRng::new(1, 1);
        rng.skip(u64::MAX);
        rng.skip(1);
        assert_eq!(
            first_values(rng, 2),
            first_values(PerturbRng::new(1, 1), 2),
            "skipping 2^64 values wraps around"
        );
    }

    #[test]
    fn rng_below_stays_in_range() {
        let mut rng = PerturbRng::new(3, 9);
        for _ in 0..100 {
            assert_eq!(rng.below(0), 0);
            assert_eq!(rng.below(1), 0);
        }
        for bound in [2, 3, 4, 7, 1000, u64::MAX] {
            let mut seen_nonzero = false;
            for _ in 0..1000 {
                let value = rng.below(bound);
                assert!(value < bound, "{value} is not below {bound}");
                seen_nonzero |= value != 0;
            }
            assert!(seen_nonzero, "`below({bound})` only returned 0");
        }
    }

    #[test]
    fn cell_holds_values_only_with_debug_assertions() {
        let mut cell = PerturbCell::new(Some(7usize));
        let mut count = PerturbCell::<u64>::default();
        count.set(3);
        if PerturbConfig::AVAILABLE {
            assert_eq!(cell.get(), Some(7));
            cell.set(None);
            assert_eq!(cell.get(), None);
            cell.set(Some(9));
            assert_eq!(cell.get(), Some(9));
            assert_eq!(count.get(), 3);
        } else {
            assert_eq!(cell.get(), None);
            cell.set(Some(9));
            assert_eq!(cell.get(), None);
            assert_eq!(count.get(), 0);
            assert_eq!(size_of::<PerturbCell<Option<usize>>>(), 0);
            assert_eq!(size_of::<PerturbCell<u64>>(), 0);
        }
    }

    #[test]
    fn stash_parks_values_only_with_debug_assertions() {
        use std::rc::Rc;

        let first = Rc::new(());
        let second = Rc::new(());
        let mut stash = PerturbStash::EMPTY;
        assert!(stash.take().is_none());
        stash.put(Rc::clone(&first));
        stash.put(Rc::clone(&second));
        if PerturbConfig::AVAILABLE {
            assert_eq!(Rc::strong_count(&first), 1, "the first value was dropped");
            let parked = stash.take().expect("a value is parked");
            assert!(Rc::ptr_eq(&parked, &second));
            assert!(stash.take().is_none());
        } else {
            assert_eq!(Rc::strong_count(&first), 1);
            assert_eq!(Rc::strong_count(&second), 1);
            assert!(stash.take().is_none());
            assert_eq!(size_of::<PerturbStash<Rc<()>>>(), 0);
        }
    }

    #[test]
    fn counter_counts_only_with_debug_assertions() {
        let expected = if PerturbConfig::AVAILABLE {
            [0, 1, 2]
        } else {
            [0, 0, 0]
        };
        let mut counter = PerturbCounter::ZERO;
        assert_eq!(
            [counter.advance(), counter.advance(), counter.advance()],
            expected
        );
        let mut counter = PerturbCounter::default();
        assert_eq!(
            [counter.advance(), counter.advance(), counter.advance()],
            expected
        );
        if PerturbConfig::AVAILABLE {
            let mut counter = PerturbCounter(PerturbCell::new(u64::MAX));
            assert_eq!(counter.advance(), u64::MAX);
            assert_eq!(counter.advance(), 0, "the count wraps");
        }
    }
}
