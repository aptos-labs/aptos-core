// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Names of well-known functions or attributes.
//!
//! This currently only contains those declarations used somewhere, not all well-known
//! declarations. It can be extended on the go.

use crate::{
    ast::{Exp, ExpData, Operation},
    exp_generator::ExpGenerator,
    intrinsics::{IntrinsicDecl, IterKeyField},
    model::{
        FunId, FunctionEnv, GlobalEnv, ModuleEnv, QualifiedId, QualifiedInstId, SpecFunId, StructId,
    },
    ty::Type,
};
use move_core_types::function::ClosureMask;
use num::BigInt;

/// Function identifying the name of an attribute which declares an
/// item to be part of test.
pub fn is_test_only_attribute_name(s: &str) -> bool {
    s == "test" || s == "test_only"
}

/// Function identifying the name of an attribute which declares an
/// item to be a test.
pub fn is_test_attribute_name(s: &str) -> bool {
    s == "test"
}

/// Function identifying the name of an attribute which declares an
/// item to be part of verification only.
pub fn is_verify_only_attribute_name(s: &str) -> bool {
    s == "verify_only"
}

pub const VECTOR_MODULE: &str = "vector";
pub const SIGNER_MODULE: &str = "signer";
pub const VECTOR_BORROW: &str = "vector::borrow";
pub const VECTOR_BORROW_MUT: &str = "vector::borrow_mut";
pub const BORROW_GLOBAL: &str = "borrow_global";
pub const BORROW_GLOBAL_MUT: &str = "borrow_global_mut";
pub const EVENT_EMIT_EVENT: &str = "event::emit_event";
pub const EVENT_EMIT: &str = "event::emit";
/// Functions in the std::vector module that are implemented as bytecode instructions.
pub const VECTOR_FUNCS_WITH_BYTECODE_INSTRS: &[&str] = &[
    "empty",
    "length",
    "borrow",
    "borrow_mut",
    "push_back",
    "pop_back",
    "destroy_empty",
    "swap",
];

/// Move-level `std::vector` functions whose bodies are replaced by procedures
/// from the Boogie prelude via `pragma intrinsic`.
pub const VECTOR_MOVE_INTRINSICS: &[&str] = &[
    "reverse",
    "reverse_slice",
    "append",
    "is_empty",
    "reverse_append",
    "trim",
    "trim_reverse",
    "contains",
    "index_of",
    "insert",
    "remove",
    "remove_value",
    "swap_remove",
    "rotate",
    "rotate_slice",
];

pub const CMP_MODULE: &str = "cmp";

pub const EVENT_MODULE: &str = "event";
pub const EVENT_HANDLE_STRUCT: &str = "EventHandle";
/// The field of an event handle which identifies its event stream, if the handle is a
/// struct.
pub const EVENT_HANDLE_STREAM_FIELD: &str = "guid";

pub const STRING_MODULE: &str = "string";
pub const STRING_UTILS_MODULE: &str = "string_utils";

pub const UTF8_FUNCTION_NAME: &str = "utf8";
pub const INTO_BYTES_FUNCTION_NAME: &str = "into_bytes";

pub const TYPE_NAME_MOVE: &str = "type_info::type_name";
pub const TYPE_NAME_SPEC: &str = "type_info::$type_name";
pub const TYPE_INFO_MOVE: &str = "type_info::type_of";
pub const TYPE_INFO_SPEC: &str = "type_info::$type_of";
pub const TYPE_SPEC_IS_STRUCT: &str = "type_info::spec_is_struct";
/// A native Move operation whose specification has the exact meaning of a
/// global resource-existence test.  Its special treatment is needed because
/// Move permits `exists<T>` only in the module which defines `T`, whereas
/// specifications are intentionally not subject to that visibility rule.
pub const OBJECT_SPEC_EXISTS_AT: &str = "object::spec_exists_at";

/// Whether the given spec function is [`OBJECT_SPEC_EXISTS_AT`], the one
/// spec function whose footprint is the memory of its own type parameter.
/// Callers of a spec function attribute that through
/// `SpecFunDecl::generic_used_memory`, which the spec rewriter seeds for
/// this declaration.
pub fn is_object_spec_exists_at(env: &GlobalEnv, fun: QualifiedId<SpecFunId>) -> bool {
    let module_env = env.get_module(fun.module_id);
    if env.get_extlib_address() != *module_env.get_name().addr() {
        return false;
    }
    let decl = module_env.get_spec_fun(fun.id);
    format!(
        "{}::{}",
        module_env.get_name().name().display(env.symbol_pool()),
        decl.name.display(env.symbol_pool()),
    ) == OBJECT_SPEC_EXISTS_AT
}

/// The resource memory a call to [`OBJECT_SPEC_EXISTS_AT`] reads, at the
/// call's instantiation. The declaration is bodyless and its footprint is
/// the memory of its own type parameter, which `SpecFunDecl::used_memory`
/// cannot name. Seeding `generic_used_memory` instead is not an option: it
/// would also widen the spec function's own Boogie signature, for which the
/// direct `$ResourceExists` translation supplies no argument. So the memory
/// is reported here, to the memory-usage computations that need it. `None`
/// when the call is not [`OBJECT_SPEC_EXISTS_AT`], or its instantiation is
/// not (yet) a concrete resource type.
pub fn object_spec_exists_at_memory(
    env: &GlobalEnv,
    fun: QualifiedId<SpecFunId>,
    inst: &[Type],
) -> Option<QualifiedInstId<StructId>> {
    if !is_object_spec_exists_at(env, fun) {
        return None;
    }
    let Some(Type::Struct(mid, sid, targs)) = inst.first().map(|ty| ty.skip_reference()) else {
        return None;
    };
    Some(mid.qualified_inst(*sid, targs.clone()))
}

/// NOTE: `type_info::type_name` and `type_name::get` are very similar.
/// The main difference (from a prover's perspective) include:
/// - formatting of an address (part of the struct name), and
/// - whether it is in `stdlib` or `extlib`.
pub const TYPE_NAME_GET_MOVE: &str = "type_name::get";
pub const TYPE_NAME_GET_SPEC: &str = "type_name::$get";

/// The well-known name of the first parameter of a method.
pub const RECEIVER_PARAM_NAME: &str = "self";

/// The well-known abort codes used by the compiler. These conform
/// to the error category standard as defined in
/// `../move-stdlib/sources/error.move` in the standard library. The lowest
/// three bytes represent the error category (one byte) and the reason (two bytes).
/// All compiler generated abort codes use category
/// `std::error::INTERNAL` (`0xB`). The upper five bytes
/// are populated with the lowest bytes of the sha256
/// of the string "Move 2 Abort Code".
const fn make_abort_code(reason: u16) -> u64 {
    let magic = 0xCA26CBD9BE; // sha256("Move 2 Abort code")
    (magic << 24) | (0xB << 16) | (reason as u64)
}

// Used when user omits an abort code in an `assert!`.
pub const UNSPECIFIED_ABORT_CODE: u64 = make_abort_code(0);

// Used when a runtime value falls through a match.
pub const INCOMPLETE_MATCH_ABORT_CODE: u64 = make_abort_code(1);

// Well known attributes
pub const PERSISTENT_ATTRIBUTE: &str = "persistent";
pub const MODULE_LOCK_ATTRIBUTE: &str = "module_lock";

