// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Checks data invariants where a value under mutation leaves a function body.
//!
//! While a struct is mutated through a `&mut` reference its data invariant may be violated.
//! Memory instrumentation checks the invariant when the mutation ends and the value is
//! written back to a local or to global memory. Every other function assumes the invariant
//! for the values it receives, so a value which is still under mutation must also satisfy it
//! at each point where other code can observe it:
//!
//! - when the reference, or a value read out of it, is passed to a function which relies
//!   on the invariant,
//! - when a value read out of the reference is stored or returned,
//! - when the function returns while the reference is a parameter or is returned.
//!
//! A value behind a reference can violate its invariant only after a part of it has been
//! written through a child reference and written back. A data flow analysis tracks the
//! references for which this may be the case, and the values read out of them, separately
//! for the conditions declared on the struct itself and for the invariants of values nested
//! in it. This processor then inserts `PackRef` (conditions of the struct only) or
//! `PackRefDeep` at the points above. Data invariant instrumentation turns both into asserts.
//!
//! Reading a field, packing and unpacking, writing through a reference, and calling a native
//! function which the backend models directly, do not let a value leave: the analysis
//! follows the value into the result instead.
//!
//! A call of a function with a body is such a point, with one exception. A caller depends on
//! the verification of the callee, which assumes the invariant, via the specification of an
//! opaque callee, and via each check which is made only where the callee is verified on its
//! own and is not repeated where its body is inlined. A callee is called plain if its body
//! and specification use only constructs for which no such check exists, see
//! `EscapeAnalysis::is_plain`. Only for a plain callee, a summary decides which arguments
//! have to satisfy their invariant. See `EscapeAnalysis::checked_args` for the rule.

use crate::{memory_instrumentation, options::ProverOptions};
use itertools::Itertools;
use move_binary_format::file_format::CodeOffset;
use move_model::{
    ast,
    ast::{ConditionKind, Exp, ExpData, PropertyBag, TempIndex},
    exp_generator::ExpGenerator,
    model::{FunctionEnv, GlobalEnv},
    pragmas::{
        ABORTS_IF_IS_PARTIAL_PRAGMA, ABORTS_IF_IS_STRICT_PRAGMA, HEARTBEATS_PRAGMA,
        INFERENCE_PRAGMA, INTRINSIC_FUN_MAP_BORROW_MUT, INTRINSIC_TYPE_MAP, OPAQUE_PRAGMA,
        SEED_PRAGMA, SPLIT_VCS_BY_ASSERT_PRAGMA, TIMEOUT_PRAGMA, UNPACKED_MUT_PARAMS_PRAGMA,
        VERIFY_DURATION_ESTIMATE_PRAGMA, VERIFY_PRAGMA,
    },
    ty::Type,
    well_known::VECTOR_BORROW_MUT,
};
use move_stackless_bytecode::{
    dataflow_analysis::{DataflowAnalysis, TransferFunctions},
    dataflow_domains::{AbstractDomain, JoinResult},
    function_data_builder::FunctionDataBuilder,
    function_target::{FunctionData, FunctionTarget},
    function_target_pipeline::{FunctionTargetProcessor, FunctionTargetsHolder, FunctionVariant},
    stackless_bytecode::{BorrowEdge, BorrowNode, Bytecode, IndexEdgeKind, Operation, PropKind},
    stackless_control_flow_graph::{BlockId, StacklessControlFlowGraph},
};
use std::collections::{BTreeMap, BTreeSet};

/// The pragmas a plain function may have, see `EscapeAnalysis::is_plain`. None of them
/// changes where a check for the function is made.
const PLAIN_PRAGMAS: &[&str] = &[
    VERIFY_PRAGMA,
    OPAQUE_PRAGMA,
    ABORTS_IF_IS_PARTIAL_PRAGMA,
    ABORTS_IF_IS_STRICT_PRAGMA,
    TIMEOUT_PRAGMA,
    SEED_PRAGMA,
    SPLIT_VCS_BY_ASSERT_PRAGMA,
    VERIFY_DURATION_ESTIMATE_PRAGMA,
    HEARTBEATS_PRAGMA,
    INFERENCE_PRAGMA,
];

pub struct DataInvariantEscapeProcessor {}

/// What the callers of a function need to know about its body.
#[derive(Debug, Clone, Default)]
struct EscapeSummary {
    /// For each parameter, whether the body lets its value leave: an argument which does
    /// not satisfy its data invariant could reach a point where the invariant is relied on.
    needs: Vec<Need>,
    /// Whether the function is plain, see `EscapeAnalysis::is_plain`. If not, `needs` is
    /// empty and not used: all arguments of a call have to satisfy their invariant.
    plain: bool,
}

