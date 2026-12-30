// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Provides pragmas and properties of the specification language.

use crate::{
    ast::{ConditionKind, PropertyBag, PropertyValue},
    builder::module_builder::SpecBlockContext,
    symbol::SymbolPool,
};
use once_cell::sync::Lazy;
use std::collections::BTreeMap;

/// Pragma indicating whether verification should be performed for a function:
/// `true`, `false`, or `manual`.
pub const VERIFY_PRAGMA: &str = "verify";

/// Value of the `verify` pragma stating that an authored proof establishes the
/// function's specification: the Verex verifier requires `verify f by ...` in
/// the proof file; the Move Prover treats it as `true`.
pub const VERIFY_MANUAL: &str = "manual";

/// Pragma defining a timeout.
pub const TIMEOUT_PRAGMA: &str = "timeout";

/// Pragma defining a random seed.
pub const SEED_PRAGMA: &str = "seed";

/// Pragma checking each condition of a function or lemma on its own: `true` or
/// `false`, overriding `--split-vcs-by-assert`.
pub const SPLIT_VCS_BY_ASSERT_PRAGMA: &str = "split_vcs_by_assert";

/// Property of a recursive spec function carrying the `:weight` of its
/// defining axiom (`spec fun NAME(...): T [weight = N]`).
pub const WEIGHT_PROP: &str = "weight";

/// Pragma indicating an estimate how long verification takes. Verification
/// is skipped if the timeout is smaller than this.
pub const VERIFY_DURATION_ESTIMATE_PRAGMA: &str = "verify_duration_estimate";

/// Pragma indicating the heartbeat budget of the function's verification in
/// the Verex verifier, in thousands of Lean `maxHeartbeats` units; a function
/// whose proof needs more than the default raises it for itself. Ignored by
/// the Move Prover.
pub const HEARTBEATS_PRAGMA: &str = "heartbeats";

/// Pragma whose `false` resolves `verify` to false for the Verex verifier
/// alone: a function the Move Prover verifies is not verified by Verex.
/// Ignored by the Move Prover.
pub const VEREX_VERIFY_PRAGMA: &str = "verex_verify";

/// Pragma indicating whether implementation of function should be ignored and
/// instead treated to be like a native function.
pub const INTRINSIC_PRAGMA: &str = "intrinsic";

/// Pragma indicating whether implementation of function should be ignored and
/// instead interpreted by its pre and post conditions only.
pub const OPAQUE_PRAGMA: &str = "opaque";

/// Pragma indicating whether emits specification should be considered partial.
pub const EMITS_IS_PARTIAL_PRAGMA: &str = "emits_is_partial";

/// Pragma indicating whether no emits specification should mean that no events are to be emitted.
pub const EMITS_IS_STRICT_PRAGMA: &str = "emits_is_strict";

/// Pragma indicating whether aborts_if specification should be considered partial.
pub const ABORTS_IF_IS_PARTIAL_PRAGMA: &str = "aborts_if_is_partial";

/// Pragma indicating whether no explicit aborts_if specification should be treated
/// like `aborts_if` false.
pub const ABORTS_IF_IS_STRICT_PRAGMA: &str = "aborts_if_is_strict";

/// Pragma indicating that requires are also enforced if the aborts condition is true.
pub const REQUIRES_IF_ABORTS_PRAGMA: &str = "requires_if_aborts";

/// Pragma indicating that the function will run smoke tests
pub const ALWAYS_ABORTS_TEST_PRAGMA: &str = "always_aborts_test";

/// Pragma indicating that adding u64 or u128 values should not be checked
/// for overflow.
pub const ADDITION_OVERFLOW_UNCHECKED_PRAGMA: &str = "addition_overflow_unchecked";

/// Pragma indicating that aborts from this function shall be ignored.
pub const ASSUME_NO_ABORT_FROM_HERE_PRAGMA: &str = "assume_no_abort_from_here";

/// Pragma which indicates that the function's abort and ensure conditions shall be exported
/// to the verification context even if the implementation of the function is inlined.
pub const EXPORT_ENSURES_PRAGMA: &str = "export_ensures";

/// Pragma indicating that the function can only be called from certain caller.
/// Unlike other pragmas, this pragma expects a function name like `0x1::M::f` instead
/// of a boolean or a number.
pub const FRIEND_PRAGMA: &str = "friend";

/// Pragma indicating that invariants are not to be checked between entry and exit
/// to this function
pub const DISABLE_INVARIANTS_IN_BODY_PRAGMA: &str = "disable_invariants_in_body";

/// Pragma indicating that invariants are not to be checked between entry and exit
/// to this function
pub const DELEGATE_INVARIANTS_TO_CALLER_PRAGMA: &str = "delegate_invariants_to_caller";

/// Pragma indicating that all loops within the scope of this pragma should be unrolled
/// to a certain depth *when there are no invariants specified*
pub const UNROLL_PRAGMA: &str = "unroll";

/// Pragma controlling which spec conditions are inferred.
/// Values: `none` (skip inference), `only_ensures` (skip aborts_if), `only_aborts` (skip ensures).
/// Default (unset): infer both ensures and aborts_if.
pub const INFERENCE_PRAGMA: &str = "inference";