/// Name of the generic element-fold recursion in `std::vector`'s spec
/// module, specialized by the element form of `folds_of`.
pub const VECTOR_SPEC_FOLD: &str = "spec_fold";
/// Name of the generic index-fold recursion in `std::vector`'s spec
/// module, specialized by the general form of `folds_of`.
pub const VECTOR_SPEC_FOLD_IDX: &str = "spec_fold_idx";
/// Name of the generic `map_ref` result recursion in `std::vector`.
pub const VECTOR_SPEC_MAP_REF: &str = "spec_map_ref";
/// Name of the generic `map_ref` abort recursion in `std::vector`.
pub const VECTOR_SPEC_MAP_REF_ABORTS: &str = "spec_map_ref_aborts";

/// Looks up `std::vector::spec_fold` (see [`VECTOR_SPEC_FOLD`]).
pub fn find_vector_spec_fold(env: &GlobalEnv) -> Option<QualifiedId<SpecFunId>> {
    find_std_vector_spec_fun(env, VECTOR_SPEC_FOLD)
}

/// Looks up `std::vector::spec_fold_idx` (see [`VECTOR_SPEC_FOLD_IDX`]).
pub fn find_vector_spec_fold_idx(env: &GlobalEnv) -> Option<QualifiedId<SpecFunId>> {
    find_std_vector_spec_fun(env, VECTOR_SPEC_FOLD_IDX)
}

fn find_std_vector_spec_fun(env: &GlobalEnv, name: &str) -> Option<QualifiedId<SpecFunId>> {
    let module_env = env.get_modules().find(|m| m.is_std_vector())?;
    find_spec_fun_in_module(&module_env, name)
}

/// Looks up a spec function of the given name in the given module. Used by
/// the `folds_of` resolution as the current-module fallback when
/// `std::vector` does not declare the fold recursions (e.g. in standalone
/// prover tests which declare their own).
pub fn find_spec_fun_in_module(
    module_env: &ModuleEnv,
    name: &str,
) -> Option<QualifiedId<SpecFunId>> {
    let name_sym = module_env.env.symbol_pool().make(name);
    let (fid, _) = module_env.get_spec_funs_of_name(name_sym).next()?;
    Some(module_env.get_id().qualified(*fid))
}

/// Whether the given *native* function is known to be free of global-memory
/// effects: a pure data operation which neither reads nor writes global
/// state (it may still abort). Used by the conservative memory-effect
/// analysis (`spec_derivation::fun_has_no_memory_effects`); natives outside
/// this whitelist are treated as having unknown effects (e.g.
/// `object::exists_at` reads global state).
///
/// The whitelist is by module: every native in these `std` modules operates
/// on its arguments only.
pub fn is_memory_free_native(fun_env: &FunctionEnv) -> bool {
    const MEMORY_FREE_NATIVE_MODULES: &[&str] =
        &["vector", "signer", "cmp", "bcs", "hash", "string", "mem"];
    MEMORY_FREE_NATIVE_MODULES
        .iter()
        .any(|name| fun_env.module_env.is_module_in_std(name))
}

/// Whether the given *native* function is known to apply no function value
/// and to write no global memory. Used by
/// `spec_derivation::UnknownEffectScan`, for which every native outside of
/// this list has unknown effects (for example the dispatch hooks of the
/// framework, which run a Move function selected at run time).
///
/// The criterion for an entry: the native (a) writes no Move global memory
/// other than through its reference arguments, and (b) neither calls back
/// into Move code, nor invokes a function value, nor dispatches on a type to
/// user code. Every entry is a native of a module at the standard address,
/// named one by one, and was checked against its implementation for (a) and
/// (b). A native is added here only after reading its implementation; a
/// native which a listed module gains later is not on the list. The criterion
/// is about writes and calls only: an entry may read global memory or the
/// state of the transaction. [`is_memory_free_native`] is the list of natives
/// which read no global state either.
///
/// - `vector`: `empty`, `length`, `borrow`, `borrow_mut`, `push_back`,
///   `pop_back`, `destroy_empty`, `swap` are vector instructions of the VM,
///   and `move_range` moves elements between its two vector arguments.
/// - `signer::borrow_address`, `mem::swap`, `cmp::compare`, the `bcs`, `hash`
///   and `string` natives, and the `aptos_hash` natives read (for
///   `mem::swap`: exchange) the values they are given. `cmp::compare` and the
///   `bcs` natives accept values which contain function values: they compare,
///   or serialize, the name and the captured values of one and never invoke
///   it.
/// - `from_bcs::from_bytes` and `util::from_bytes` deserialize the bytes they
///   are given into a new value; a function value in it is not invoked.
/// - `string_utils::native_format` / `native_format_list` and
///   `debug::native_print` / `native_stack_trace` render the value they are
///   given, the name and the captured values of a function value, or the call
///   stack; `native_print` writes to the output of the node only.
/// - `type_info::type_of` / `type_name` read the type argument;
///   `type_info::chain_id_internal` and the `transaction_context` natives read
///   the transaction. `generate_unique_address` and
///   `monotonically_increasing_counter_internal` are not listed: they advance
///   a counter of the transaction context.
/// - `create_signer::create_signer` makes a signer value for the address it
///   is given. `object::exists_at` reads whether a resource exists, and
///   `object::create_user_derived_object_address_impl` computes an address.
/// - `event::write_module_event_to_store` (behind `event::emit`) and
///   `event::write_to_event_store` (behind `event::emit_event`) serialize the
///   message, as the `bcs` natives do, and append it to the event store of
///   the transaction. The event store is not Move global memory; in a
///   specification only the `emits` condition of a function refers to it.
/// - The natives behind `table` access the table storage of the handle they
///   are given and nothing else.
/// - `aggregator_v2::try_add` / `try_sub` change the value of the aggregator
///   they are given (its field, or the delayed field its field names) and
///   nothing else. `is_at_least_impl`, `read`, `read_snapshot` and
///   `read_derived_string` read the value they are given. `create_aggregator`,
///   `create_unbounded_aggregator`, `snapshot`, `create_snapshot`,
///   `create_derived_string` and `derive_string_concat` make a new value,
///   which may name a new delayed field.
pub fn is_known_effect_free_native(fun_env: &FunctionEnv) -> bool {
    const CHECKED_NATIVES: &[(&str, &str)] = &[
        ("vector", "empty"),
        ("vector", "length"),
        ("vector", "borrow"),
        ("vector", "borrow_mut"),
        ("vector", "push_back"),
        ("vector", "pop_back"),
        ("vector", "destroy_empty"),
        ("vector", "swap"),
        ("vector", "move_range"),
        ("signer", "borrow_address"),
        ("mem", "swap"),
        ("cmp", "compare"),
        ("bcs", "to_bytes"),
        ("bcs", "serialized_size"),
        ("bcs", "constant_serialized_size"),
        ("hash", "sha2_256"),
        ("hash", "sha3_256"),
        ("string", "internal_check_utf8"),
        ("string", "internal_is_char_boundary"),
        ("string", "internal_sub_string"),
        ("string", "internal_index_of"),
        ("aptos_hash", "sip_hash"),
        ("aptos_hash", "keccak256"),
        ("aptos_hash", "sha2_512_internal"),
        ("aptos_hash", "sha3_512_internal"),
        ("aptos_hash", "ripemd160_internal"),
        ("aptos_hash", "blake2b_256_internal"),
        ("from_bcs", "from_bytes"),
        ("util", "from_bytes"),
        ("string_utils", "native_format"),
        ("string_utils", "native_format_list"),
        ("debug", "native_print"),
        ("debug", "native_stack_trace"),
        ("type_info", "type_of"),
        ("type_info", "type_name"),
        ("type_info", "chain_id_internal"),
        ("transaction_context", "get_txn_hash"),
        ("transaction_context", "get_script_hash"),
        ("transaction_context", "sender_internal"),
        ("transaction_context", "secondary_signers_internal"),
        ("transaction_context", "gas_payer_internal"),
        ("transaction_context", "max_gas_amount_internal"),
        ("transaction_context", "gas_unit_price_internal"),
        ("transaction_context", "chain_id_internal"),
        ("transaction_context", "entry_function_payload_internal"),
        ("transaction_context", "multisig_payload_internal"),
        ("transaction_context", "is_encrypted_txn_internal"),
        ("transaction_context", "is_orderless_txn_internal"),
        ("transaction_context", "is_multisig_payload_txn_internal"),
        ("create_signer", "create_signer"),
        ("object", "exists_at"),
        ("object", "create_user_derived_object_address_impl"),
        ("event", "write_module_event_to_store"),
        ("event", "write_to_event_store"),
        ("table", "new_table_handle"),
        ("table", "add_box"),
        ("table", "borrow_box"),
        ("table", "borrow_box_mut"),
        ("table", "contains_box"),
        ("table", "remove_box"),
        ("table", "destroy_empty_box"),
        ("table", "drop_unchecked_box"),
        ("aggregator_v2", "try_add"),
        ("aggregator_v2", "try_sub"),
        ("aggregator_v2", "is_at_least_impl"),
        ("aggregator_v2", "read"),
        ("aggregator_v2", "read_snapshot"),
        ("aggregator_v2", "read_derived_string"),
        ("aggregator_v2", "create_aggregator"),
        ("aggregator_v2", "create_unbounded_aggregator"),
        ("aggregator_v2", "snapshot"),
        ("aggregator_v2", "create_snapshot"),
        ("aggregator_v2", "create_derived_string"),
        ("aggregator_v2", "derive_string_concat"),
    ];
    if !fun_env.is_native() {
        return false;
    }
    let name = fun_env.get_name_str();
    CHECKED_NATIVES
        .iter()
        .any(|(module, fun)| fun_env.module_env.is_module_in_std(module) && name == *fun)
}