/// Which part of the data invariant of a value is relied on: the conditions declared on the
/// struct itself, and the invariants of the values nested in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Need {
    own: bool,
    sub: bool,
}

impl Need {
    const ALL: Need = Need {
        own: true,
        sub: true,
    };

    /// Whether, in the given state, the value of `temp` is not known to satisfy what is
    /// relied on.
    fn is_open(&self, state: &EscapeState, temp: TempIndex) -> bool {
        (self.own && state.own.contains(&temp)) || (self.sub && state.sub.contains(&temp))
    }
}

impl DataInvariantEscapeProcessor {
    pub fn new() -> Box<Self> {
        Box::new(Self {})
    }
}

impl FunctionTargetProcessor for DataInvariantEscapeProcessor {
    fn process(
        &self,
        targets: &mut FunctionTargetsHolder,
        fun_env: &FunctionEnv,
        mut data: FunctionData,
        _scc_opt: Option<&[FunctionEnv]>,
    ) -> FunctionData {
        if accepts_unpacked_mut_params(fun_env) && fun_env.is_native_or_intrinsic() {
            // There is no function body at whose exit the invariant would be checked.
            fun_env.module_env.env.error(
                &fun_env.get_loc(),
                &format!(
                    "pragma `{}` is not supported for a native or intrinsic function",
                    UNPACKED_MUT_PARAMS_PRAGMA
                ),
            );
        }
        if fun_env.no_verified_bytecode() {
            return data;
        }
        let instrs = data.code.clone();
        // For each code offset, the temporaries to check before the instruction, with the
        // state they are checked in.
        let (summary, checks) = {
            let target = FunctionTarget::new(fun_env, &data);
            let options = ProverOptions::get(fun_env.module_env.env);
            let cfg = StacklessControlFlowGraph::new_forward(&instrs);
            if accepts_unpacked_mut_params(fun_env) && has_cycle(&cfg) {
                // A loop head assumes the invariant of what the loop writes through, so the
                // exit check would rest on an assumption nothing checks.
                fun_env.module_env.env.error(
                    &fun_env.get_loc(),
                    &format!(
                        "pragma `{}` is not supported for a function with a loop",
                        UNPACKED_MUT_PARAMS_PRAGMA
                    ),
                );
            }
            // The summary: follow each parameter through the body as if it did not satisfy
            // its invariant.
            let summarizer = EscapeAnalysis {
                target: &target,
                options: &options,
                targets,
                for_summary: true,
            };
            let relied_on = |initial_state: EscapeState| {
                let state = summarizer.analyze_function(initial_state, &instrs, &cfg);
                let state_before =
                    summarizer
                        .state_per_instruction(state, &instrs, &cfg, |before, _| before.clone());
                instrs.iter().enumerate().any(|(offset, bc)| {
                    state_before
                        .get(&(offset as CodeOffset))
                        .is_some_and(|state| summarizer.relies_on_validity(bc, state))
                })
            };
            let analysis = EscapeAnalysis {
                target: &target,
                options: &options,
                targets,
                for_summary: false,
            };
            let plain = analysis.is_plain(&instrs, &cfg);
            // Callers read the per-parameter summary of a plain function only.
            let needs = if plain {
                (0..fun_env.get_parameter_count())
                    .map(|param| {
                        let carries = summarizer.carries_invariant(param);
                        let mut own_broken = EscapeState::default();
                        own_broken.own.insert(param);
                        let mut sub_broken = EscapeState::default();
                        sub_broken.sub.insert(param);
                        Need {
                            own: carries && relied_on(own_broken),
                            sub: carries && relied_on(sub_broken),
                        }
                    })
                    .collect_vec()
            } else {
                vec![]
            };
            let mut initial_state = EscapeState::default();
            if accepts_unpacked_mut_params(fun_env) {
                for param in 0..fun_env.get_parameter_count() {
                    let ty = target.get_local_type(param);
                    if !ty.is_mutable_reference() {
                        continue;
                    }
                    if ty.is_open() {
                        // The exit check of this function cannot cover the invariants of
                        // the types a type parameter is instantiated with.
                        fun_env.module_env.env.error(
                            &fun_env.get_loc(),
                            &format!(
                                "pragma `{}` is not supported for a `&mut` parameter whose \
                                 type contains a type parameter",
                                UNPACKED_MUT_PARAMS_PRAGMA
                            ),
                        );
                    }
                    // Nothing is known about what the parameter points to.
                    initial_state.own.insert(param);
                    initial_state.sub.insert(param);
                }
            }
            let state = analysis.analyze_function(initial_state, &instrs, &cfg);
            let state_before =
                analysis.state_per_instruction(state, &instrs, &cfg, |before, _| before.clone());
            let checks = instrs
                .iter()
                .enumerate()
                .map(|(offset, bc)| {
                    state_before
                        .get(&(offset as CodeOffset))
                        .map(|state| (analysis.leaving(bc), analysis.stored(bc), state.clone()))
                })
                .collect_vec();
            (EscapeSummary { needs, plain }, checks)
        };
        data.annotations.set(summary, true);
        // The builder has to see the code, to give the inserted instructions fresh ids.
        let mut builder = FunctionDataBuilder::new(fun_env, data);
        builder.data.code.clear();
        for (bc, check) in instrs.into_iter().zip(checks) {
            // No check in unreachable code.
            let Some((leaving, stored, state)) = check else {
                builder.emit(bc);
                continue;
            };
            builder.set_loc_from_attr(bc.get_attr_id());
            for (temp, need) in leaving.into_iter().unique() {
                emit_check(&mut builder, &state, temp, need);
            }
            builder.emit(bc);
            for temp in stored {
                emit_check(&mut builder, &state, temp, Need::ALL);
            }
        }
        builder.data
    }