/// In the function carrying this pragma, a loop invariant of an
/// expanded inline higher-order function keeps `aborts_of` over a lambda
/// whose abort condition reads global state, with the state reads evaluated
/// at function entry, instead of weakening the invariant. Only the reads are
/// taken at entry; their arguments keep their current values. The kept
/// invariant is a proof obligation like any other loop invariant.
///
/// Placement: the pragma must be on the function into which the loop is
/// expanded, i.e. the function whose body contains the call of the inline
/// function with the loop. If that call is in an intermediate inline
/// function, the pragma belongs on the intermediate inline function; on the
/// verified function which calls it, the pragma has no effect (and a warning
/// is given). An inline function with a function-typed parameter cannot have
/// a specification block; for it the pragma is given as a module pragma,
/// which applies to every function of the module.
///
/// Precondition: the pragma is not applied, and the invariant weakened as
/// without it, if code whose writes the prover does not know is reachable
/// from the function whose entry state is read (see
/// `spec_derivation::UnknownEffectScan`): a call through a function value
/// with an unknown target, a native outside of
/// `well_known::is_known_effect_free_native`, a callee which is encoded
/// from a contract with a `modifies` clause, a function which is encoded from
/// an intrinsic model (`pragma intrinsic`) and whose module is not one of
/// `well_known::is_trusted_model_module`, a global-memory operation in the
/// body of an intrinsic function of such a trusted module or in a function
/// called from that body (the model has no such operation), or a function
/// which is neither native nor has a body. For an inline function with the
/// pragma this is decided for each function its body is expanded into, and
/// `= false` on such a function (or its module) switches the rule off for the
/// copy expanded into it. The pragma is read on the function in which the
/// lambda's abort condition is substituted: for a lambda which a caller hands
/// to an inline function that applies its own function parameter in the loop,
/// that is the caller.
///
/// The value must be `true` or `false`.
pub const INLINE_KEEP_ENTRY_STATE_ABORTS_PRAGMA: &str = "inline_keep_entry_state_aborts";

/// Turns on the loop invariants marked `[opt_in]` (see `CONDITION_OPT_IN_PROP`)
/// in the bodies of the inline functions which are expanded into the function
/// carrying this pragma. Without the pragma those invariants are removed from
/// the expanded loop before anything in them is resolved. With it they are
/// loop invariants like any other: proof obligations of the function.
///
/// Placement: as for `inline_keep_entry_state_aborts`, the pragma is read on
/// the function into which the body with the loop is expanded. If the loop
/// reaches a function through intermediate inline functions, each of them must
/// carry the pragma as well, since the invariant is removed at the first
/// expansion into a function without it. An inline function with a
/// function-typed parameter cannot have a specification block. For it the
/// pragma is given as a module pragma, which applies to every function of the
/// module. A pragma of the function overrides the one of its module.
///
/// An inline function which is verified on its own keeps the `[opt_in]`
/// invariants written in its body only if it carries the pragma.
///
/// The value must be `true` or `false`.
pub const INLINE_OPT_IN_INVARIANTS_PRAGMA: &str = "inline_opt_in_invariants";

/// # Pragmas for intrinsic table declaration

/// The intrinsic type for `Map<K, V>`
pub const INTRINSIC_TYPE_MAP: &str = "map";

/// Create a new table with an empty content
/// `[move] fun map_new<K, V>(): Map<K, V>`
pub const INTRINSIC_FUN_MAP_NEW: &str = "map_new";

/// Create a new empty table with degree configuration (BigOrderedMap-style). Aborts
/// when a nonzero degree is outside its valid range. Size-validation aborts of the
/// implementation are assumed not to fire.
/// `[move] fun map_new_with_config<K, V>(inner_max_degree: u16, leaf_max_degree: u16, reuse_slots: bool): Map<K, V>`
pub const INTRINSIC_FUN_MAP_NEW_WITH_CONFIG: &str = "map_new_with_config";

/// Create a new table with an empty content (the spec version)
/// `[spec] fun map_new<K, V>(): Map<K, V>`
pub const INTRINSIC_FUN_MAP_SPEC_NEW: &str = "map_spec_new";

/// Iterator validity predicates: `(iterator_enum, map): bool`, true iff the
/// iterator's hidden validity slot matches the map's — i.e. the iterator was
/// created from the map's current version. Binding one of these gives the map
/// a backend-synthesized validity slot (havoced by structural mutations) and
/// the predicate's iterator enum a matching slot; neither is visible to or
/// nameable from user specs. Two role names so a map can cover both a keyed
/// iterator and a key-agnostic (leaf/node) walker.
pub const INTRINSIC_FUN_MAP_SPEC_ITER_VALID: &str = "map_spec_iter_valid";
pub const INTRINSIC_FUN_MAP_SPEC_LEAF_ITER_VALID: &str = "map_spec_leaf_iter_valid";
/// Validity-preservation predicate: `(map_new, map_old): bool`, true iff the
/// two map states share a validity version (no structural mutation between
/// them) — the frame promise for operations that keep iterators valid.
pub const INTRINSIC_FUN_MAP_SPEC_ITER_PRESERVED: &str = "map_spec_iter_preserved";

/// Position of a leaf/node walker in the enumeration: the number of keys held
/// before it. Uninterpreted — the map's own spec states where it starts, how
/// it advances, and that it reaches the map's length when the walk ends, which
/// is what lets a leaf walk carry a position-indexed invariant.
/// `[spec] fun map_spec_leaf_offset<K, V>(leaf: LeafIter, m: Map<K, V>): num`
pub const INTRINSIC_FUN_MAP_SPEC_LEAF_OFFSET: &str = "map_spec_leaf_offset";

/// Get the value associated with key `k`.
/// The behavior is undefined if `k` does not exist in the map
/// `[spec] fun map_get<K, V>(m: Map<K, V>, k: K): V`
pub const INTRINSIC_FUN_MAP_SPEC_GET: &str = "map_spec_get";

/// Set the value to `v` with the key associated with `k`
/// `[spec] fun map_set<K, V>(m: Map<K, V>, k: K, v: V): Map<K, V>`
pub const INTRINSIC_FUN_MAP_SPEC_SET: &str = "map_spec_set";

/// Remove the map entry associated with key `k`
/// The behavior is undefined if `k` does not exist in the map
/// `[spec] fun map_del<K, V>(m: Map<K, V>, k: K): Map<K, V>`
pub const INTRINSIC_FUN_MAP_SPEC_DEL: &str = "map_spec_del";

/// Get the number of entries in the map (the spec version)
/// `[spec] fun map_len<K, V>(m: Map<K, V>): num`
pub const INTRINSIC_FUN_MAP_SPEC_LEN: &str = "map_spec_len";

/// Check whether the map is empty (the spec version)
/// `[move] fun map_is_empty<K, V>(m: Map<K, V>): bool`
pub const INTRINSIC_FUN_MAP_SPEC_IS_EMPTY: &str = "map_spec_is_empty";