/// Whether the functions of the given module which the prover encodes from
/// an intrinsic model instead of their bodies are taken to do what the model
/// says. Used by `spec_derivation::UnknownEffectScan`, for which a
/// model-encoded function of any other module has unknown effects, whatever
/// its body is: nothing relates the body to the model.
///
/// Listed are the intrinsic data structures of the standard libraries at
/// the standard address. Their models are trusted by the prover in general:
/// every proof about code which uses them rests on them, with or without
/// this scan. A user-declared intrinsic is not listed.
pub fn is_trusted_model_module(module_env: &ModuleEnv) -> bool {
    const TRUSTED_MODEL_MODULES: &[&str] = &[
        "vector",
        "table",
        "table_with_length",
        "simple_map",
        "smart_table",
        "ordered_map",
        "big_ordered_map",
        "aggregator_v2",
    ];
    TRUSTED_MODEL_MODULES
        .iter()
        .any(|name| module_env.is_module_in_std(name))
}

/// Whether the Boogie prelude defines a concrete `$` spec function for this
/// native Move function. Bodyless native companions are safe as direct spec
/// calls only for this closed set; all other native companions must remain
/// behavioral and uninterpreted.
pub fn is_boogie_prelude_spec_native(fun_env: &FunctionEnv) -> bool {
    is_std_function_in(fun_env, PRELUDE_SPEC_NATIVES)
}

/// The natives [`is_boogie_prelude_spec_native`] names. `cmp::compare`'s
/// `$compare` is defined by the Aptos natives template, which every package
/// with `std::cmp` uses.
pub const PRELUDE_SPEC_NATIVES: &[(&str, &[&str])] = &[
    (VECTOR_MODULE, &[
        "empty",
        "push_back",
        "length",
        "borrow",
        "borrow_mut",
        "swap",
    ]),
    ("bcs", &["to_bytes"]),
    ("from_bcs", &["from_bytes"]),
    ("hash", &["sha2_256", "sha3_256"]),
    (SIGNER_MODULE, &["borrow_address"]),
    (CMP_MODULE, &["compare"]),
];

/// Whether the prover's model of this native never aborts: its Boogie
/// procedure has no abort.
pub fn is_non_aborting_prelude_native(fun_env: &FunctionEnv) -> bool {
    fun_env.is_native_or_intrinsic() && is_std_function_in(fun_env, NON_ABORTING_PRELUDE_NATIVES)
}

/// The natives [`is_non_aborting_prelude_native`] names.
pub const NON_ABORTING_PRELUDE_NATIVES: &[(&str, &[&str])] = &[
    ("bcs", &["to_bytes"]),
    ("hash", &["sha2_256", "sha3_256"]),
    (SIGNER_MODULE, &["borrow_address"]),
    (CMP_MODULE, &["compare"]),
];

fn is_std_function_in(fun_env: &FunctionEnv, module_functions: &[(&str, &[&str])]) -> bool {
    let fun_name = fun_env.get_name_str();
    module_functions.iter().any(|(module, functions)| {
        fun_env.module_env.is_module_in_std(module) && functions.contains(&fun_name.as_str())
    })
}

/// Whether the Boogie prelude implements this `pragma intrinsic` function.
///
/// `pragma intrinsic` says the prover implements the function itself, so the
/// backend emits no body for it and a call site translates to a procedure the
/// prelude is expected to declare. The built-in prelude mocks out `vector` and
/// `event`, while Aptos's custom-native prelude implements `aggregator` and
/// `aggregator_v2`.
/// A native intrinsic is prelude-backed by construction. A function carrying
/// the pragma outside those modules has no implementation anywhere, and a call
/// to it would name a procedure that is never declared.
///
/// The modules mirror the `$1_<module>_<name>` procedure templates in
/// `src/prelude/native.bpl`, `src/prelude/prelude.bpl`, and the configured
/// Aptos `aptos-natives.bpl` template.
pub fn is_boogie_prelude_intrinsic(fun_env: &FunctionEnv) -> bool {
    const PRELUDE_INTRINSIC_MODULES: &[&str] =
        &[VECTOR_MODULE, EVENT_MODULE, "aggregator", "aggregator_v2"];
    PRELUDE_INTRINSIC_MODULES
        .iter()
        .any(|module| fun_env.module_env.is_module_in_std(module))
}

/// True when `fun_name` is the bare name of a `std::vector` function whose
/// behavior is expressible directly in the spec language and therefore
/// should not be the target of a behavioral predicate (`aborts_of`,
/// `requires_of`, `result_of`, `ensures_of`).
///
/// This covers the bytecode-instruction natives in
/// [`VECTOR_FUNCS_WITH_BYTECODE_INSTRS`], every Move-level prover intrinsic in
/// [`VECTOR_MOVE_INTRINSICS`], the prelude-backed `move_range` native, and
/// `singleton`, whose existing exact source contract has the same direct WP.
pub(crate) fn is_special_vector_bp_fun_name(fun_name: &str) -> bool {
    VECTOR_FUNCS_WITH_BYTECODE_INSTRS.contains(&fun_name)
        || VECTOR_MOVE_INTRINSICS.contains(&fun_name)
        || matches!(fun_name, "move_range" | "singleton")
}

/// If `fun_exp` is a closure with no captured arguments targeting a special
/// `std::vector` function (see [`is_special_vector_bp_fun_name`]), returns
/// the function's bare name and the closure node's type instantiation.
///
/// Used by the simplifier to rewrite inferred BPs into direct spec
/// expressions, and by the model builder to reject user-written BPs over
/// the same set of functions.
pub fn match_special_vector_bp_target(
    env: &GlobalEnv,
    fun_exp: &Exp,
) -> Option<(String, Vec<crate::ty::Type>)> {
    let ExpData::Call(node_id, Operation::Closure(mid, fid, mask), _captured) = fun_exp.as_ref()
    else {
        return None;
    };
    if *mask != ClosureMask::empty() {
        return None;
    }
    // Use non-panicking lookup: when this is invoked from inside the model
    // builder, the closure target may refer to a module that is itself in
    // the process of being built and is not yet registered in `module_data`.
    let fun_env = env.get_function_opt(mid.qualified(*fid))?;
    if !fun_env.module_env.is_std_vector() {
        return None;
    }
    let fun_name = env.symbol_pool().string(fun_env.get_name()).to_string();
    if !is_special_vector_bp_fun_name(&fun_name) {
        return None;
    }
    Some((fun_name, env.get_node_instantiation(*node_id)))
}