    fn name(&self) -> String {
        "data_invariant_escape".to_string()
    }
}

/// Whether the control flow graph has a cycle, that is, the code has a loop.
fn has_cycle(cfg: &StacklessControlFlowGraph) -> bool {
    // Depth-first search. A block is mapped to whether it is still on the search path.
    let mut on_path: BTreeMap<BlockId, bool> = BTreeMap::new();
    let mut path = vec![(cfg.entry_block(), 0)];
    on_path.insert(cfg.entry_block(), true);
    while let Some((block, next)) = path.pop() {
        let Some(succ) = cfg.successors(block).get(next).cloned() else {
            on_path.insert(block, false);
            continue;
        };
        path.push((block, next + 1));
        match on_path.get(&succ) {
            Some(true) => return true,
            Some(false) => {},
            None => {
                on_path.insert(succ, true);
                path.push((succ, 0));
            },
        }
    }
    false
}

/// Whether the function accepts its `&mut` parameters while they are under mutation.
pub(crate) fn accepts_unpacked_mut_params(fun_env: &FunctionEnv) -> bool {
    fun_env.is_pragma_true(UNPACKED_MUT_PARAMS_PRAGMA, || false)
}

/// Emits the check of what is relied on and not known to hold for the value of `temp`.
fn emit_check(
    builder: &mut FunctionDataBuilder<'_>,
    state: &EscapeState,
    temp: TempIndex,
    need: Need,
) {
    let ty = builder.get_local_type(temp);
    if !memory_instrumentation::Instrumenter::is_pack_ref_ty_(&ty, builder.global_env()) {
        // No data invariant in this type.
        return;
    }
    if need.sub && state.sub.contains(&temp) {
        builder
            .emit_with(|id| Bytecode::Call(id, vec![], Operation::PackRefDeep, vec![temp], None));
    } else if need.own && state.own.contains(&temp) {
        if has_own_invariant(builder.global_env(), &ty) {
            builder
                .emit_with(|id| Bytecode::Call(id, vec![], Operation::PackRef, vec![temp], None));
        }
    }
}

/// Whether the type is a struct with invariant conditions of its own.
fn has_own_invariant(env: &GlobalEnv, ty: &Type) -> bool {
    match ty.skip_reference() {
        Type::Struct(mid, sid, _) => {
            let struct_env = env.get_struct(mid.qualified(*sid));
            !struct_env.is_intrinsic_of(INTRINSIC_TYPE_MAP)
                && struct_env
                    .get_spec()
                    .any_kind(ConditionKind::StructInvariant)
        },
        _ => false,
    }
}

/// Which part of the data invariant a value of this type has by the type as it is written.
/// A type parameter stands for nothing here: for `Box<T>`, this is the conditions of `Box`
/// itself, but not the invariant of what `T` is instantiated with.
fn declared_need(env: &GlobalEnv, ty: &Type) -> Need {
    let carries = |ty: &Type| memory_instrumentation::Instrumenter::is_pack_ref_ty_(ty, env);
    let sub = match ty.skip_reference() {
        Type::Struct(mid, sid, inst) => {
            env.get_struct(mid.qualified(*sid))
                .get_fields()
                .any(|field| carries(&field.get_type()))
                || inst.iter().any(carries)
        },
        Type::Vector(elem_ty) => carries(elem_ty),
        _ => false,
    };
    let own = has_own_invariant(env, ty);
    if !own && !sub && carries(ty) {
        // Not one of the cases above: no distinction is made.
        Need::ALL
    } else {
        Need { own, sub }
    }
}