/// The i-th smallest key under `cmp::compare`, for `0 <= i < len`
/// `[spec] fun map_key_at<K, V>(m: Map<K, V>, i: num): K`
pub const INTRINSIC_FUN_MAP_SPEC_KEY_AT: &str = "map_spec_key_at";

/// The position of contained key `k` in `cmp::compare` order; the inverse
/// of `map_spec_key_at`
/// `[spec] fun map_rank<K, V>(m: Map<K, V>, k: K): num`
pub const INTRINSIC_FUN_MAP_SPEC_RANK: &str = "map_spec_rank";

/// The key at insertion position `i`, for `0 <= i < len`.
///
/// Declared *instead of* `map_spec_key_at` by a map whose entries stay in
/// insertion order rather than key order. Two consequences: the enumeration is
/// not asserted to ascend under `cmp::compare`, and equality compares positions,
/// because content alone does not determine the order a program can observe.
/// `[spec] fun map_spec_insertion_key_at<K, V>(m: Map<K, V>, i: num): K`
pub const INTRINSIC_FUN_MAP_SPEC_INSERTION_KEY_AT: &str = "map_spec_insertion_key_at";

/// The insertion position of contained key `k`; the inverse of
/// `map_spec_insertion_key_at`
/// `[spec] fun map_spec_insertion_rank<K, V>(m: Map<K, V>, k: K): num`
pub const INTRINSIC_FUN_MAP_SPEC_INSERTION_RANK: &str = "map_spec_insertion_rank";

/// Get the number of entries in the map
/// `[move] fun map_len<K, V>(m: &Map<K, V>): u64`
pub const INTRINSIC_FUN_MAP_LEN: &str = "map_len";

/// Check whether the map is empty
/// `[move] fun map_is_empty<K, V>(m: &Map<K, V>): bool`
pub const INTRINSIC_FUN_MAP_IS_EMPTY: &str = "map_is_empty";

/// Check if the map has an entry associated with key `k` (the spec version)
/// `[spec] fun map_has_key<K, V>(m: Map<K, V>, k: K): bool`
pub const INTRINSIC_FUN_MAP_SPEC_HAS_KEY: &str = "map_spec_has_key";

/// Check if the map has an entry associated with key `k`
/// `[move] fun map_has_key<K, V>(m: &Map<K, V>, k: K): bool`
pub const INTRINSIC_FUN_MAP_HAS_KEY: &str = "map_has_key";

/// Destroys the map, aborts if the length is not zero.
/// `[move] fun map_destroy_empty<K, V>(m: Map<K, V>)`
pub const INTRINSIC_FUN_MAP_DESTROY_EMPTY: &str = "map_destroy_empty";

/// Consumes the map without checking emptiness; never aborts.
/// `[move] fun map_destroy_unchecked<K, V>(m: Map<K, V>)`
pub const INTRINSIC_FUN_MAP_DESTROY_UNCHECKED: &str = "map_destroy_unchecked";

/// Add a new entry to the map, aborts if the key already exists
/// `[move] fun map_add_no_override<K, V>(m: &mut Map<K, V>, k: K, v: V)`
pub const INTRINSIC_FUN_MAP_ADD_NO_OVERRIDE: &str = "map_add_no_override";

/// Add a new entry to the map, override if the key already exists
/// `[move] fun map_add_override_if_exists<K, V>(m: &mut Map<K, V>, k: K, v: V)`
pub const INTRINSIC_FUN_MAP_ADD_OVERRIDE_IF_EXISTS: &str = "map_add_override_if_exists";

/// Insert or update, returning the displaced value wrapped in `Option<V>` (None on
/// insert, Some(prev) on update). Never aborts.
/// `[move] fun map_upsert<K, V>(m: &mut Map<K, V>, k: K, v: V): Option<V>`
pub const INTRINSIC_FUN_MAP_UPSERT: &str = "map_upsert";

/// Remove the entry at the given key if present, returning the displaced value wrapped
/// in `Option<V>` (Some(prev) on hit, None on miss). Never aborts.
/// `[move] fun map_remove_or_none<K, V>(m: &mut Map<K, V>, k: K): Option<V>`
pub const INTRINSIC_FUN_MAP_REMOVE_OR_NONE: &str = "map_remove_or_none";

/// Read-only lookup: returns the value at the given key wrapped in `Option<V>` (Some
/// on hit, None on miss). Never aborts. Requires `V: copy`.
/// `[move] fun map_get<K, V>(m: &Map<K, V>, k: K): Option<V>`
pub const INTRINSIC_FUN_MAP_GET: &str = "map_get";

/// Read-only access to the smallest key (and its value) under `cmp::compare` ordering.
/// Aborts when the map is empty.
/// `[move] fun map_borrow_front<K, V>(m: &Map<K, V>): (&K, &V)`
pub const INTRINSIC_FUN_MAP_BORROW_FRONT: &str = "map_borrow_front";

/// Read-only access to the largest key (and its value) under `cmp::compare` ordering.
/// Aborts when the map is empty.
/// `[move] fun map_borrow_back<K, V>(m: &Map<K, V>): (&K, &V)`
pub const INTRINSIC_FUN_MAP_BORROW_BACK: &str = "map_borrow_back";

/// Remove and return the smallest entry (key, value) under `cmp::compare` ordering.
/// Aborts when the map is empty.
/// `[move] fun map_pop_front<K, V>(m: &mut Map<K, V>): (K, V)`
pub const INTRINSIC_FUN_MAP_POP_FRONT: &str = "map_pop_front";

/// Remove and return the largest entry (key, value) under `cmp::compare` ordering.
/// Aborts when the map is empty.
/// `[move] fun map_pop_back<K, V>(m: &mut Map<K, V>): (K, V)`
pub const INTRINSIC_FUN_MAP_POP_BACK: &str = "map_pop_back";

/// Return the smallest key under `cmp::compare` ordering. Aborts when the map is empty.
/// `[move] fun map_front_key<K, V>(m: &Map<K, V>): K`
pub const INTRINSIC_FUN_MAP_FRONT_KEY: &str = "map_front_key";