/// Weakest-precondition description of an intrinsic callee: a `std::vector`
/// function (see [`vector_intrinsic_wp`]) or an intrinsic-map mutator (see
/// [`map_intrinsic_wp`]).
///
/// `outputs` lists the value-level outputs of the call in this order:
///   1. explicit results (per the function's declared return type);
///   2. post-states for each `&mut` argument, in argument-position order.
///
/// `aborts` is the abort condition over the call's pre-state argument
/// expressions. Substitutions never need `Operation::Old` wrapping — the
/// arguments passed in are pre-state by construction.
pub struct IntrinsicWp {
    pub aborts: Exp,
    pub outputs: Vec<Exp>,
}

/// Returns the WP description for a recognized `std::vector` callee, or
/// `None` if the callee is not in the special set (see
/// [`is_special_vector_bp_fun_name`]).
///
/// `args` are the pre-state argument expressions in source order.
/// `output_types` are the desired type tags for each entry in `outputs`,
/// matching the dest-temp / post-state-temp types at the caller. Tagging
/// outputs with the dest types (rather than the operator's "natural" type
/// — e.g. `Operation::Len` returns `Num` but `vector::length` is `u64`)
/// keeps the simplifier's type-bound reasoning aligned with the dest
/// type, avoiding spurious antecedents like `0 <= len(v)`.
pub fn vector_intrinsic_wp<'env, G: ExpGenerator<'env>>(
    env: &GlobalEnv,
    g: &G,
    fun_qid: QualifiedId<FunId>,
    type_inst: &[Type],
    args: &[Exp],
    output_types: &[Type],
) -> Option<IntrinsicWp> {
    let fun_env = env.get_function_opt(fun_qid)?;
    if !fun_env.module_env.is_std_vector() {
        return None;
    }
    let fun_name = env.symbol_pool().string(fun_env.get_name()).to_string();
    if !is_special_vector_bp_fun_name(&fun_name) {
        return None;
    }
    let elem_ty = type_inst.first().cloned().unwrap_or(Type::Error);
    let vec_ty = Type::Vector(Box::new(elem_ty.clone()));
    let zero = || g.mk_num_const(BigInt::from(0));
    let one = || g.mk_num_const(BigInt::from(1));
    let arg = |i: usize| args.get(i).cloned();
    let typed = |i: usize, op: Operation, op_args: Vec<Exp>| -> Exp {
        g.mk_call(&output_types[i], op, op_args)
    };

    Some(match fun_name.as_str() {
        "empty" => IntrinsicWp {
            aborts: g.mk_bool_const(false),
            outputs: vec![g.mk_call_with_inst(
                &output_types[0],
                vec![elem_ty.clone()],
                Operation::EmptyVec,
                vec![],
            )],
        },
        "length" => {
            let v = arg(0)?;
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![typed(0, Operation::Len, vec![v])],
            }
        },
        "borrow" => {
            let v = arg(0)?;
            let i = arg(1)?;
            IntrinsicWp {
                aborts: g.mk_not(g.mk_in_range_vec(v.clone(), i.clone())),
                outputs: vec![typed(0, Operation::Index, vec![v, i])],
            }
        },
        // borrow_mut returns (&mut T, post-state v); v is unchanged.
        "borrow_mut" => {
            let v = arg(0)?;
            let i = arg(1)?;
            IntrinsicWp {
                aborts: g.mk_not(g.mk_in_range_vec(v.clone(), i.clone())),
                outputs: vec![typed(0, Operation::Index, vec![v.clone(), i]), v],
            }
        },
        "push_back" => {
            let v = arg(0)?;
            let e = arg(1)?;
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![g.mk_concat_vec(v, g.mk_single_vec(e, &elem_ty), &vec_ty)],
            }
        },
        "pop_back" => {
            let v = arg(0)?;
            let len_minus_one = g.mk_num_sub(g.mk_len(v.clone()), one());
            let last = typed(0, Operation::Index, vec![v.clone(), len_minus_one.clone()]);
            let prefix = g.mk_slice(v.clone(), zero(), len_minus_one, &vec_ty);
            IntrinsicWp {
                aborts: g.mk_eq(g.mk_len(v), zero()),
                outputs: vec![last, prefix],
            }
        },
        "destroy_empty" => {
            let v = arg(0)?;
            IntrinsicWp {
                aborts: g.mk_bool_call(Operation::Neq, vec![g.mk_len(v), zero()]),
                outputs: vec![],
            }
        },
        "swap" => {
            let v = arg(0)?;
            let i = arg(1)?;
            let j = arg(2)?;
            IntrinsicWp {
                aborts: g.mk_or(
                    g.mk_not(g.mk_in_range_vec(v.clone(), i.clone())),
                    g.mk_not(g.mk_in_range_vec(v.clone(), j.clone())),
                ),
                outputs: vec![g.mk_swap_post(v, i, j, &elem_ty, &vec_ty)],
            }
        },
        "singleton" => {
            let e = arg(0)?;
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![g.mk_call_with_inst(
                    &output_types[0],
                    vec![elem_ty.clone()],
                    Operation::SingleVec,
                    vec![e],
                )],
            }
        },
        // is_empty(v): the intrinsic Boogie procedure returns exactly
        // `len(v) == 0` and has no aborting path. Keep that meaning internal
        // to WP rather than manufacturing a source-level spec block for the
        // intrinsic itself.
        "is_empty" => {
            let v = arg(0)?;
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![g.mk_eq(g.mk_len(v), zero())],
            }
        },
        "reverse" => {
            let v = arg(0)?;
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![g.mk_reverse_vec(v, &vec_ty)],
            }
        },
        "reverse_slice" => {
            let v = arg(0)?;
            let left = arg(1)?;
            let right = arg(2)?;
            let trivial = g.mk_bool_call(Operation::Le, vec![
                right.clone(),
                g.mk_num_add(left.clone(), one()),
            ]);
            let prefix = g.mk_slice(v.clone(), zero(), left.clone(), &vec_ty);
            let middle = g.mk_reverse_vec(
                g.mk_slice(v.clone(), left.clone(), right.clone(), &vec_ty),
                &vec_ty,
            );
            let suffix = g.mk_slice(v.clone(), right.clone(), g.mk_len(v.clone()), &vec_ty);
            let reversed =
                g.mk_concat_vec(prefix, g.mk_concat_vec(middle, suffix, &vec_ty), &vec_ty);
            let output = g.mk_ite(
                trivial.as_ref().clone(),
                v.as_ref().clone(),
                reversed.as_ref().clone(),
            );
            IntrinsicWp {
                // The implementation reaches no indexed swap for a range of
                // zero or one element, and therefore performs no bounds check.
                aborts: g.mk_or(
                    g.mk_bool_call(Operation::Gt, vec![left.clone(), right.clone()]),
                    g.mk_and(
                        g.mk_bool_call(Operation::Gt, vec![
                            right.clone(),
                            g.mk_num_add(left, one()),
                        ]),
                        g.mk_bool_call(Operation::Gt, vec![right, g.mk_len(v)]),
                    ),
                ),
                outputs: vec![output],
            }
        },
        "reverse_append" => {
            let v = arg(0)?;
            let other = arg(1)?;
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![g.mk_concat_vec(v, g.mk_reverse_vec(other, &vec_ty), &vec_ty)],
            }
        },
        "trim" | "trim_reverse" => {
            let v = arg(0)?;
            let new_len = arg(1)?;
            let removed = g.mk_slice(v.clone(), new_len.clone(), g.mk_len(v.clone()), &vec_ty);
            let result = if fun_name == "trim_reverse" {
                g.mk_reverse_vec(removed, &vec_ty)
            } else {
                removed
            };
            let retained = g.mk_slice(v.clone(), zero(), new_len.clone(), &vec_ty);
            IntrinsicWp {
                aborts: g.mk_bool_call(Operation::Gt, vec![new_len, g.mk_len(v)]),
                outputs: vec![result, retained],
            }
        },
        "contains" => {
            let v = arg(0)?;
            let e = arg(1)?;
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![g.mk_call_with_inst(
                    &output_types[0],
                    vec![elem_ty.clone()],
                    Operation::ContainsVec,
                    vec![v, e],
                )],
            }
        },
        // index_of returns `(true, i)` for the smallest `i` with `v[i] == e`,
        // or `(false, 0)` if `e` is not contained (see `$1.vector.index_of`
        // in the Boogie prelude, which the intrinsic is verified against).
        "index_of" => {
            let v = arg(0)?;
            let e = arg(1)?;
            let contains = g.mk_contains_vec(v.clone(), e.clone(), &elem_ty);
            let index = g.mk_call_with_inst(
                &output_types[1],
                vec![elem_ty.clone()],
                Operation::IndexOfVec,
                vec![v, e],
            );
            let index_or_zero = g.mk_ite(
                contains.as_ref().clone(),
                index.as_ref().clone(),
                zero().as_ref().clone(),
            );
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![contains, index_or_zero],
            }
        },
        // swap_remove(v, i) returns v[i] and swaps the last element into its
        // place: post-state `update(v, i, v[len(v)-1])[0..len(v)-1]`.
        "swap_remove" => {
            let v = arg(0)?;
            let i = arg(1)?;
            let len_minus_one = g.mk_num_sub(g.mk_len(v.clone()), one());
            let last = g.mk_index(v.clone(), len_minus_one.clone(), &elem_ty);
            let swapped = g.mk_update_vec(v.clone(), i.clone(), last, &vec_ty);
            let removed = g.mk_slice(swapped, zero(), len_minus_one, &vec_ty);
            IntrinsicWp {
                aborts: g.mk_not(g.mk_in_range_vec(v.clone(), i.clone())),
                outputs: vec![typed(0, Operation::Index, vec![v, i]), removed],
            }
        },
        // append(v, other): post-state `concat(v, other)`; never aborts.
        "append" => {
            let v = arg(0)?;
            let other = arg(1)?;
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![g.mk_concat_vec(v, other, &vec_ty)],
            }
        },
        "remove_value" => {
            let v = arg(0)?;
            let e = arg(1)?;
            let contains = g.mk_contains_vec(v.clone(), e.clone(), &elem_ty);
            let index = g.mk_call_with_inst(
                &Type::Primitive(crate::ty::PrimitiveType::Num),
                vec![elem_ty.clone()],
                Operation::IndexOfVec,
                vec![v.clone(), e],
            );
            let removed_element = g.mk_index(v.clone(), index.clone(), &elem_ty);
            let result_if_found = g.mk_single_vec(removed_element, &elem_ty);
            let result = g.mk_ite(
                contains.as_ref().clone(),
                result_if_found.as_ref().clone(),
                g.mk_empty_vec(&elem_ty).as_ref().clone(),
            );
            let prefix = g.mk_slice(v.clone(), zero(), index.clone(), &vec_ty);
            let suffix = g.mk_slice(
                v.clone(),
                g.mk_num_add(index, one()),
                g.mk_len(v.clone()),
                &vec_ty,
            );
            let removed = g.mk_concat_vec(prefix, suffix, &vec_ty);
            let post = g.mk_ite(
                contains.as_ref().clone(),
                removed.as_ref().clone(),
                v.as_ref().clone(),
            );
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![result, post],
            }
        },
        // remove(v, i) returns v[i] and shifts the suffix down:
        // post-state `concat(v[0..i], v[i+1..len(v)])`.
        "remove" => {
            let v = arg(0)?;
            let i = arg(1)?;
            let prefix = g.mk_slice(v.clone(), zero(), i.clone(), &vec_ty);
            let suffix = g.mk_slice(
                v.clone(),
                g.mk_num_add(i.clone(), one()),
                g.mk_len(v.clone()),
                &vec_ty,
            );
            IntrinsicWp {
                aborts: g.mk_not(g.mk_in_range_vec(v.clone(), i.clone())),
                outputs: vec![
                    typed(0, Operation::Index, vec![v, i]),
                    g.mk_concat_vec(prefix, suffix, &vec_ty),
                ],
            }
        },
        // insert(v, i, e) shifts the suffix up: aborts if `i > len(v)`;
        // post-state `concat(concat(v[0..i], vec(e)), v[i..len(v)])`.
        "insert" => {
            let v = arg(0)?;
            let i = arg(1)?;
            let e = arg(2)?;
            let prefix = g.mk_slice(v.clone(), zero(), i.clone(), &vec_ty);
            let suffix = g.mk_slice(v.clone(), i.clone(), g.mk_len(v.clone()), &vec_ty);
            let with_elem = g.mk_concat_vec(prefix, g.mk_single_vec(e, &elem_ty), &vec_ty);
            IntrinsicWp {
                aborts: g.mk_bool_call(Operation::Gt, vec![i, g.mk_len(v)]),
                outputs: vec![g.mk_concat_vec(with_elem, suffix, &vec_ty)],
            }
        },
        "rotate" => {
            let v = arg(0)?;
            let rot = arg(1)?;
            let len = g.mk_len(v.clone());
            let left = g.mk_slice(v.clone(), zero(), rot.clone(), &vec_ty);
            let right = g.mk_slice(v.clone(), rot.clone(), len.clone(), &vec_ty);
            IntrinsicWp {
                aborts: g.mk_bool_call(Operation::Gt, vec![rot.clone(), len.clone()]),
                outputs: vec![
                    typed(0, Operation::Sub, vec![len, rot]),
                    g.mk_concat_vec(right, left, &vec_ty),
                ],
            }
        },
        "rotate_slice" => {
            let v = arg(0)?;
            let left = arg(1)?;
            let rot = arg(2)?;
            let right = arg(3)?;
            let prefix = g.mk_slice(v.clone(), zero(), left.clone(), &vec_ty);
            let mid_left = g.mk_slice(v.clone(), left.clone(), rot.clone(), &vec_ty);
            let mid_right = g.mk_slice(v.clone(), rot.clone(), right.clone(), &vec_ty);
            let suffix = g.mk_slice(v.clone(), right.clone(), g.mk_len(v.clone()), &vec_ty);
            let middle = g.mk_concat_vec(mid_right, mid_left, &vec_ty);
            let post = g.mk_concat_vec(prefix, g.mk_concat_vec(middle, suffix, &vec_ty), &vec_ty);
            let nontrivial = g.mk_bool_call(Operation::Gt, vec![
                right.clone(),
                g.mk_num_add(left.clone(), one()),
            ]);
            let output = g.mk_ite(
                nontrivial.as_ref().clone(),
                post.as_ref().clone(),
                v.as_ref().clone(),
            );
            IntrinsicWp {
                aborts: g.mk_or_n(vec![
                    g.mk_bool_call(Operation::Gt, vec![left.clone(), rot.clone()]),
                    g.mk_bool_call(Operation::Gt, vec![rot.clone(), right.clone()]),
                    g.mk_and(
                        nontrivial,
                        g.mk_bool_call(Operation::Gt, vec![right.clone(), g.mk_len(v)]),
                    ),
                ]),
                outputs: vec![
                    typed(0, Operation::Add, vec![left, g.mk_num_sub(right, rot)]),
                    output,
                ],
            }
        },
        "move_range" => {
            let from = arg(0)?;
            let removal_position = arg(1)?;
            let length = arg(2)?;
            let to = arg(3)?;
            let insert_position = arg(4)?;
            let removal_end = g.mk_num_add(removal_position.clone(), length);
            let moved = g.mk_slice(
                from.clone(),
                removal_position.clone(),
                removal_end.clone(),
                &vec_ty,
            );
            let from_post = g.mk_concat_vec(
                g.mk_slice(from.clone(), zero(), removal_position, &vec_ty),
                g.mk_slice(
                    from.clone(),
                    removal_end.clone(),
                    g.mk_len(from.clone()),
                    &vec_ty,
                ),
                &vec_ty,
            );
            let to_post = g.mk_concat_vec(
                g.mk_slice(to.clone(), zero(), insert_position.clone(), &vec_ty),
                g.mk_concat_vec(
                    moved,
                    g.mk_slice(
                        to.clone(),
                        insert_position.clone(),
                        g.mk_len(to.clone()),
                        &vec_ty,
                    ),
                    &vec_ty,
                ),
                &vec_ty,
            );
            IntrinsicWp {
                aborts: g.mk_or(
                    g.mk_bool_call(Operation::Gt, vec![removal_end, g.mk_len(from)]),
                    g.mk_bool_call(Operation::Gt, vec![insert_position, g.mk_len(to)]),
                ),
                outputs: vec![from_post, to_post],
            }
        },
        _ => return None,
    })
}