// Analysis
// ========

/// The state covers `&mut` references and values read out of them. A temporary in neither
/// `own` nor `sub` holds, or points to, a value which satisfies its data invariant.
#[derive(Debug, Clone, Default, Eq, PartialEq, PartialOrd)]
struct EscapeState {
    /// References which have been written through, directly or via a child.
    touched: BTreeSet<TempIndex>,
    /// The invariant conditions declared on the struct itself may not hold.
    own: BTreeSet<TempIndex>,
    /// The data invariant of some value nested in the value may not hold.
    sub: BTreeSet<TempIndex>,
}

impl EscapeState {
    fn set(set: &mut BTreeSet<TempIndex>, temp: TempIndex, value: bool) {
        if value {
            set.insert(temp);
        } else {
            set.remove(&temp);
        }
    }

    fn is_valid(&self, temp: TempIndex) -> bool {
        !self.own.contains(&temp) && !self.sub.contains(&temp)
    }

    fn set_valid(&mut self, temp: TempIndex) {
        self.own.remove(&temp);
        self.sub.remove(&temp);
    }

    fn set_unknown(&mut self, temp: TempIndex) {
        self.own.insert(temp);
        self.sub.insert(temp);
    }

    /// Lets `dest` have the validity of `src`.
    fn copy_validity(&mut self, dest: TempIndex, src: TempIndex) {
        let (own, sub) = (self.own.contains(&src), self.sub.contains(&src));
        Self::set(&mut self.own, dest, own);
        Self::set(&mut self.sub, dest, sub);
    }
}

impl AbstractDomain for EscapeState {
    fn join(&mut self, other: &Self) -> JoinResult {
        let size = |s: &Self| s.touched.len() + s.own.len() + s.sub.len();
        let n = size(self);
        self.touched.extend(other.touched.iter().cloned());
        self.own.extend(other.own.iter().cloned());
        self.sub.extend(other.sub.iter().cloned());
        if size(self) == n {
            JoinResult::Unchanged
        } else {
            JoinResult::Changed
        }
    }
}

struct EscapeAnalysis<'a> {
    target: &'a FunctionTarget<'a>,
    options: &'a ProverOptions,
    targets: &'a FunctionTargetsHolder,
    /// Whether the summary of the function is computed. A type parameter then stands for
    /// any type, also one with a data invariant.
    for_summary: bool,
}