/// Return the largest key under `cmp::compare` ordering. Aborts when the map is empty.
/// `[move] fun map_back_key<K, V>(m: &Map<K, V>): K`
pub const INTRINSIC_FUN_MAP_BACK_KEY: &str = "map_back_key";

/// Return the largest key strictly less than the given key under `cmp::compare`,
/// wrapped in `Option<K>` (None when no such key exists). Never aborts.
/// `[move] fun map_prev_key<K, V>(m: &Map<K, V>, k: &K): Option<K>`
pub const INTRINSIC_FUN_MAP_PREV_KEY: &str = "map_prev_key";

/// Return the smallest key strictly greater than the given key under `cmp::compare`,
/// wrapped in `Option<K>` (None when no such key exists). Never aborts.
/// `[move] fun map_next_key<K, V>(m: &Map<K, V>, k: &K): Option<K>`
pub const INTRINSIC_FUN_MAP_NEXT_KEY: &str = "map_next_key";

/// Return all keys in the map as a `vector<K>`. Never aborts.
/// `[move] fun map_keys<K, V>(m: &Map<K, V>): vector<K>`
pub const INTRINSIC_FUN_MAP_KEYS: &str = "map_keys";

/// Convert to another intrinsic-map type with identical contents. Never aborts.
/// Both map types share the abstract table representation, so this is the identity
/// at the backend level.
/// `[move] fun map_to_ordered_map<K, V>(m: &Map<K, V>): OrderedMap<K, V>`
pub const INTRINSIC_FUN_MAP_TO_ORDERED_MAP: &str = "map_to_ordered_map";

/// Return all values in the map as a `vector<V>`. Never aborts.
/// `[move] fun map_values<K, V>(m: &Map<K, V>): vector<V>`
pub const INTRINSIC_FUN_MAP_VALUES: &str = "map_values";

/// Consume the map, returning the keys and values as parallel vectors. Never aborts.
/// `[move] fun map_to_vec_pair<K, V>(m: Map<K, V>): (vector<K>, vector<V>)`
pub const INTRINSIC_FUN_MAP_TO_VEC_PAIR: &str = "map_to_vec_pair";

/// Build a map from parallel key/value vectors. Aborts when the lengths differ
/// or any key appears more than once.
/// `[move] fun map_new_from<K, V>(keys: vector<K>, values: vector<V>): Map<K, V>`
pub const INTRINSIC_FUN_MAP_NEW_FROM: &str = "map_new_from";

/// Add multiple key/value pairs. Aborts if lengths differ, any key already
/// exists in the map, or input keys contain duplicates.
/// `[move] fun map_add_all<K, V>(m: &mut Map<K, V>, keys: vector<K>, values: vector<V>)`
pub const INTRINSIC_FUN_MAP_ADD_ALL: &str = "map_add_all";

/// Upsert multiple key/value pairs (overwriting existing). Aborts on length mismatch.
/// `[move] fun map_upsert_all<K, V>(m: &mut Map<K, V>, keys: vector<K>, values: vector<V>)`
pub const INTRINSIC_FUN_MAP_UPSERT_ALL: &str = "map_upsert_all";

/// Merge `other` into `self`, overwriting overlapping keys. Never aborts.
/// `[move] fun map_append<K, V>(m: &mut Map<K, V>, other: Map<K, V>)`
pub const INTRINSIC_FUN_MAP_APPEND: &str = "map_append";

/// Merge `other` into `self`. Aborts if any key in `other` is already in `self`.
/// `[move] fun map_append_disjoint<K, V>(m: &mut Map<K, V>, other: Map<K, V>)`
pub const INTRINSIC_FUN_MAP_APPEND_DISJOINT: &str = "map_append_disjoint";

/// Split the map at index `at`: retain [0, at) in self, return [at, len).
/// Aborts if `at > len(self)`.
/// `[move] fun map_trim<K, V>(m: &mut Map<K, V>, at: u64): Map<K, V>`
pub const INTRINSIC_FUN_MAP_TRIM: &str = "map_trim";

/// Rename a key while preserving its position in `cmp::compare` order.
/// Aborts if old key not present or new key violates the surrounding order.
/// `[move] fun map_replace_key_inplace<K, V>(m: &mut Map<K, V>, old_key: &K, new_key: K)`
pub const INTRINSIC_FUN_MAP_REPLACE_KEY_INPLACE: &str = "map_replace_key_inplace";

/// Remove an entry from the map, aborts if the key does not exists
/// `[move] fun map_del_must_exist<K, V>(m: &mut Map<K, V>, k: K): V`
pub const INTRINSIC_FUN_MAP_DEL_MUST_EXIST: &str = "map_del_must_exist";

/// Remove an entry from the map, aborts if the key does not exists
/// `[move] fun map_del_return_key<K, V>(m: &mut Map<K, V>, k: K): (K, V)`
pub const INTRINSIC_FUN_MAP_DEL_RETURN_KEY: &str = "map_del_return_key";

/// Immutable borrow of a value from the map, aborts if the key does not exist
/// `[move] fun map_borrow<K, V>(m: &Map<K, V>, k: K): &V`
pub const INTRINSIC_FUN_MAP_BORROW: &str = "map_borrow";

/// Mutable borrow of a value from the map, aborts if the key does not exist
/// `[move] fun map_borrow_mut<K, V>(m: &mut Map<K, V>, k: K): &mut V`
pub const INTRINSIC_FUN_MAP_BORROW_MUT: &str = "map_borrow_mut";

/// Mutable borrow of a value from the map, add the entry (k,default) if the key does not exist
/// `[move] fun map_borrow_mut<K, V>(m: &mut Map<K, V>, k: K, default: V): &mut V`
pub const INTRINSIC_FUN_MAP_BORROW_MUT_WITH_DEFAULT: &str = "map_borrow_mut_with_default";

/// Mutable borrow of a value from the map, return deafult if the key does not exist
/// `[move] fun map_borrow_with_default<K, V>(m: &Map<K, V>, k: K, default: V): &V`
pub const INTRINSIC_FUN_MAP_BORROW_WITH_DEFAULT: &str = "map_borrow_with_default";