/// Calls the spec function `sf_qid` instantiated with `inst`, marking it used
/// (transitively), or `None` when the arity does not match.
fn mk_spec_fun_call<'env, G: ExpGenerator<'env>>(
    env: &GlobalEnv,
    g: &G,
    sf_qid: QualifiedId<SpecFunId>,
    inst: &[Type],
    call_args: Vec<Exp>,
) -> Option<Exp> {
    let sf_decl = env.get_spec_fun(sf_qid);
    if sf_decl.params.len() != call_args.len() || sf_decl.type_params.len() != inst.len() {
        return None;
    }
    let result_ty = sf_decl.result_type.instantiate(inst);
    env.add_used_spec_fun_transitive(sf_qid);
    Some(g.mk_call_with_inst(
        &result_ty,
        inst.to_vec(),
        Operation::SpecFunction(
            sf_qid.module_id,
            sf_qid.id,
            crate::ast::MemoryRange::default(),
        ),
        call_args,
    ))
}

/// The abort condition of an intrinsic-map function over its pre-state
/// arguments, as the prover's map model defines it: the declared
/// abort-condition spec function when the map type binds one, otherwise the
/// condition of the function's role in the model (the templates in
/// `boogie-backend/src/prelude/native.bpl`), phrased over the map type's
/// membership and emptiness spec functions; `false` for a role which never
/// aborts. `None` when the function is no map intrinsic or its condition
/// cannot be phrased with what the map type binds.
pub fn map_intrinsic_aborts<'env, G: ExpGenerator<'env>>(
    env: &GlobalEnv,
    g: &G,
    fun_qid: QualifiedId<FunId>,
    type_inst: &[Type],
    args: &[Exp],
) -> Option<Exp> {
    use crate::pragmas::{
        INTRINSIC_FUN_MAP_SPEC_ABORTS_ADD, INTRINSIC_FUN_MAP_SPEC_ABORTS_BORROW,
        INTRINSIC_FUN_MAP_SPEC_ABORTS_DEL, INTRINSIC_FUN_MAP_SPEC_ABORTS_DESTROY_EMPTY,
        INTRINSIC_FUN_MAP_SPEC_ABORTS_EMPTY, INTRINSIC_FUN_MAP_SPEC_ABORTS_ITER_BORROW_MUT,
        INTRINSIC_FUN_MAP_SPEC_HAS_KEY, INTRINSIC_FUN_MAP_SPEC_IS_EMPTY,
        INTRINSIC_FUN_MAP_SPEC_LEN,
    };
    let intrinsics = env.get_intrinsics();
    let decl = intrinsics.get_decl_for_move_fun(&fun_qid)?;
    if intrinsics.is_non_aborting_move_fun(&fun_qid) {
        return Some(g.mk_bool_const(false));
    }
    if let Some(abort_fun) = intrinsics.get_abort_spec_fun_for_move_fun(&fun_qid) {
        return mk_spec_fun_call(env, g, abort_fun, type_inst, args.to_vec());
    }
    let role = env
        .symbol_pool()
        .string(intrinsics.abort_role_for_move_fun(&fun_qid)?);
    let role_call = |name: &str, call_args: Vec<Exp>| -> Option<Exp> {
        mk_spec_fun_call(
            env,
            g,
            decl.lookup_spec_fun(env, name)?,
            type_inst,
            call_args,
        )
    };
    let arg = |i: usize| args.get(i).cloned();
    let has_key = || role_call(INTRINSIC_FUN_MAP_SPEC_HAS_KEY, vec![arg(0)?, arg(1)?]);
    let is_empty = || role_call(INTRINSIC_FUN_MAP_SPEC_IS_EMPTY, vec![arg(0)?]);
    match role.as_str() {
        INTRINSIC_FUN_MAP_SPEC_ABORTS_ADD => has_key(),
        INTRINSIC_FUN_MAP_SPEC_ABORTS_DEL | INTRINSIC_FUN_MAP_SPEC_ABORTS_BORROW => {
            Some(g.mk_not(has_key()?))
        },
        INTRINSIC_FUN_MAP_SPEC_ABORTS_EMPTY => is_empty(),
        INTRINSIC_FUN_MAP_SPEC_ABORTS_DESTROY_EMPTY => Some(g.mk_not(is_empty()?)),
        // The end iterator, or a key not in the map resp. a position out of
        // range.
        INTRINSIC_FUN_MAP_SPEC_ABORTS_ITER_BORROW_MUT => {
            let (it, m) = (arg(0)?, arg(1)?);
            let (field, payload) = map_iter_payload(env, g, decl, &it)?;
            let at_end =
                g.mk_not(g.mk_variant_test(&env.get_struct(field.iter_type), field.variant, it));
            let missing = if field.is_position {
                g.mk_bool_call(Operation::Ge, vec![
                    payload,
                    role_call(INTRINSIC_FUN_MAP_SPEC_LEN, vec![m])?,
                ])
            } else {
                g.mk_not(role_call(INTRINSIC_FUN_MAP_SPEC_HAS_KEY, vec![m, payload])?)
            };
            Some(g.mk_or(at_end, missing))
        },
        _ => None,
    }
}