impl EscapeAnalysis<'_> {
    fn is_mut_ref(&self, temp: TempIndex) -> bool {
        self.target.get_local_type(temp).is_mutable_reference()
    }

    fn carries_invariant(&self, temp: TempIndex) -> bool {
        let ty = self.target.get_local_type(temp);
        (self.for_summary && ty.is_open())
            || memory_instrumentation::Instrumenter::is_pack_ref_ty_(ty, self.target.global_env())
    }

    /// Whether a data invariant is assumed where well-formedness of this temporary is
    /// assumed. This is decided by the type as it is written in this function: nothing is
    /// assumed for a type parameter.
    fn has_invariant(&self, temp: TempIndex) -> bool {
        memory_instrumentation::Instrumenter::is_pack_ref_ty_(
            self.target.get_local_type(temp),
            self.target.global_env(),
        )
    }

    fn summary(&self, callee: &FunctionEnv) -> Option<&EscapeSummary> {
        self.targets
            .get_data(&callee.get_qualified_id(), &FunctionVariant::Baseline)
            .and_then(|data| data.annotations.get::<EscapeSummary>())
    }

    /// The arguments of a call to a function with a body which have to satisfy their data
    /// invariant, because it is relied on at the other side of the call. These are all
    /// arguments, unless the callee is plain. For a plain callee:
    ///
    /// - The verification of the callee assumes the invariant of its parameters. A caller
    ///   depends on this only via the specification of an opaque callee; the body of any
    ///   other plain callee is inlined as it is. Even an opaque callee cannot have used an
    ///   invariant which the declared type of a parameter does not have: for `Option<T>` or
    ///   `Box<T>`, the invariant of what `T` is instantiated with.
    /// - After a call of an opaque callee, the invariant is assumed for the results and for
    ///   what the `&mut` arguments point to.
    /// - Inside the body, the value may leave in turn. This is what the summary records.
    fn checked_args(
        &self,
        callee: &FunctionEnv,
        srcs: &[TempIndex],
        dests: &[TempIndex],
    ) -> Vec<(TempIndex, Need)> {
        // With the pragma, the callee accepts its `&mut` parameters as they are.
        let unpacked = accepts_unpacked_mut_params(callee);
        let accepted = |src: TempIndex| unpacked && self.is_mut_ref(src);
        let all = || {
            srcs.iter()
                .cloned()
                .filter(|src| !accepted(*src))
                .map(|src| (src, Need::ALL))
                .collect_vec()
        };
        let Some(summary) = self
            .summary(callee)
            .filter(|summary| summary.plain && !callee.is_native_or_intrinsic())
        else {
            return all();
        };
        let opaque = callee.is_opaque();
        let comes_back = dests.iter().any(|dest| self.has_invariant(*dest))
            || srcs
                .iter()
                .any(|src| self.is_mut_ref(*src) && !accepted(*src) && self.has_invariant(*src));
        if opaque && comes_back {
            return all();
        }
        let env = self.target.global_env();
        let param_tys = callee.get_parameter_types();
        srcs.iter()
            .enumerate()
            .filter(|(_, src)| !accepted(**src))
            .map(|(idx, src)| {
                let in_body = summary.needs.get(idx).cloned().unwrap_or(Need::ALL);
                let need = if opaque {
                    // The specification was verified under the invariant which the declared
                    // type of the parameter has.
                    let declared = param_tys
                        .get(idx)
                        .map_or(Need::ALL, |ty| declared_need(env, ty));
                    Need {
                        own: declared.own || in_body.own,
                        sub: declared.sub || in_body.sub,
                    }
                } else {
                    in_body
                };
                (*src, need)
            })
            .filter(|(_, need)| need.own || need.sub)
            .collect()
    }

    /// Whether the specification of the function has only what a plain function may have:
    /// conditions which describe its result and its aborts, no `modifies` or `reads` clause,
    /// no update, and only pragmas which do not move a check elsewhere.
    fn has_plain_spec(&self, fun_env: &FunctionEnv) -> bool {
        use ConditionKind::*;
        let env = self.target.global_env();
        let plain_pragmas = |properties: &PropertyBag| {
            properties
                .keys()
                .all(|name| PLAIN_PRAGMAS.contains(&env.symbol_pool().string(*name).as_str()))
        };
        let spec = fun_env.get_spec();
        plain_pragmas(&spec.properties)
            && plain_pragmas(&fun_env.module_env.get_spec().properties)
            && spec.frame_spec.is_none()
            && spec.update_map.is_empty()
            && spec.conditions.iter().all(|cond| {
                matches!(
                    cond.kind,
                    Requires | AbortsIf | AbortsWith | Ensures | LetPre(..) | LetPost(..)
                )
            })
            && spec
                .on_impl
                .values()
                .flat_map(|spec| spec.conditions.iter())
                .all(|cond| matches!(cond.kind, Assert | Assume | LetPre(..) | LetPost(..)))
    }

    /// Whether the function is plain: where its body is inlined into a caller, nothing is
    /// left out which is checked where the function is verified on its own. Such a check is
    /// made there with the data invariant of the parameters as a premise, so a caller which
    /// passes a value under mutation could not rely on it.
    ///
    /// This is decided by what the function uses, and anything not listed here makes it not
    /// plain: no write to global memory (data invariants of resources, global invariants and
    /// `modifies` clauses are checked for it), no `modifies` clause, no update of a
    /// specification variable or a ghost field, no function value, no loop, only conditions which describe the result
    /// and the aborts of the function, only pragmas which do not move a check elsewhere,
    /// and only calls of native functions and of functions which are plain themselves.
    /// The checks of the data invariant of what the body packs or modifies are covered by
    /// the summary of the parameters instead.
    fn is_plain(&self, instrs: &[Bytecode], cfg: &StacklessControlFlowGraph) -> bool {
        use Bytecode::*;
        use Operation::*;
        if !self.has_plain_spec(self.target.func_env) || has_cycle(cfg) {
            return false;
        }
        instrs.iter().all(|bc| match bc {
            Assign(..) | Load(..) | Ret(..) | Abort(..) | Label(..) | Nop(..) | Jump(..)
            | Branch(..) => true,
            Prop(_, PropKind::Assert | PropKind::Assume, _) => true,
            Call(_, _, oper, ..) => match oper {
                // A native function has no body which could write memory unseen, but its
                // specification can still say that it does.
                Function(..) => self.callee(oper).is_some_and(|callee| {
                    if callee.is_native_or_intrinsic() {
                        self.is_modelled_native(oper) || self.has_plain_spec(&callee)
                    } else {
                        self.summary(&callee).is_some_and(|summary| summary.plain)
                    }
                }),
                WriteBack(BorrowNode::GlobalRoot(..), _) => false,
                Pack(..)
                | Unpack(..)
                | PackVariant(..)
                | UnpackVariant(..)
                | TestVariant(..)
                | Vector
                | BorrowLoc
                | BorrowField(..)
                | BorrowVariantField(..)
                | BorrowGlobal(..)
                | GetField(..)
                | GetVariantField(..)
                | GetGlobal(..)
                | Exists(..)
                | ReadRef
                | WriteRef
                | FreezeRef(..)
                | Drop
                | Release
                | IsParent(..)
                | WriteBack(..)
                | UnpackRef
                | UnpackRefDeep
                | PackRef
                | PackRefDeep
                | CastU8
                | CastU16
                | CastU32
                | CastU64
                | CastU128
                | CastU256
                | CastI8
                | CastI16
                | CastI32
                | CastI64
                | CastI128
                | CastI256
                | Not
                | Negate
                | Add
                | Sub
                | Mul
                | Div
                | Mod
                | BitOr
                | BitAnd
                | Xor
                | Shl
                | Shr
                | Lt
                | Gt
                | Le
                | Ge
                | Or
                | And
                | Eq
                | Neq
                | TraceLocal(..)
                | TraceReturn(..)
                | TraceAbort
                | TraceExp(..)
                | TraceGlobalMem(..) => true,
                _ => false,
            },
            _ => false,
        })
    }

    /// Whether the instruction relies on the invariant of a value which is not known to
    /// satisfy it. Used for the summary: what is in this state at the return of the function
    /// is the business of the caller.
    fn relies_on_validity(&self, instr: &Bytecode, state: &EscapeState) -> bool {
        match instr {
            Bytecode::Ret(..) => false,
            _ => self
                .leaving(instr)
                .into_iter()
                .chain(self.stored(instr).into_iter().map(|temp| (temp, Need::ALL)))
                .any(|(temp, need)| need.is_open(state, temp)),
        }
    }

    fn callee<'a>(&'a self, oper: &Operation) -> Option<FunctionEnv<'a>> {
        match oper {
            Operation::Function(mid, fid, _) => {
                Some(self.target.global_env().get_function(mid.qualified(*fid)))
            },
            _ => None,
        }
    }

    /// Whether the callee is a native or intrinsic function which the backend models
    /// directly. Nothing is assumed about the arguments and results of such a call, so a
    /// value does not leave by it: its validity carries over to the results.
    fn is_modelled_native(&self, oper: &Operation) -> bool {
        self.callee(oper).is_some_and(|callee| {
            !self.options.for_interpretation
                && callee.is_native_or_intrinsic()
                && !callee.is_opaque()
        })
    }

    /// Whether the callee only hands out a reference into its argument and writes nothing.
    fn is_borrow_only(&self, oper: &Operation) -> bool {
        self.is_modelled_native(oper)
            && self.callee(oper).is_some_and(|callee| {
                callee.is_well_known(VECTOR_BORROW_MUT)
                    || callee.is_intrinsic_of(INTRINSIC_FUN_MAP_BORROW_MUT)
                    || self
                        .options
                        .borrow_natives
                        .iter()
                        .any(|name| &callee.get_full_name_str() == name)
            })
    }

    /// The temporaries whose value leaves the function body at this instruction, and
    /// therefore has to satisfy its data invariant before it.
    fn leaving(&self, instr: &Bytecode) -> Vec<(TempIndex, Need)> {
        use Bytecode::*;
        use Operation::*;
        let all = |temps: Vec<TempIndex>| {
            temps
                .into_iter()
                .map(|temp| (temp, Need::ALL))
                .collect_vec()
        };
        match instr {
            Ret(_, rets) => {
                let params = 0..self.target.get_parameter_count();
                all(params
                    .filter(|param| self.is_mut_ref(*param))
                    .chain(rets.iter().cloned())
                    .collect())
            },
            Call(_, dests, oper, srcs, _) => match oper {
                // Checked after the instruction, see `stored`.
                MoveTo(..) => vec![],
                Function(..) if self.is_modelled_native(oper) => vec![],
                Function(..) => match self.callee(oper) {
                    Some(callee) => self.checked_args(&callee, srcs, dests),
                    None => all(srcs.clone()),
                },
                // Operations which read from, take apart or build a value without handing it
                // on. The analysis follows the value into the result.
                ReadRef
                | WriteRef
                | Pack(..)
                | PackVariant(..)
                | Unpack(..)
                | UnpackVariant(..)
                | Vector
                | GetField(..)
                | GetVariantField(..)
                | TestVariant(..)
                | BorrowLoc
                | BorrowField(..)
                | BorrowVariantField(..)
                | FreezeRef(..)
                | Eq
                | Neq
                | Drop
                | Release
                | IsParent(..)
                | WriteBack(..)
                | UnpackRef
                | UnpackRefDeep
                | PackRef
                | PackRefDeep
                | Havoc(..)
                | Stop
                | TraceLocal(..)
                | TraceReturn(..)
                | TraceAbort
                | TraceExp(..)
                | TraceGlobalMem(..) => vec![],
                _ => all(srcs.clone()),
            },
            _ => vec![],
        }
    }
}