/// Mutable borrow of the value at an iterator's position. The first parameter must be
/// an enum with exactly one variant carrying a field of the key type (the iterator's
/// key); the map is the second parameter. Aborts if the iterator is the end iterator
/// or its key is not in the map.
/// `[move] fun map_iter_borrow_mut<K, V>(self: Iter<K>, m: &mut Map<K, V>): &mut V`
pub const INTRINSIC_FUN_MAP_ITER_BORROW_MUT: &str = "map_iter_borrow_mut";

/// Abort condition for map_iter_borrow_mut
/// `[spec] fun map_spec_aborts_iter_borrow_mut<K, V>(self: Iter<K>, m: Map<K, V>): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_ITER_BORROW_MUT: &str = "map_spec_aborts_iter_borrow_mut";

/// Abort condition for map_destroy_empty: true when the map is non-empty
/// `[spec] fun map_spec_aborts_destroy_empty<K, V>(m: Map<K, V>): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_DESTROY_EMPTY: &str = "map_spec_aborts_destroy_empty";

/// Abort condition for map_add_no_override: true when the key already exists
/// `[spec] fun map_spec_aborts_add<K, V>(m: Map<K, V>, k: K, v: V): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_ADD: &str = "map_spec_aborts_add";

/// Abort condition for map_del_must_exist / map_del_return_key: true when key not found
/// `[spec] fun map_spec_aborts_del<K, V>(m: Map<K, V>, k: K): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_DEL: &str = "map_spec_aborts_del";

/// Abort condition for map_borrow / map_borrow_mut: true when key not found
/// `[spec] fun map_spec_aborts_borrow<K, V>(m: Map<K, V>, k: K): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_BORROW: &str = "map_spec_aborts_borrow";

/// Abort condition for ordering roles that fail on an empty map
/// (`map_borrow_front`, `map_borrow_back`, `map_pop_front`, `map_pop_back`)
/// `[spec] fun map_spec_aborts_empty<K, V>(m: Map<K, V>): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_EMPTY: &str = "map_spec_aborts_empty";

/// Abort condition for `map_add_all`: length mismatch, any input key already present,
/// or duplicates among input keys.
/// `[spec] fun map_spec_aborts_add_all<K, V>(m: Map<K, V>, keys: vector<K>, values: vector<V>): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_ADD_ALL: &str = "map_spec_aborts_add_all";

/// Abort condition for `map_new_from`: length mismatch or duplicates among input keys.
/// `[spec] fun map_spec_aborts_new_from<K, V>(keys: vector<K>, values: vector<V>): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_NEW_FROM: &str = "map_spec_aborts_new_from";

/// Abort condition for `map_append_disjoint`: any key in `other` already present in `self`.
/// `[spec] fun map_spec_aborts_append_disjoint<K, V>(m: Map<K, V>, other: Map<K, V>): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_APPEND_DISJOINT: &str = "map_spec_aborts_append_disjoint";

/// Abort condition for `map_trim`: `at` exceeds map length.
/// `[spec] fun map_spec_aborts_trim<K, V>(m: Map<K, V>, at: u64): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_TRIM: &str = "map_spec_aborts_trim";

/// Abort condition for `map_upsert_all`: input vector lengths differ.
/// `[spec] fun map_spec_aborts_upsert_all<K, V>(m: Map<K, V>, keys: vector<K>, values: vector<V>): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_UPSERT_ALL: &str = "map_spec_aborts_upsert_all";

/// Abort condition for `map_new_with_config`: a nonzero degree outside its valid range.
/// `[spec] fun map_spec_aborts_new_with_config<K, V>(inner_max_degree: u16, leaf_max_degree: u16, reuse_slots: bool): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_NEW_WITH_CONFIG: &str = "map_spec_aborts_new_with_config";

/// Abort condition for `map_replace_key_inplace`: `old_key` absent, or `old_key`
/// differs from `new_key` (over-approximates the cmp-order-violation abort path,
/// which the template models nondeterministically).
/// `[spec] fun map_spec_aborts_replace_key_inplace<K, V>(m: Map<K, V>, old_key: K, new_key: K): bool`
pub const INTRINSIC_FUN_MAP_SPEC_ABORTS_REPLACE_KEY_INPLACE: &str =
    "map_spec_aborts_replace_key_inplace";

/// Definition of an intrinsic function associated with an intrinsic type.
///
/// For Move functions, `spec_fun` and `abort_spec_fun` encode the counterpart spec function names
/// directly, eliminating the need for separate static lookup tables.
pub struct IntrinsicFunDef {
    /// Whether this is a Move-level function (`true`) or a spec-only function (`false`).
    pub is_move_fun: bool,
    /// For Move functions only: the name of the spec counterpart used for pure spec calls.
    pub spec_fun: Option<&'static str>,
    /// For Move functions only: the name of the abort-condition spec function. `None` means
    /// the prover's model of the function never aborts.
    pub abort_spec_fun: Option<&'static str>,
}

impl IntrinsicFunDef {
    /// Construct a definition for a Move-level intrinsic function.
    pub fn move_fun(spec: Option<&'static str>, abort: Option<&'static str>) -> Self {
        Self {
            is_move_fun: true,
            spec_fun: spec,
            abort_spec_fun: abort,
        }
    }

    /// Construct a definition for a spec-only intrinsic function.
    pub fn spec_fun() -> Self {
        Self {
            is_move_fun: false,
            spec_fun: None,
            abort_spec_fun: None,
        }
    }
}