/// The iterator field of the map's `map_iter_borrow_mut` binding and its
/// selection from the iterator `it`: the key of a keyed iterator, the
/// position of a position-based one.
fn map_iter_payload<'env, G: ExpGenerator<'env>>(
    env: &GlobalEnv,
    g: &G,
    decl: &IntrinsicDecl,
    it: &Exp,
) -> Option<(IterKeyField, Exp)> {
    let field = decl.iter_key_field(env)?.ok()?;
    let Type::Struct(mid, sid, iter_inst) =
        env.get_node_type(it.node_id()).skip_reference().clone()
    else {
        return None;
    };
    if mid.qualified(sid) != field.iter_type {
        return None;
    }
    let iter_env = env.get_struct(field.iter_type);
    let selected = g.mk_field_select(&iter_env.get_field(field.field), &iter_inst, it.clone());
    Some((field, selected))
}

/// The entry a call to a reference-returning intrinsic borrows mutably:
/// `vector::borrow_mut`, or an intrinsic-map function bound to
/// `map_borrow_mut`, `map_borrow_mut_with_default` or `map_iter_borrow_mut`.
/// All parts are over the call's pre-state arguments. A write through the
/// returned reference replaces the entry at `index` of the container (see
/// [`container_write`]).
pub struct IntrinsicBorrow {
    pub aborts: Exp,
    /// The value of the borrowed entry.
    pub value: Exp,
    /// The container after the call: unchanged, except that
    /// `map_borrow_mut_with_default` adds the default entry for a missing
    /// key.
    pub container: Exp,
    /// The vector index or map key of the borrowed entry.
    pub index: Exp,
}