impl EscapeAnalysis<'_> {
    /// The temporaries whose value has been stored to global memory by this instruction.
    /// They are checked after it, since the instruction itself may abort and then stores
    /// nothing.
    fn stored(&self, instr: &Bytecode) -> Vec<TempIndex> {
        match instr {
            Bytecode::Call(_, _, Operation::MoveTo(..), srcs, _) => srcs.clone(),
            _ => vec![],
        }
    }
}

impl TransferFunctions for EscapeAnalysis<'_> {
    type State = EscapeState;

    const BACKWARD: bool = false;

    fn execute(&self, state: &mut EscapeState, instr: &Bytecode, _offset: CodeOffset) {
        self.transfer(state, instr);
        // A value of a type without data invariants is always valid.
        for dest in instr.dests() {
            if !self.carries_invariant(dest) {
                state.set_valid(dest);
            }
        }
    }
}

impl EscapeAnalysis<'_> {
    fn transfer(&self, state: &mut EscapeState, instr: &Bytecode) {
        use Bytecode::*;
        use Operation::*;
        // What is relied on where a value leaves here has been checked.
        let stored = self.stored(instr).into_iter().map(|temp| (temp, Need::ALL));
        for (temp, need) in self.leaving(instr).into_iter().chain(stored) {
            if need.sub && state.sub.contains(&temp) {
                // The deep check covers the conditions of the struct itself.
                state.set_valid(temp);
            } else if need.own {
                state.own.remove(&temp);
            }
        }
        match instr {
            Assign(_, dest, src, _) => {
                let touched = state.touched.contains(src);
                EscapeState::set(&mut state.touched, *dest, touched);
                state.copy_validity(*dest, *src);
            },
            Load(_, dest, _) => {
                state.touched.remove(dest);
                state.set_valid(*dest);
            },
            Prop(_, PropKind::Assume, exp)
                if self
                    .target
                    .get_spec()
                    .update_map
                    .contains_key(&exp.node_id()) =>
            {
                // A ghost field update `base.g = rhs`, which spec instrumentation lowers into
                // a write to `base` followed by a check of the conditions of its struct.
                if let Some(base) = ghost_update_base(exp).filter(|base| self.is_mut_ref(*base)) {
                    state.touched.insert(base);
                }
            },
            Call(_, dests, oper, srcs, _) => match oper {
                WriteRef => {
                    // The reference now points to the value written.
                    state.touched.insert(srcs[0]);
                    state.copy_validity(srcs[0], srcs[1]);
                },
                Pack(..) | PackVariant(..) | Vector => {
                    // The conditions of a packed struct are asserted at the pack, where the
                    // function is verified on its own. In the inlined body which the summary
                    // describes they are not, and they may have been proven from the
                    // invariant of a parameter.
                    let nested = srcs.iter().any(|src| !state.is_valid(*src));
                    let own = self.for_summary
                        && has_own_invariant(
                            self.target.global_env(),
                            self.target.get_local_type(dests[0]),
                        );
                    state.touched.remove(&dests[0]);
                    EscapeState::set(&mut state.own, dests[0], own);
                    EscapeState::set(&mut state.sub, dests[0], nested);
                },
                Unpack(..) | UnpackVariant(..) => {
                    // Each result is one of the nested values.
                    let unknown = state.sub.contains(&srcs[0]);
                    for dest in dests {
                        state.touched.remove(dest);
                        EscapeState::set(&mut state.own, *dest, unknown);
                        EscapeState::set(&mut state.sub, *dest, unknown);
                    }
                },
                WriteBack(BorrowNode::Reference(parent), edge) => {
                    let child = srcs[0];
                    if !state.touched.contains(&child) {
                        return;
                    }
                    state.touched.insert(*parent);
                    let edges = edge.flatten();
                    let is_field = |e: &BorrowEdge| matches!(e, BorrowEdge::Field(..));
                    // A custom borrow native may borrow from a struct with conditions of its own.
                    let is_index = |e: &BorrowEdge| {
                        matches!(
                            e,
                            BorrowEdge::Index(IndexEdgeKind::Vector | IndexEdgeKind::Table)
                        )
                    };
                    if edges.iter().all(|e| matches!(e, BorrowEdge::Direct)) {
                        // The child is the parent.
                        if state.own.contains(&child) {
                            state.own.insert(*parent);
                        }
                        if state.sub.contains(&child) {
                            state.sub.insert(*parent);
                        }
                    } else if (is_field(edges[0]) || is_index(edges[0]))
                        && edges.iter().skip(1).all(|e| is_index(e))
                    {
                        // The child is a field of the parent struct, an element of the parent
                        // container, or an element of a container field. No struct lies
                        // strictly between the two.
                        if is_field(edges[0]) {
                            state.own.insert(*parent);
                        }
                        if !state.is_valid(child) {
                            state.sub.insert(*parent);
                        }
                    } else {
                        // Which structs lie between parent and child is not known here.
                        state.set_unknown(*parent);
                    }
                },
                WriteBack(BorrowNode::LocalRoot(local), _) => {
                    state.copy_validity(*local, srcs[0]);
                },
                PackRefDeep if !self.for_summary => {
                    // The invariant is asserted here, where the function is verified on its
                    // own. In the inlined body which the summary describes it is not.
                    state.set_valid(srcs[0]);
                },
                BorrowLoc | ReadRef => {
                    // The same value.
                    state.touched.remove(&dests[0]);
                    state.copy_validity(dests[0], srcs[0]);
                },
                BorrowField(..) | BorrowVariantField(..) | GetField(..) | GetVariantField(..) => {
                    // One of the nested values.
                    let unknown = state.sub.contains(&srcs[0]);
                    state.touched.remove(&dests[0]);
                    EscapeState::set(&mut state.own, dests[0], unknown);
                    EscapeState::set(&mut state.sub, dests[0], unknown);
                },
                Function(..) if self.is_modelled_native(oper) => {
                    // An invalid value in any argument can show up in any result and behind
                    // any `&mut` argument.
                    let unknown = srcs.iter().any(|src| !state.is_valid(*src));
                    let writes = !self.is_borrow_only(oper);
                    for src in srcs {
                        if self.is_mut_ref(*src) {
                            if unknown {
                                state.set_unknown(*src);
                            }
                            if writes {
                                state.touched.insert(*src);
                            }
                        }
                    }
                    for dest in dests {
                        state.touched.remove(dest);
                        if unknown {
                            state.set_unknown(*dest);
                        } else {
                            state.set_valid(*dest);
                        }
                    }
                },
                Function(..) | Invoke => {
                    // With valid arguments, the callee re-establishes the invariant of what
                    // it was given, and what it returns satisfies its invariant. An argument
                    // which was not checked and is not valid can show up in any result and
                    // behind any `&mut` argument.
                    let unpacked = self
                        .callee(oper)
                        .is_some_and(|callee| accepts_unpacked_mut_params(&callee));
                    let unknown = srcs
                        .iter()
                        .any(|src| !(unpacked && self.is_mut_ref(*src)) && !state.is_valid(*src));
                    for src in srcs {
                        if self.is_mut_ref(*src) {
                            if unknown && self.carries_invariant(*src) {
                                state.set_unknown(*src);
                            } else {
                                state.set_valid(*src);
                            }
                            state.touched.insert(*src);
                        }
                    }
                    for dest in dests {
                        state.touched.remove(dest);
                        if unknown {
                            state.set_unknown(*dest);
                        } else {
                            state.set_valid(*dest);
                        }
                    }
                },
                _ => {
                    for dest in dests {
                        state.touched.remove(dest);
                        state.set_valid(*dest);
                    }
                },
            },
            _ => {},
        }
    }
}

impl DataflowAnalysis for EscapeAnalysis<'_> {}

/// Returns the temporary `base` of a ghost field update `base.g = rhs`.
fn ghost_update_base(update: &Exp) -> Option<TempIndex> {
    let ExpData::Call(_, ast::Operation::Eq, args) = update.as_ref() else {
        return None;
    };
    let ExpData::Call(_, ast::Operation::Select(..), sel_args) = args.first()?.as_ref() else {
        return None;
    };
    match sel_args.first()?.as_ref() {
        ExpData::Temporary(_, base) => Some(*base),
        _ => None,
    }
}