/// All intrinsic functions associated with the map type.
///
/// Each Move function entry encodes its spec counterpart (`spec_fun`) and abort-condition
/// spec counterpart (`abort_spec_fun`) directly, replacing the former separate static tables
/// `INTRINSIC_TYPE_MAP_MOVE_TO_SPEC_FUN` and `INTRINSIC_TYPE_MAP_MOVE_TO_ABORT_SPEC_FUN`.
///
/// Notes on spec_fun pairings (read-only functions only):
/// - Mutating functions (e.g. `map_add_no_override`) are excluded from spec_fun because their
///   `&mut` params already cause `try_as_pure_spec_call` to return `None` at check 1.
pub static INTRINSIC_TYPE_MAP_ASSOC_FUNCTIONS: Lazy<BTreeMap<&'static str, IntrinsicFunDef>> =
    Lazy::new(|| {
        BTreeMap::from([
            (
                INTRINSIC_FUN_MAP_NEW,
                IntrinsicFunDef::move_fun(Some(INTRINSIC_FUN_MAP_SPEC_NEW), None),
            ),
            (
                INTRINSIC_FUN_MAP_NEW_WITH_CONFIG,
                IntrinsicFunDef::move_fun(
                    None,
                    Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_NEW_WITH_CONFIG),
                ),
            ),
            (INTRINSIC_FUN_MAP_SPEC_NEW, IntrinsicFunDef::spec_fun()),
            (
                INTRINSIC_FUN_MAP_SPEC_ITER_VALID,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_LEAF_ITER_VALID,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_LEAF_OFFSET,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ITER_PRESERVED,
                IntrinsicFunDef::spec_fun(),
            ),
            (INTRINSIC_FUN_MAP_SPEC_GET, IntrinsicFunDef::spec_fun()),
            (INTRINSIC_FUN_MAP_SPEC_SET, IntrinsicFunDef::spec_fun()),
            (INTRINSIC_FUN_MAP_SPEC_DEL, IntrinsicFunDef::spec_fun()),
            (INTRINSIC_FUN_MAP_SPEC_LEN, IntrinsicFunDef::spec_fun()),
            (INTRINSIC_FUN_MAP_SPEC_IS_EMPTY, IntrinsicFunDef::spec_fun()),
            (INTRINSIC_FUN_MAP_SPEC_HAS_KEY, IntrinsicFunDef::spec_fun()),
            (INTRINSIC_FUN_MAP_SPEC_KEY_AT, IntrinsicFunDef::spec_fun()),
            (INTRINSIC_FUN_MAP_SPEC_RANK, IntrinsicFunDef::spec_fun()),
            (
                INTRINSIC_FUN_MAP_SPEC_INSERTION_KEY_AT,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_INSERTION_RANK,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_LEN,
                IntrinsicFunDef::move_fun(Some(INTRINSIC_FUN_MAP_SPEC_LEN), None),
            ),
            (
                INTRINSIC_FUN_MAP_IS_EMPTY,
                IntrinsicFunDef::move_fun(Some(INTRINSIC_FUN_MAP_SPEC_IS_EMPTY), None),
            ),
            (
                INTRINSIC_FUN_MAP_HAS_KEY,
                IntrinsicFunDef::move_fun(Some(INTRINSIC_FUN_MAP_SPEC_HAS_KEY), None),
            ),
            (
                INTRINSIC_FUN_MAP_DESTROY_EMPTY,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_DESTROY_EMPTY)),
            ),
            (
                INTRINSIC_FUN_MAP_DESTROY_UNCHECKED,
                IntrinsicFunDef::move_fun(None, None),
            ),
            (
                INTRINSIC_FUN_MAP_ADD_NO_OVERRIDE,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_ADD)),
            ),
            (
                INTRINSIC_FUN_MAP_ADD_OVERRIDE_IF_EXISTS,
                IntrinsicFunDef::move_fun(None, None),
            ),
            (
                INTRINSIC_FUN_MAP_UPSERT,
                IntrinsicFunDef::move_fun(None, None),
            ),
            (
                INTRINSIC_FUN_MAP_REMOVE_OR_NONE,
                IntrinsicFunDef::move_fun(None, None),
            ),
            (INTRINSIC_FUN_MAP_GET, IntrinsicFunDef::move_fun(None, None)),
            (
                INTRINSIC_FUN_MAP_BORROW_FRONT,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_EMPTY)),
            ),
            (
                INTRINSIC_FUN_MAP_BORROW_BACK,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_EMPTY)),
            ),
            (
                INTRINSIC_FUN_MAP_POP_FRONT,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_EMPTY)),
            ),
            (
                INTRINSIC_FUN_MAP_POP_BACK,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_EMPTY)),
            ),
            (
                INTRINSIC_FUN_MAP_FRONT_KEY,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_EMPTY)),
            ),
            (
                INTRINSIC_FUN_MAP_BACK_KEY,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_EMPTY)),
            ),
            (
                INTRINSIC_FUN_MAP_PREV_KEY,
                IntrinsicFunDef::move_fun(None, None),
            ),
            (
                INTRINSIC_FUN_MAP_NEXT_KEY,
                IntrinsicFunDef::move_fun(None, None),
            ),
            (
                INTRINSIC_FUN_MAP_KEYS,
                IntrinsicFunDef::move_fun(None, None),
            ),
            (
                INTRINSIC_FUN_MAP_TO_ORDERED_MAP,
                IntrinsicFunDef::move_fun(None, None),
            ),
            (
                INTRINSIC_FUN_MAP_VALUES,
                IntrinsicFunDef::move_fun(None, None),
            ),
            (
                INTRINSIC_FUN_MAP_TO_VEC_PAIR,
                IntrinsicFunDef::move_fun(None, None),
            ),
            (
                INTRINSIC_FUN_MAP_NEW_FROM,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_NEW_FROM)),
            ),
            (
                INTRINSIC_FUN_MAP_ADD_ALL,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_ADD_ALL)),
            ),
            (
                INTRINSIC_FUN_MAP_UPSERT_ALL,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_UPSERT_ALL)),
            ),
            (
                INTRINSIC_FUN_MAP_APPEND,
                IntrinsicFunDef::move_fun(None, None),
            ),
            (
                INTRINSIC_FUN_MAP_APPEND_DISJOINT,
                IntrinsicFunDef::move_fun(
                    None,
                    Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_APPEND_DISJOINT),
                ),
            ),
            (
                INTRINSIC_FUN_MAP_TRIM,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_TRIM)),
            ),
            (
                INTRINSIC_FUN_MAP_REPLACE_KEY_INPLACE,
                IntrinsicFunDef::move_fun(
                    None,
                    Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_REPLACE_KEY_INPLACE),
                ),
            ),
            (
                INTRINSIC_FUN_MAP_DEL_MUST_EXIST,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_DEL)),
            ),
            (
                INTRINSIC_FUN_MAP_DEL_RETURN_KEY,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_DEL)),
            ),
            (
                INTRINSIC_FUN_MAP_BORROW,
                IntrinsicFunDef::move_fun(
                    Some(INTRINSIC_FUN_MAP_SPEC_GET),
                    Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_BORROW),
                ),
            ),
            (
                INTRINSIC_FUN_MAP_BORROW_MUT,
                IntrinsicFunDef::move_fun(None, Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_BORROW)),
            ),
            (
                INTRINSIC_FUN_MAP_BORROW_MUT_WITH_DEFAULT,
                IntrinsicFunDef::move_fun(None, None),
            ),
            (
                INTRINSIC_FUN_MAP_BORROW_WITH_DEFAULT,
                IntrinsicFunDef::move_fun(Some(INTRINSIC_FUN_MAP_SPEC_GET), None),
            ),
            (
                INTRINSIC_FUN_MAP_ITER_BORROW_MUT,
                IntrinsicFunDef::move_fun(
                    None,
                    Some(INTRINSIC_FUN_MAP_SPEC_ABORTS_ITER_BORROW_MUT),
                ),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_ITER_BORROW_MUT,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_DESTROY_EMPTY,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_ADD,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_DEL,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_BORROW,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_EMPTY,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_ADD_ALL,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_NEW_FROM,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_APPEND_DISJOINT,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_TRIM,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_UPSERT_ALL,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_REPLACE_KEY_INPLACE,
                IntrinsicFunDef::spec_fun(),
            ),
            (
                INTRINSIC_FUN_MAP_SPEC_ABORTS_NEW_WITH_CONFIG,
                IntrinsicFunDef::spec_fun(),
            ),
        ])
    });