/// Returns the [`IntrinsicBorrow`] of a call to `fun_qid`, or `None` when
/// the function is no such intrinsic or the map type does not bind what its
/// model needs. Mirrors the templates in `boogie-backend/src/prelude`.
pub fn intrinsic_borrow_mut<'env, G: ExpGenerator<'env>>(
    env: &GlobalEnv,
    g: &G,
    fun_qid: QualifiedId<FunId>,
    type_inst: &[Type],
    args: &[Exp],
) -> Option<IntrinsicBorrow> {
    use crate::pragmas::{
        INTRINSIC_FUN_MAP_BORROW_MUT, INTRINSIC_FUN_MAP_BORROW_MUT_WITH_DEFAULT,
        INTRINSIC_FUN_MAP_ITER_BORROW_MUT, INTRINSIC_FUN_MAP_SPEC_GET,
        INTRINSIC_FUN_MAP_SPEC_HAS_KEY, INTRINSIC_FUN_MAP_SPEC_KEY_AT, INTRINSIC_FUN_MAP_SPEC_SET,
    };
    let fun_env = env.get_function_opt(fun_qid)?;
    if fun_env.module_env.is_std_vector() {
        if env.symbol_pool().string(fun_env.get_name()).as_str() != "borrow_mut" {
            return None;
        }
        let [v, i] = args else {
            return None;
        };
        return Some(IntrinsicBorrow {
            aborts: g.mk_not(g.mk_in_range_vec(v.clone(), i.clone())),
            value: g.mk_index(v.clone(), i.clone(), type_inst.first()?),
            container: v.clone(),
            index: i.clone(),
        });
    }
    let intrinsics = env.get_intrinsics();
    let decl = intrinsics.get_decl_for_move_fun(&fun_qid)?;
    let is_role =
        |name: &str| intrinsics.is_intrinsic_of_for_move_fun(env.symbol_pool(), &fun_qid, name);
    let role_call = |name: &str, call_args: Vec<Exp>| -> Option<Exp> {
        mk_spec_fun_call(
            env,
            g,
            decl.lookup_spec_fun(env, name)?,
            type_inst,
            call_args,
        )
    };
    let (index, value, post) = if is_role(INTRINSIC_FUN_MAP_BORROW_MUT) {
        let [m, k] = args else {
            return None;
        };
        let value = role_call(INTRINSIC_FUN_MAP_SPEC_GET, vec![m.clone(), k.clone()])?;
        (k.clone(), value, m.clone())
    } else if is_role(INTRINSIC_FUN_MAP_BORROW_MUT_WITH_DEFAULT) {
        let [m, k, default] = args else {
            return None;
        };
        let present = role_call(INTRINSIC_FUN_MAP_SPEC_HAS_KEY, vec![m.clone(), k.clone()])?;
        let value = g.mk_ite(
            present.as_ref().clone(),
            role_call(INTRINSIC_FUN_MAP_SPEC_GET, vec![m.clone(), k.clone()])?
                .as_ref()
                .clone(),
            default.as_ref().clone(),
        );
        let post = g.mk_ite(
            present.as_ref().clone(),
            m.as_ref().clone(),
            role_call(INTRINSIC_FUN_MAP_SPEC_SET, args.to_vec())?
                .as_ref()
                .clone(),
        );
        (k.clone(), value, post)
    } else if is_role(INTRINSIC_FUN_MAP_ITER_BORROW_MUT) {
        let [it, m] = args else {
            return None;
        };
        let (field, payload) = map_iter_payload(env, g, decl, it)?;
        let key = if field.is_position {
            role_call(INTRINSIC_FUN_MAP_SPEC_KEY_AT, vec![m.clone(), payload])?
        } else {
            payload
        };
        let value = role_call(INTRINSIC_FUN_MAP_SPEC_GET, vec![m.clone(), key.clone()])?;
        (key, value, m.clone())
    } else {
        return None;
    };
    Some(IntrinsicBorrow {
        aborts: map_intrinsic_aborts(env, g, fun_qid, type_inst, args)?,
        value,
        container: post,
        index,
    })
}

/// The container `container` of type `container_ty` with the entry at `index`
/// replaced by `value`: `update(container, index, value)` for a vector, the
/// map type's `map_spec_set` for an intrinsic map. This is the write-back
/// through a reference an [`IntrinsicBorrow`] borrowed. `None` for any other
/// type, or a map type which does not bind `map_spec_set`.
pub fn container_write<'env, G: ExpGenerator<'env>>(
    env: &GlobalEnv,
    g: &G,
    container_ty: &Type,
    container: Exp,
    index: Exp,
    value: Exp,
) -> Option<Exp> {
    match container_ty.skip_reference() {
        Type::Vector(_) => {
            Some(g.mk_update_vec(container, index, value, container_ty.skip_reference()))
        },
        Type::Struct(mid, sid, inst) => {
            let decl = env
                .get_intrinsics()
                .get_decl_for_struct(&mid.qualified(*sid))?;
            mk_spec_fun_call(
                env,
                g,
                decl.lookup_spec_fun(env, crate::pragmas::INTRINSIC_FUN_MAP_SPEC_SET)?,
                inst,
                vec![container, index, value],
            )
        },
        _ => None,
    }
}

/// The type of the indices of a container [`container_write`] updates:
/// `u64` for a vector, the key type for an intrinsic map.
pub fn container_index_type(env: &GlobalEnv, container_ty: &Type) -> Option<Type> {
    match container_ty.skip_reference() {
        Type::Vector(_) => Some(Type::Primitive(crate::ty::PrimitiveType::U64)),
        Type::Struct(mid, sid, inst) => {
            env.get_intrinsics()
                .get_decl_for_struct(&mid.qualified(*sid))?;
            inst.first().cloned()
        },
        _ => None,
    }
}

/// The intrinsic-map roles [`map_intrinsic_wp`] describes.
const MAP_INTRINSIC_WP_ROLES: [&str; 7] = [
    crate::pragmas::INTRINSIC_FUN_MAP_ADD_NO_OVERRIDE,
    crate::pragmas::INTRINSIC_FUN_MAP_ADD_OVERRIDE_IF_EXISTS,
    crate::pragmas::INTRINSIC_FUN_MAP_UPSERT,
    crate::pragmas::INTRINSIC_FUN_MAP_DEL_MUST_EXIST,
    crate::pragmas::INTRINSIC_FUN_MAP_DEL_RETURN_KEY,
    crate::pragmas::INTRINSIC_FUN_MAP_REMOVE_OR_NONE,
    crate::pragmas::INTRINSIC_FUN_MAP_GET,
];