/// Pragmas accepted in a module specification block.
const MODULE_PRAGMAS: &[&str] = &[
    VERIFY_PRAGMA,
    VEREX_VERIFY_PRAGMA,
    HEARTBEATS_PRAGMA,
    EMITS_IS_STRICT_PRAGMA,
    EMITS_IS_PARTIAL_PRAGMA,
    ABORTS_IF_IS_STRICT_PRAGMA,
    ABORTS_IF_IS_PARTIAL_PRAGMA,
    INTRINSIC_PRAGMA,
    UNROLL_PRAGMA,
    INFERENCE_PRAGMA,
    INLINE_KEEP_ENTRY_STATE_ABORTS_PRAGMA,
    INLINE_OPT_IN_INVARIANTS_PRAGMA,
];

/// Pragmas accepted in a function specification block.
const FUNCTION_PRAGMAS: &[&str] = &[
    VERIFY_PRAGMA,
    VEREX_VERIFY_PRAGMA,
    HEARTBEATS_PRAGMA,
    TIMEOUT_PRAGMA,
    SEED_PRAGMA,
    SPLIT_VCS_BY_ASSERT_PRAGMA,
    VERIFY_DURATION_ESTIMATE_PRAGMA,
    INTRINSIC_PRAGMA,
    OPAQUE_PRAGMA,
    EMITS_IS_STRICT_PRAGMA,
    EMITS_IS_PARTIAL_PRAGMA,
    ABORTS_IF_IS_PARTIAL_PRAGMA,
    ABORTS_IF_IS_STRICT_PRAGMA,
    REQUIRES_IF_ABORTS_PRAGMA,
    ALWAYS_ABORTS_TEST_PRAGMA,
    ADDITION_OVERFLOW_UNCHECKED_PRAGMA,
    ASSUME_NO_ABORT_FROM_HERE_PRAGMA,
    EXPORT_ENSURES_PRAGMA,
    FRIEND_PRAGMA,
    DISABLE_INVARIANTS_IN_BODY_PRAGMA,
    DELEGATE_INVARIANTS_TO_CALLER_PRAGMA,
    BV_PARAM_PROP,
    BV_RET_PROP,
    BV_INTERNAL_PRAGMA,
    UNROLL_PRAGMA,
    INFERENCE_PRAGMA,
    INLINE_KEEP_ENTRY_STATE_ABORTS_PRAGMA,
    INLINE_OPT_IN_INVARIANTS_PRAGMA,
];

/// Pragmas accepted in a struct specification block, besides the associated
/// functions of an intrinsic map type.
const STRUCT_PRAGMAS: &[&str] = &[INTRINSIC_PRAGMA, BV_PARAM_PROP];

/// Pragmas accepted in a specification block of the given kind.
fn pragmas_for_block(target: &SpecBlockContext) -> &'static [&'static str] {
    use crate::builder::module_builder::SpecBlockContext::*;
    match target {
        Module => MODULE_PRAGMAS,
        Function(..) | FunctionCodeV2(.., Some(..)) => FUNCTION_PRAGMAS,
        Struct(..) => STRUCT_PRAGMAS,
        _ => &[],
    }
}

/// Pragmas accepted in a specification block of the given kind, sorted by name.
///
/// Reported alongside an invalid-pragma error so that a rejected name does not
/// have to be diagnosed by trial and error.
pub fn valid_pragmas_for_block(target: &SpecBlockContext) -> Vec<&'static str> {
    let mut names = pragmas_for_block(target).to_vec();
    names.sort_unstable();
    names
}

/// Checks whether a pragma is valid in a specific spec block.
pub fn is_pragma_valid_for_block(
    symbols: &SymbolPool,
    bag: &PropertyBag,
    target: &SpecBlockContext,
    pragma: &str,
) -> bool {
    use crate::builder::module_builder::SpecBlockContext::*;
    if pragmas_for_block(target).contains(&pragma) {
        return true;
    }
    // A struct block can in addition name the associated functions of an
    // intrinsic map type, provided it declares the type as such.
    matches!(target, Struct(..))
        && INTRINSIC_TYPE_MAP_ASSOC_FUNCTIONS.contains_key(pragma)
        && bag
            .get(&symbols.make(INTRINSIC_PRAGMA))
            .map(|v| match v {
                PropertyValue::Symbol(s) => symbols.string(*s).as_str() == INTRINSIC_TYPE_MAP,
                _ => false,
            })
            .unwrap_or(false)
}

/// Internal property attached to conditions if they are injected via an apply or a module
/// invariant.
pub const CONDITION_INJECTED_PROP: &str = "$injected";

/// Property which can be attached to conditions to make them exported into the VC context
/// even if they are injected.
pub const CONDITION_EXPORT_PROP: &str = "export";

/// Property which can be attached to a module invariant to make it global.
pub const CONDITION_GLOBAL_PROP: &str = "global";

/// Property which can be attached to a global invariant to mark it as not to be used as
/// an assumption in other verification steps. This can be used for invariants which are
/// nonoperational constraints on system behavior, i.e. the systems "works" whether the
/// invariant holds or not. Invariant marked as such are not assumed when
/// memory is accessed, but only in the pre-state of a memory update.
pub const CONDITION_ISOLATED_PROP: &str = "isolated";

/// Abstract property which can be used together with an opaque specification. An abstract
/// property is not verified against the implementation, but will be used for the
/// function's behavior in the application context. This allows to "override" the specification
/// with a more abstract version. In general we would need to prove the abstraction is
/// subsumed by the implementation, but this is currently not done.
pub const CONDITION_ABSTRACT_PROP: &str = "abstract";

/// Opposite to the abstract property.
pub const CONDITION_CONCRETE_PROP: &str = "concrete";

/// Property which indicates that an aborts_if should be assumed.
/// For callers of a function with such an aborts_if, the negation of the condition becomes
/// an assumption.
pub const CONDITION_ABORT_ASSUME_PROP: &str = "assume";

/// Property which indicates that an aborts_if should be asserted.
/// For callers of a function with such an aborts_if, the negation of the condition becomes
/// an assertion.
pub const CONDITION_ABORT_ASSERT_PROP: &str = "assert";

/// A property which can be attached to any condition to exclude it from verification. The
/// condition will still be type checked.
pub const CONDITION_DEACTIVATED_PROP: &str = "deactivated";

/// A property which marks a condition as inferred by the spec inference engine.
/// Values: `Bool(true)` for normal, `Symbol("vacuous")` for vacuously strong,
/// `Symbol("sathard")` for hard-to-solve quantifier patterns.
pub const CONDITION_INFERRED_PROP: &str = "inferred";

/// Symbol value for `inferred` property indicating a condition the derivation
/// cannot justify: an unconstrained quantifier variable, or state carried past
/// the havoc of a loop without an invariant. Such conditions are reported and
/// then dropped rather than published, since they may simply be false.
pub const CONDITION_INFERRED_VACUOUS: &str = "vacuous";

/// Symbol value for `inferred` property indicating a condition which holds but
/// is hard for SAT/SMT solvers (`exists` in `aborts_if`, `forall` in
/// `ensures`, or a dependency on an unverified callee's contract). Unlike
/// `vacuous` these are kept, since they are justified -- only expensive.
pub const CONDITION_INFERRED_SATHARD: &str = "sathard";

/// Symbol value for `inferred` property indicating conditions suggested by an
/// AI agent (e.g. loop invariants that the WP engine cannot derive).
pub const CONDITION_INFERRED_AGENT: &str = "agent";

/// A property which can be attached to an aborts_with to indicate that it should act as check
/// whether the function produces exactly the provided number of error codes.
pub const CONDITION_CHECK_ABORT_CODES_PROP: &str = "check";

/// A property that can be attached to a global invariant to indicate that it should be
/// enabled disabled by the disable_invariant_in_body pragma
pub const CONDITION_SUSPENDABLE_PROP: &str = "suspendable";

/// A property that can be attached to a loop invariant to indicate that the loop needs to
/// be unrolled to a certain depth, a typical relaxation in bounded model checking.
pub const CONDITION_UNROLL_PROP: &str = "unroll";

/// A property that can be attached to a loop invariant in the body of an inline
/// function. The invariant is part of the loop only in a function which sets
/// `pragma inline_opt_in_invariants` (see `INLINE_OPT_IN_INVARIANTS_PRAGMA`).
/// In every other function the body is expanded into, the invariant is removed.
pub const CONDITION_OPT_IN_PROP: &str = "opt_in";

/// A pragama defined in the spec block of a function or a struct
/// to explicitly specify which argument or field will be translated into a bv type in the boogie file
/// example: bv=b"0,1"
pub const BV_PARAM_PROP: &str = "bv";

/// A pragama defined in the spec block of a function
/// to explicitly specify which return value will be translated into a bv type in the boogie file
/// example: bv_ret=b"0,1"
pub const BV_RET_PROP: &str = "bv_ret";

/// A pragma declaring a function's bitwise representation internal: the body verifies
/// with bitvectors, while parameters, results and the contract are integers at the
/// boundary. Requires `pragma opaque`.
pub const BV_INTERNAL_PRAGMA: &str = "bv_internal";

/// A function which determines whether a property is valid for a given condition kind.
pub fn is_property_valid_for_condition(kind: &ConditionKind, prop: &str) -> bool {
    if matches!(
        prop,
        CONDITION_INJECTED_PROP
            | CONDITION_EXPORT_PROP
            | CONDITION_ABSTRACT_PROP
            | CONDITION_CONCRETE_PROP
            | CONDITION_DEACTIVATED_PROP
            | CONDITION_INFERRED_PROP
    ) {
        // Applicable everywhere.
        return true;
    }
    use crate::ast::ConditionKind::*;
    match kind {
        LoopInvariant => {
            matches!(prop, CONDITION_UNROLL_PROP | CONDITION_OPT_IN_PROP)
        },
        GlobalInvariant(..) | GlobalInvariantUpdate(..) => {
            matches!(
                prop,
                CONDITION_GLOBAL_PROP | CONDITION_ISOLATED_PROP | CONDITION_SUSPENDABLE_PROP
            )
        },
        SucceedsIf | AbortsIf => matches!(
            prop,
            CONDITION_ABORT_ASSERT_PROP | CONDITION_ABORT_ASSUME_PROP
        ),
        AbortsWith => matches!(prop, CONDITION_CHECK_ABORT_CODES_PROP),
        _ => {
            // every other condition can only take general properties
            false
        },
    }
}