/// Whether the function is bound to a role [`map_intrinsic_wp`] describes.
pub fn has_map_intrinsic_wp(env: &GlobalEnv, fun_qid: QualifiedId<FunId>) -> bool {
    MAP_INTRINSIC_WP_ROLES.iter().any(|name| {
        env.get_intrinsics()
            .is_intrinsic_of_for_move_fun(env.symbol_pool(), &fun_qid, name)
    })
}

/// Returns the WP description for an intrinsic-map function bound to one of
/// the value-level roles (`map_add_no_override`, `map_add_override_if_exists`,
/// `map_upsert`, `map_del_must_exist`, `map_del_return_key`,
/// `map_remove_or_none`, `map_get`), phrased over the intrinsic spec
/// functions the map type declares (`map_spec_set`, `map_spec_del`,
/// `map_spec_get`, `map_spec_has_key`), its declared abort-condition spec
/// function, and `option::spec_some`/`spec_none` for `Option` results. The
/// reference-returning mutators (`map_borrow_mut*`, iterator borrows) are not
/// handled.
///
/// `args` are the pre-state argument expressions in source order, at the
/// value level (references read back to values). Returns `None` when the
/// callee is not bound to a handled role, or the map type does not declare
/// the needed spec functions (including a declared abort-condition function
/// for the aborting roles), or a declaration's arity is unexpected.
///
/// The referenced spec functions are marked used (transitively), since the
/// returned expressions embed calls to them.
pub fn map_intrinsic_wp<'env, G: ExpGenerator<'env>>(
    env: &GlobalEnv,
    g: &G,
    fun_qid: QualifiedId<FunId>,
    type_inst: &[Type],
    args: &[Exp],
) -> Option<IntrinsicWp> {
    use crate::pragmas::{
        INTRINSIC_FUN_MAP_ADD_NO_OVERRIDE, INTRINSIC_FUN_MAP_ADD_OVERRIDE_IF_EXISTS,
        INTRINSIC_FUN_MAP_DEL_MUST_EXIST, INTRINSIC_FUN_MAP_DEL_RETURN_KEY, INTRINSIC_FUN_MAP_GET,
        INTRINSIC_FUN_MAP_REMOVE_OR_NONE, INTRINSIC_FUN_MAP_SPEC_DEL, INTRINSIC_FUN_MAP_SPEC_GET,
        INTRINSIC_FUN_MAP_SPEC_HAS_KEY, INTRINSIC_FUN_MAP_SPEC_SET, INTRINSIC_FUN_MAP_UPSERT,
    };
    let intrinsics = env.get_intrinsics();
    let decl = intrinsics.get_decl_for_move_fun(&fun_qid)?;
    let pool = env.symbol_pool();
    let role = MAP_INTRINSIC_WP_ROLES
        .into_iter()
        .find(|name| intrinsics.is_intrinsic_of_for_move_fun(pool, &fun_qid, name))?;
    let spec_call = |sf_qid: QualifiedId<SpecFunId>, inst: &[Type], call_args: Vec<Exp>| {
        mk_spec_fun_call(env, g, sf_qid, inst, call_args)
    };
    // Calls a declared intrinsic spec function, instantiated with the map
    // instantiation (all these spec functions are generic exactly over the
    // key and value type).
    let role_call = |name: &str, call_args: Vec<Exp>| -> Option<Exp> {
        spec_call(decl.lookup_spec_fun(env, name)?, type_inst, call_args)
    };
    let declared_abort = || map_intrinsic_aborts(env, g, fun_qid, type_inst, args);
    let arg = |i: usize| args.get(i).cloned();
    // The entry of key `args[1]` in map `args[0]` as the function's declared
    // `Option` result: `spec_some(spec_get(m, k))` if present, else
    // `spec_none()`.
    let has_key = || role_call(INTRINSIC_FUN_MAP_SPEC_HAS_KEY, vec![arg(0)?, arg(1)?]);
    let entry_option = || -> Option<Exp> {
        let result_ty = env
            .get_function(fun_qid)
            .get_result_type()
            .instantiate(type_inst);
        let Type::Struct(option_mid, _, elem_inst) = &result_ty else {
            return None;
        };
        let option_module = env.get_module(*option_mid);
        if !option_module.is_option() {
            return None;
        }
        let value = role_call(INTRINSIC_FUN_MAP_SPEC_GET, vec![arg(0)?, arg(1)?])?;
        let some = spec_call(
            find_spec_fun_in_module(&option_module, "spec_some")?,
            elem_inst,
            vec![value],
        )?;
        let none = spec_call(
            find_spec_fun_in_module(&option_module, "spec_none")?,
            elem_inst,
            vec![],
        )?;
        Some(g.mk_ite(
            has_key()?.as_ref().clone(),
            some.as_ref().clone(),
            none.as_ref().clone(),
        ))
    };
    Some(match role {
        // add(m, k, v): post-state `spec_set(m, k, v)`; aborts per the
        // declared condition (key already present) resp. never for the
        // overriding variant.
        INTRINSIC_FUN_MAP_ADD_NO_OVERRIDE | INTRINSIC_FUN_MAP_ADD_OVERRIDE_IF_EXISTS => {
            if args.len() != 3 {
                return None;
            }
            let aborts = if role == INTRINSIC_FUN_MAP_ADD_NO_OVERRIDE {
                declared_abort()?
            } else {
                g.mk_bool_const(false)
            };
            IntrinsicWp {
                aborts,
                outputs: vec![role_call(INTRINSIC_FUN_MAP_SPEC_SET, args.to_vec())?],
            }
        },
        // upsert(m, k, v): returns the previous entry; post-state
        // `spec_set(m, k, v)`; never aborts.
        INTRINSIC_FUN_MAP_UPSERT => {
            if args.len() != 3 {
                return None;
            }
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![
                    entry_option()?,
                    role_call(INTRINSIC_FUN_MAP_SPEC_SET, args.to_vec())?,
                ],
            }
        },
        // del(m, k): returns `spec_get(m, k)` (with the key first for the
        // key-returning variant); post-state `spec_del(m, k)`; aborts per
        // the declared condition (key absent).
        INTRINSIC_FUN_MAP_DEL_MUST_EXIST | INTRINSIC_FUN_MAP_DEL_RETURN_KEY => {
            if args.len() != 2 {
                return None;
            }
            let value = role_call(INTRINSIC_FUN_MAP_SPEC_GET, args.to_vec())?;
            let post = role_call(INTRINSIC_FUN_MAP_SPEC_DEL, args.to_vec())?;
            let mut outputs = vec![];
            if role == INTRINSIC_FUN_MAP_DEL_RETURN_KEY {
                outputs.push(arg(1)?);
            }
            outputs.push(value);
            outputs.push(post);
            IntrinsicWp {
                aborts: declared_abort()?,
                outputs,
            }
        },
        // remove_or_none(m, k): returns the entry; the map is unchanged when
        // the key is absent; never aborts.
        INTRINSIC_FUN_MAP_REMOVE_OR_NONE => {
            if args.len() != 2 {
                return None;
            }
            let post = g.mk_ite(
                has_key()?.as_ref().clone(),
                role_call(INTRINSIC_FUN_MAP_SPEC_DEL, args.to_vec())?
                    .as_ref()
                    .clone(),
                arg(0)?.as_ref().clone(),
            );
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![entry_option()?, post],
            }
        },
        // get(m, k): returns the entry; never aborts.
        INTRINSIC_FUN_MAP_GET => {
            if args.len() != 2 {
                return None;
            }
            IntrinsicWp {
                aborts: g.mk_bool_const(false),
                outputs: vec![entry_option()?],
            }
        },
        _ => return None,
    })
}
