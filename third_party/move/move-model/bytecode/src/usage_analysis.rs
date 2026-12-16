// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    compositional_analysis::{CompositionalAnalysis, SummaryCache},
    dataflow_analysis::{DataflowAnalysis, TransferFunctions},
    dataflow_domains::{AbstractDomain, JoinResult, SetDomain},
    function_target::{FunctionData, FunctionTarget},
    function_target_pipeline::{FunctionTargetProcessor, FunctionTargetsHolder, FunctionVariant},
    stackless_bytecode::{BorrowNode, Bytecode, Operation, PropKind},
};
use abstract_domain_derive::AbstractDomain;
use itertools::Itertools;
use move_binary_format::file_format::CodeOffset;
use move_core_types::function::ClosureMask;
use move_model::{
    ast::{ConditionKind, FunParamAccessOf, Spec, TempIndex},
    model::{FunId, FunctionEnv, GlobalEnv, QualifiedId, QualifiedInstId, StructId},
    pragmas::VERIFY_PRAGMA,
    spec_derivation,
    ty::Type,
};
use paste::paste;
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
    fmt,
    fmt::Formatter,
};

pub fn get_memory_usage<'env>(target: &FunctionTarget<'env>) -> &'env UsageState {
    target
        .get_annotations()
        .get::<UsageState>()
        .expect("Invariant violation: target not analyzed")
}

/// A summary of the memory accessed / modified per function, both directly and transitively.
#[derive(AbstractDomain, Default, Clone, PartialEq)]
pub struct MemoryUsage {
    // The memory directly used in the function.
    pub direct: SetDomain<QualifiedInstId<StructId>>,
    // The memory transitively used in either the function itself or at least one of its callees.
    pub transitive: SetDomain<QualifiedInstId<StructId>>,
    // The union of the above sets
    pub all: SetDomain<QualifiedInstId<StructId>>,
}

#[derive(AbstractDomain, Default, Clone, PartialEq)]
pub struct UsageState {
    /// The memory accessed by this function. This is the union of the three individual fields
    /// below.
    pub accessed: MemoryUsage,
    /// The memory modified by this function.
    pub modified: MemoryUsage,
    /// The memory declared as invocable-through by `modifies_of` frame
    /// specifications reachable in this function's body — the enclosing
    /// function's own `modifies_of` parameter frames, the struct-field
    /// `modifies_of` declarations that any Invoke may reach, and (via
    /// `subsume_callee`) the same for all callees. Distinct from
    /// `modified` so downstream checks over declared modifies (e.g.
    /// opacity coverage) are not perturbed; consumed by loop-header havoc
    /// collection.
    pub invoke_frame: MemoryUsage,
    /// True if any `modifies_of<f> *` wildcard is reachable in this
    /// function's body or its callees. Deliberately unresolved at
    /// summary time: a pure forwarder's own accessed footprint is empty,
    /// so callers must resolve the wildcard against *their* accessed
    /// footprint at each use site (loop-header havoc, Invoke, etc.).
    pub invoke_frame_wildcard: bool,
    /// True if this function's code, or the code of any function it calls, invokes a
    /// function value whose effects nothing bounds (see `has_unbounded_invoke`). A summary
    /// with this flag set does not account for everything a call to the function does.
    pub unbounded_invoke: bool,
    /// `invoke_frame` without the enclosing function's own parameter frames: the
    /// struct-field frames and the callees' `invoke_frame`s. At a call site, the
    /// parameter frames can be replaced by what the arguments actually modify.
    pub invoke_frame_other: SetDomain<QualifiedInstId<StructId>>,
    /// The memory read or written by the code of this function or its callees, excluding
    /// memory only mentioned by specifications.
    pub code_accessed: SetDomain<QualifiedInstId<StructId>>,
    /// The spec variables (ghost memory) the body of this function may write: its inline
    /// `update`s, everything its callees modify or write in their bodies, and the declared
    /// `update`s of the natives it calls. Unlike `modified`, it excludes this function's own
    /// declared `update`s, which a call of an opaque function applies exactly.
    pub body_modified_spec_vars: SetDomain<QualifiedInstId<StructId>>,
    /// The memory mentioned by the assume expressions in this function.
    pub assumed: MemoryUsage,
    /// The memory mentioned by the assert expressions in this function.
    pub asserted: MemoryUsage,
}

impl MemoryUsage {
    //
    // setters that insert element(s) to related sets
    //

    fn add_direct(&mut self, mem: QualifiedInstId<StructId>) {
        self.direct.insert(mem.clone());
        self.all.insert(mem);
    }

    fn add_transitive(&mut self, mem: QualifiedInstId<StructId>) {
        self.transitive.insert(mem.clone());
        self.all.insert(mem);
    }

    //
    // accessors that further instantiate the memories
    //

    pub fn get_direct_inst(&self, inst: &[Type]) -> BTreeSet<QualifiedInstId<StructId>> {
        self.direct
            .iter()
            .map(|mem| mem.instantiate_ref(inst))
            .collect()
    }

    pub fn get_transitive_inst(&self, inst: &[Type]) -> BTreeSet<QualifiedInstId<StructId>> {
        self.transitive
            .iter()
            .map(|mem| mem.instantiate_ref(inst))
            .collect()
    }

    pub fn get_all_inst(&self, inst: &[Type]) -> BTreeSet<QualifiedInstId<StructId>> {
        self.all
            .iter()
            .map(|mem| mem.instantiate_ref(inst))
            .collect()
    }

    //
    // accessors that uninstantiate the memories
    //

    pub fn get_direct_uninst(&self) -> BTreeSet<QualifiedId<StructId>> {
        self.direct
            .iter()
            .map(|mem| mem.module_id.qualified(mem.id))
            .collect()
    }

    pub fn get_transitive_uninst(&self) -> BTreeSet<QualifiedId<StructId>> {
        self.transitive
            .iter()
            .map(|mem| mem.module_id.qualified(mem.id))
            .collect()
    }

    pub fn get_all_uninst(&self) -> BTreeSet<QualifiedId<StructId>> {
        self.all
            .iter()
            .map(|mem| mem.module_id.qualified(mem.id))
            .collect()
    }
}

macro_rules! generate_inserter {
    ($field:ident, $method:ident) => {
        paste! {
            #[allow(dead_code)]
            fn [<$method _ $field>](&mut self, mem: QualifiedInstId<StructId>) {
                self.$field.$method(mem.clone());
                self.accessed.$method(mem);
            }

            #[allow(dead_code)]
            fn [<$method _ $field _iter>](
                &mut self,
                mems: impl Iterator<Item = QualifiedInstId<StructId>>
            ) {
                for mem in mems {
                    self.[<$method _ $field>](mem);
                }
            }
        }
    };
}

/// Generated functions
impl UsageState {
    generate_inserter!(accessed, add_direct);

    generate_inserter!(accessed, add_transitive);

    generate_inserter!(modified, add_direct);

    generate_inserter!(modified, add_transitive);

    generate_inserter!(assumed, add_direct);

    generate_inserter!(assumed, add_transitive);

    generate_inserter!(asserted, add_direct);

    generate_inserter!(asserted, add_transitive);
}

/// Direct-only inserters for `invoke_frame`: it does not participate in the
/// `accessed` union (unlike `modified`, an invocable-through frame is a
/// distinct concept from an actually-accessed memory).
impl UsageState {
    fn add_direct_invoke_frame(&mut self, mem: QualifiedInstId<StructId>) {
        self.invoke_frame.direct.insert(mem.clone());
        self.invoke_frame.all.insert(mem);
    }

    fn add_transitive_invoke_frame_iter(
        &mut self,
        mems: impl Iterator<Item = QualifiedInstId<StructId>>,
    ) {
        for mem in mems {
            self.invoke_frame.transitive.insert(mem.clone());
            self.invoke_frame.all.insert(mem);
        }
    }
}

/// Helpers for the abstract interpretation process
impl UsageState {
    fn subsume_callee(&mut self, env: &GlobalEnv, callee: &Self, inst: &[Type]) {
        self.body_modified_spec_vars.extend(
            callee
                .modified
                .all
                .iter()
                .filter(|mem| env.get_struct_qid(mem.to_qualified_id()).is_ghost_memory())
                .chain(callee.body_modified_spec_vars.iter())
                .map(|mem| mem.instantiate_ref(inst)),
        );
        self.add_transitive_accessed_iter(callee.accessed.get_all_inst(inst).into_iter());
        self.add_transitive_modified_iter(callee.modified.get_all_inst(inst).into_iter());
        self.add_transitive_assumed_iter(callee.assumed.get_all_inst(inst).into_iter());
        self.add_transitive_asserted_iter(callee.asserted.get_all_inst(inst).into_iter());
        self.code_accessed.extend(
            callee
                .code_accessed
                .iter()
                .map(|mem| mem.instantiate_ref(inst)),
        );
        let callee_invoke_frame = callee.invoke_frame.get_all_inst(inst);
        self.invoke_frame_other
            .extend(callee_invoke_frame.iter().cloned());
        self.add_transitive_invoke_frame_iter(callee_invoke_frame.into_iter());
        self.invoke_frame_wildcard |= callee.invoke_frame_wildcard;
        self.unbounded_invoke |= callee.unbounded_invoke;
    }
}

/// The spec variables (ghost memory) the `update` clauses of `spec` write.
fn declared_spec_var_updates(env: &GlobalEnv, spec: &Spec) -> Vec<QualifiedInstId<StructId>> {
    spec.conditions
        .iter()
        .filter(|cond| matches!(cond.kind, ConditionKind::Update))
        .filter_map(|cond| cond.additional_exps.first()?.extract_ghost_mem_access(env))
        .map(|(mem, _, _)| mem)
        .collect()
}

struct MemoryUsageAnalysis<'a> {
    cache: SummaryCache<'a>,
    /// The function analyzed, and the summary its own recursive calls stand for.
    fun_id: QualifiedId<FunId>,
    own_summary: Option<UsageState>,
}

impl DataflowAnalysis for MemoryUsageAnalysis<'_> {}

impl CompositionalAnalysis<UsageState> for MemoryUsageAnalysis<'_> {
    fn to_summary(&self, state: UsageState, _fun_target: &FunctionTarget) -> UsageState {
        state
    }
}

impl TransferFunctions for MemoryUsageAnalysis<'_> {
    type State = UsageState;

    const BACKWARD: bool = false;

    fn execute(&self, state: &mut Self::State, code: &Bytecode, _offset: CodeOffset) {
        use Bytecode::*;
        use Operation::*;
        use PropKind::*;

        match code {
            // memory accesses in operations
            Call(_, _, oper, _, _) => match oper {
                Function(mid, fid, inst)
                | OpaqueCallBegin(mid, fid, inst)
                | OpaqueCallEnd(mid, fid, inst) => {
                    let callee_id = mid.qualified(*fid);
                    let env = self.cache.global_env();
                    // The function under analysis is held out of the targets: a recursive
                    // call of it stands for its summary so far.
                    let own_summary = self
                        .own_summary
                        .as_ref()
                        .filter(|_| callee_id == self.fun_id);
                    if let Some(summary) = self
                        .cache
                        .get::<UsageState>(callee_id, &FunctionVariant::Baseline)
                        .or(own_summary)
                    {
                        state.subsume_callee(env, summary, inst);
                    } else {
                        let callee = env.get_function(callee_id);
                        if callee.no_verified_bytecode() {
                            // A native or intrinsic has no summary; a call of it performs its
                            // declared updates in the calling body.
                            for mem in declared_spec_var_updates(env, &callee.get_spec()) {
                                state
                                    .body_modified_spec_vars
                                    .insert(mem.instantiate_ref(inst));
                            }
                        }
                    }
                },
                MoveTo(mid, sid, inst)
                | MoveFrom(mid, sid, inst)
                | BorrowGlobal(mid, sid, inst) => {
                    let mem = mid.qualified_inst(*sid, inst.to_owned());
                    state.code_accessed.insert(mem.clone());
                    state.add_direct_modified(mem);
                },
                WriteBack(BorrowNode::GlobalRoot(mem), _) => {
                    state.code_accessed.insert(mem.clone());
                    state.add_direct_modified(mem.clone());
                },
                Exists(mid, sid, inst) | GetGlobal(mid, sid, inst) => {
                    let mem = mid.qualified_inst(*sid, inst.to_owned());
                    state.code_accessed.insert(mem.clone());
                    state.add_direct_accessed(mem);
                },
                _ => {},
            },
            // memory accesses in expressions
            Prop(_, kind, exp) => match kind {
                Assume => state.add_direct_assumed_iter(
                    exp.used_memory(self.cache.global_env())
                        .into_iter()
                        .map(|(usage, _)| usage),
                ),
                Assert => state.add_direct_asserted_iter(
                    exp.used_memory(self.cache.global_env())
                        .into_iter()
                        .map(|(usage, _)| usage),
                ),
                Modifies => {
                    // do nothing, as the `modifies` memories are captured by other sets
                },
            },
            _ => {},
        }
    }
}

impl MemoryUsageAnalysis<'_> {
    /// Compute usage information for the given spec. This spec maybe injected in later
    /// phases into the code, but we need to account for it's memory usage already here
    /// as spec injection itself depends on this information.
    fn compute_spec_usage(&self, spec: &Spec, state: &mut UsageState) {
        use ConditionKind::*;
        for cond in &spec.conditions {
            let mut used_memory = cond.exp.used_memory(self.cache.global_env());
            for exp in &cond.additional_exps {
                used_memory.extend(exp.used_memory(self.cache.global_env()));
            }
            match &cond.kind {
                Ensures | AbortsIf | Emits => {
                    state.add_direct_asserted_iter(used_memory.into_iter().map(|(usage, _)| usage));
                },
                _ => {
                    state.add_direct_assumed_iter(used_memory.into_iter().map(|(usage, _)| usage));
                },
            }
        }
        // Add target of spec update to modified memory
        for mem in declared_spec_var_updates(self.cache.global_env(), spec) {
            state.add_direct_modified(mem);
        }

        // Handle memory update of the specs in the function body
        for impl_spec in spec.on_impl.values() {
            for mem in declared_spec_var_updates(self.cache.global_env(), impl_spec) {
                state.body_modified_spec_vars.insert(mem.clone());
                state.add_direct_modified(mem);
            }
        }
    }

    /// Add memory declared as invocable-through by `modifies_of` frame
    /// specifications to the modified summary of any function that invokes a
    /// function value. Without this, a helper whose only effect is invoking
    /// its declared parameter has an empty `modified` summary, and callers
    /// that inherit that summary (e.g. loop-header havoc collection) miss
    /// the frame — the effect propagates through arbitrary call depth via
    /// the existing `subsume_callee` transitive closure.
    ///
    /// Sources of Invoke frame memory (all unioned; provenance of the
    /// invoked value is not tracked at this stage):
    /// - The enclosing function's `modifies_of` parameter frames — a
    ///   `modifies_of<f> *` wildcard falls back to the current summary's
    ///   accessed footprint.
    /// - Struct fields with `modifies_of` declarations, whose field type
    ///   may match the invoked value's type — same wildcard treatment.
    ///
    /// Foreign type-parameter contexts (a struct spec's or the enclosing
    /// function's `*` fallback) set the wildcard flag instead of being
    /// inserted with a mis-scoped instantiation.
    fn compute_invoke_usage(&self, target: &FunctionTarget, state: &mut UsageState) {
        use Bytecode::*;
        use Operation::*;
        let env = self.cache.global_env();
        let has_invoke = target
            .get_bytecode()
            .iter()
            .any(|bc| matches!(bc, Call(_, _, Invoke, _, _)));
        if !has_invoke {
            return;
        }
        if has_unbounded_invoke(target) {
            state.unbounded_invoke = true;
        }
        let mem_is_closed =
            |mem: &QualifiedInstId<StructId>| mem.inst.iter().all(|ty| !ty.is_open());
        let mut wildcard = false;
        // Parameter-declared frames of the enclosing function.
        for access in target.func_env.get_fun_param_access_of() {
            if access.frame_spec.modifies_all {
                wildcard = true;
            }
            for mem in &access.old_memory {
                if mem_is_closed(mem) {
                    state.add_direct_invoke_frame(mem.clone());
                } else {
                    wildcard = true;
                }
            }
        }
        // Struct-field-declared frames from anywhere in the program.
        //
        // The type-match gate would need per-invocation-operand-type
        // filtering (fat_loop.rs applies that at loop granularity); at the
        // function-summary layer we don't know which Invoke reaches which
        // caller, so we union the frames of every field whose type is a
        // function type at all. Safe over-approximation for `invoke_frame`.
        for module_env in env.get_modules() {
            for struct_env in module_env.get_structs() {
                for access in struct_env.get_field_access_of() {
                    if !struct_env
                        .fields_named(access.fun_param)
                        .any(|f| matches!(f.get_type().skip_reference(), Type::Fun(..)))
                    {
                        continue;
                    }
                    if access.frame_spec.modifies_all {
                        wildcard = true;
                    }
                    for mem in &access.old_memory {
                        if mem_is_closed(mem) {
                            state.add_direct_invoke_frame(mem.clone());
                            state.invoke_frame_other.insert(mem.clone());
                        } else {
                            wildcard = true;
                        }
                    }
                }
            }
        }
        // The wildcard is intentionally NOT resolved here against the
        // summarized function's accessed footprint: for a pure forwarder
        // (`fun apply(f, s) { f(s) }` with `modifies_of<f> *`) that
        // footprint is empty, and a caller inheriting the summary via
        // `subsume_callee` would then havoc nothing. Propagate the flag
        // and let each use site resolve it against its own footprint.
        if wildcard {
            state.invoke_frame_wildcard = true;
        }
    }

    /// Accounts for closures handed to a callee that leaves their frame to the call site.
    ///
    /// See [`deferred_closure_targets`]: the callee's own summary records none of what such
    /// a closure does, so the function making the call carries it, exactly as if it had
    /// invoked the closure itself.
    fn compute_deferred_closure_usage(&self, target: &FunctionTarget, state: &mut UsageState) {
        let env = self.cache.global_env();
        let code = target.get_bytecode();
        let summaries = |id: QualifiedId<FunId>| {
            self.cache
                .get::<UsageState>(id, &FunctionVariant::Baseline)
                .cloned()
        };
        let closures = closures_with_known_footprint(
            env,
            target.func_env.get_qualified_id(),
            code,
            &summaries,
            &|fun_id, inst| {
                contract_effects_reached(env, self.cache.targets(), &summaries, fun_id, inst)
            },
        );
        for bc in code {
            let Bytecode::Call(_, _, Operation::Function(mid, fid, _), srcs, _) = bc else {
                continue;
            };
            let callee = env.get_function(mid.qualified(*fid));
            for closure in deferred_closure_targets(&callee, srcs, &closures) {
                state.add_transitive_modified_iter(closure.writes.iter().cloned());
                state.add_transitive_accessed_iter(closure.accessed.iter().cloned());
            }
        }
    }
}

/// Whether the postcondition of `fun` at `inst` may only be related to its result over an
/// actual transition of the function.
///
/// A behavioral predicate over `fun` is evaluated in the memory its contract observes
/// (`behavioral_target_memory`). The `result_of` axiom relates that memory to the
/// contract's postcondition. When a call to `fun` writes none of that memory, one memory
/// state is both the pre- and the post-state of any call, and the postcondition holds at
/// every state the function does not abort in; otherwise the postcondition holds only
/// between the pre- and post-state of an actual call, and a postcondition such as
/// `v == old(v) + 1` is false at any other pair, including a single state. The Boogie
/// backend then guards the axiom with a transition witness which only an assumed
/// `ensures_of` establishes, and spec inference anchors the carrier it substitutes for
/// such a call by the `ensures_of` fact of the call.
///
/// A function writing none of that memory still has its `result_of` axiom quantified over
/// a pair of states once its contract reads the pre-state (`old(..)` or a pre-state `let`):
/// a clause relating the two states (`v == old(v)`, or a post-state read next to a
/// pre-state `let`) is false off the diagonal and would force the abort condition there.
/// Such a function is guarded too, unless every `ensures` clause reads the pre-state
/// alone, which holds at any pair.
///
/// Unknown effects (`call_effects` returns `None`) are treated as writes.
pub fn behavioral_transition_guarded(
    env: &GlobalEnv,
    fun_id: QualifiedId<FunId>,
    inst: &[Type],
    summary_of: &dyn Fn(QualifiedId<FunId>) -> Option<UsageState>,
) -> bool {
    let fun = env.get_function(fun_id);
    let old_memory = spec_derivation::behavioral_old_memory_instantiated(&fun, inst);
    let mut observed = spec_derivation::behavioral_target_memory(env, fun_id, inst);
    observed.extend(old_memory.iter().cloned());
    if observed.is_empty() {
        return false;
    }
    let may_write = match call_effects(env, fun_id, inst, summary_of) {
        None => true,
        Some(effects) => observed.iter().any(|mem| effects.writes.contains(mem)),
    };
    may_write || (!old_memory.is_empty() && !spec_derivation::fun_ensures_are_pre_state_only(&fun))
}

/// Whether `behavioral_transition_guarded` may hold for `fun_id` at some instantiation of its
/// type parameters, over-approximated. At the identity instantiation, the memory selected
/// by a bare type parameter (the `T` in `object::spec_exists_at<T>`) is not resolved, and a
/// resource read at a type parameter (`R<T>`) differs from one written at a concrete type
/// (`R<u64>`); either may become guarded once instantiated. So a function with such memory
/// counts as guarded, and observed and written memory are compared by struct only.
pub fn behavioral_transition_guarded_at_some_instance(
    env: &GlobalEnv,
    fun_id: QualifiedId<FunId>,
    summary_of: &dyn Fn(QualifiedId<FunId>) -> Option<UsageState>,
) -> bool {
    let fun = env.get_function(fun_id);
    let inst: Vec<Type> = (0..fun.get_type_parameter_count())
        .map(|idx| Type::TypeParameter(idx as u16))
        .collect();
    if behavioral_transition_guarded(env, fun_id, &inst, summary_of) {
        return true;
    }
    let spec = fun.get_spec();
    let generic_aborts = || {
        !spec_derivation::spec_aborts_are_exact(env, fun_id)
            && spec_derivation::derive_fun_aborts_conditions(env, fun_id, &inst).is_some_and(
                |aborts| {
                    aborts
                        .iter()
                        .any(|exp| !exp.directly_generic_used_memory(env).is_empty())
                },
            )
    };
    if !fun.get_spec_generic_used_memory().is_empty()
        || !fun.get_spec_generic_old_memory().is_empty()
        || spec.conditions.iter().any(|cond| {
            matches!(cond.kind, ConditionKind::LetPre(..))
                && !cond.exp.directly_generic_used_memory(env).is_empty()
        })
        || generic_aborts()
    {
        return true;
    }
    let mut observed = spec_derivation::behavioral_target_memory(env, fun_id, &inst);
    observed.extend(spec_derivation::behavioral_old_memory_instantiated(
        &fun, &inst,
    ));
    match call_effects(env, fun_id, &inst, summary_of) {
        None => !observed.is_empty(),
        Some(effects) => observed.iter().any(|mem| {
            effects
                .writes
                .iter()
                .any(|write| write.module_id == mem.module_id && write.id == mem.id)
        }),
    }
}

/// `behavioral_transition_guarded` over the usage summaries recorded in `targets`.
pub fn behavioral_transition_guarded_in(
    env: &GlobalEnv,
    targets: &FunctionTargetsHolder,
    fun_id: QualifiedId<FunId>,
    inst: &[Type],
) -> bool {
    behavioral_transition_guarded(env, fun_id, inst, &|callee| {
        targets
            .get_data(&callee, &FunctionVariant::Baseline)
            .and_then(|data| data.annotations.get::<UsageState>().cloned())
    })
}

/// The functions each function's body calls, with their type arguments, as the bodies were
/// before the spec instrumentation cleared or rewrote them (`record_calls_before_instrumentation`).
/// A function without a body then is absent.
#[derive(Clone, Default)]
pub struct CallsBeforeInstrumentation(
    pub BTreeMap<QualifiedId<FunId>, Vec<(QualifiedId<FunId>, Vec<Type>)>>,
);

/// The function calls in `code`, an opaque call marked by `OpaqueCallBegin` included.
fn calls_in(code: &[Bytecode]) -> Vec<(QualifiedId<FunId>, Vec<Type>)> {
    code.iter()
        .filter_map(|bc| match bc {
            Bytecode::Call(_, _, Operation::Function(mid, fid, targs), _, _)
            | Bytecode::Call(_, _, Operation::OpaqueCallBegin(mid, fid, targs), _, _) => {
                Some((mid.qualified(*fid), targs.clone()))
            },
            _ => None,
        })
        .collect()
}

/// Records `CallsBeforeInstrumentation` for every function in `targets` with a body, so that
/// [`write_bound_in`] can walk the code after the instrumentation has cleared bodies.
pub fn record_calls_before_instrumentation(env: &GlobalEnv, targets: &FunctionTargetsHolder) {
    let calls = targets
        .get_funs()
        .filter_map(|fun_id| {
            let data = targets.get_data(&fun_id, &FunctionVariant::Baseline)?;
            (!data.code.is_empty()).then(|| (fun_id, calls_in(&data.code)))
        })
        .collect();
    env.set_extension(CallsBeforeInstrumentation(calls));
}

/// A bound on what a call to `fun_id` at `inst` may write, over the usage summaries recorded
/// in `targets` and the calls recorded before instrumentation: [`call_effects`], what the
/// functions encoded from their contracts that its code reaches write
/// ([`contract_effects_reached`]), and the declared frames of its function-typed parameters.
/// `None` when any of these is not known, including a function-typed parameter without a
/// declared frame; a body cleared by the instrumentation does not make it unknown.
pub fn write_bound_in(
    env: &GlobalEnv,
    targets: &FunctionTargetsHolder,
    fun_id: QualifiedId<FunId>,
    inst: &[Type],
) -> Option<BTreeSet<QualifiedInstId<StructId>>> {
    let summary_of = |callee: QualifiedId<FunId>| {
        targets
            .get_data(&callee, &FunctionVariant::Baseline)
            .and_then(|data| data.annotations.get::<UsageState>().cloned())
    };
    let fun = env.get_function(fun_id);
    let mut writes = call_effects(env, fun_id, inst, &summary_of)?.writes;
    if !is_encoded_from_contract(&fun) {
        let recorded = env.get_extension::<CallsBeforeInstrumentation>();
        let calls_of = |id: QualifiedId<FunId>| recorded.as_ref()?.0.get(&id).cloned();
        let reached = contract_effects_reached_by(env, &calls_of, &summary_of, fun_id, inst)?;
        writes.extend(reached.effects.writes);
    }
    for access in fun_param_frames(&fun, inst, true)? {
        writes.extend(
            access
                .old_memory
                .iter()
                .map(|mem| mem.instantiate_ref(inst)),
        );
    }
    Some(writes)
}

/// The declared frames of `fun`'s function-typed parameters. `None` when one is a wildcard or
/// names open memory at `inst`, or is undeclared and `undeclared_unknown`; an undeclared frame
/// is otherwise skipped.
fn fun_param_frames<'a>(
    fun: &'a FunctionEnv,
    inst: &[Type],
    undeclared_unknown: bool,
) -> Option<Vec<&'a FunParamAccessOf>> {
    let accesses = fun.get_fun_param_access_of();
    let mut frames = vec![];
    for param in fun.get_parameters() {
        if !param.1.skip_reference().is_function() {
            continue;
        }
        let Some(access) = accesses.iter().find(|access| access.fun_param == param.0) else {
            if undeclared_unknown {
                return None;
            }
            continue;
        };
        if access.frame_spec.modifies_all
            || access.frame_spec.reads_all
            || frame_names_open_memory(access, inst)
        {
            return None;
        }
        frames.push(access);
    }
    Some(frames)
}

/// What a closure built in some function writes and accesses, as the prover sees a call to
/// its target.
#[derive(Clone, Debug)]
pub struct ClosureEffects {
    /// Every resource a call to the target can write, instantiated.
    pub writes: BTreeSet<QualifiedInstId<StructId>>,
    /// Every resource a call to the target can read or write, instantiated.
    pub accessed: BTreeSet<QualifiedInstId<StructId>>,
}

/// Whether a call to `fun` is encoded from its contract rather than from a verified body: a
/// native, or an opaque function under `pragma verify = false`. Its usage summary does not
/// record what its `modifies` frame declares.
pub fn is_encoded_from_contract(fun: &FunctionEnv) -> bool {
    fun.is_native() || (fun.is_opaque() && fun.is_pragma_false(VERIFY_PRAGMA))
}

/// Whether nothing proves `fun`'s own contract: a function without verified bytecode (native or
/// intrinsic), or an opaque function whose verification is switched off (`pragma verify =
/// false` on it or its module; a function merely outside the verification targets is proved
/// elsewhere). Differs from `is_encoded_from_contract` only by also covering intrinsics, lemmas
/// and unverified inline functions.
pub fn has_no_own_proof(fun: &FunctionEnv) -> bool {
    fun.no_verified_bytecode() || is_encoded_from_contract(fun)
}

/// What a call to `fun_id` at `inst` writes and accesses, as the prover encodes the call:
/// `None` when that is not known.
///
/// - A native, or an opaque function under `pragma verify = false`, is encoded from its
///   contract, so its declared `modifies` frame is what it writes; for the opaque function,
///   a call also havocs what its body writes outside that frame, which is added from its
///   usage summary. A frame that is a wildcard, or that names memory through a bare type
///   parameter, is not a known set.
/// - Any other function is described by its usage summary, which `summary_of` supplies. It
///   is not known when there is no summary (a member of a recursive cycle whose summary is
///   still being computed), or when the summary has `unbounded_invoke` or a wildcard invoke
///   frame: some function value it runs has effects nothing records.
///
/// A function encoded from its contract also writes and accesses what the declared frames
/// of its function-typed parameters allow: its contract may speak of invoking them whatever
/// its body does, and a native has no body to summarize. With a wildcard frame, or an
/// undeclared one on a native or intrinsic, the effects are not known.
pub fn call_effects(
    env: &GlobalEnv,
    fun_id: QualifiedId<FunId>,
    inst: &[Type],
    summary_of: &dyn Fn(QualifiedId<FunId>) -> Option<UsageState>,
) -> Option<ClosureEffects> {
    let fun = env.get_function(fun_id);
    let mut effects = own_call_effects(env, &fun, fun_id, inst, summary_of)?;
    let native = fun.is_native_or_intrinsic();
    if native || is_encoded_from_contract(&fun) {
        // An undeclared frame of a Move function is empty, or left to the call site, whose
        // function accounts for it ([`deferred_closure_targets`]).
        for access in fun_param_frames(&fun, inst, native)? {
            effects.writes.extend(
                access
                    .old_memory
                    .iter()
                    .map(|mem| mem.instantiate_ref(inst)),
            );
            effects.accessed.extend(
                access
                    .used_memory
                    .iter()
                    .map(|mem| mem.instantiate_ref(inst)),
            );
        }
        effects.accessed.extend(effects.writes.iter().cloned());
    }
    Some(effects)
}

/// Whether a function-typed parameter's declared frame, at `inst`, still names memory through a
/// type parameter. Such a frame is not a known set, as for a function's own `modifies` frame
/// ([`own_call_effects`]): an open `G<T>` does not cover the concrete `G<u64>` a caller's
/// instantiation makes of it.
fn frame_names_open_memory(access: &FunParamAccessOf, inst: &[Type]) -> bool {
    access
        .old_memory
        .iter()
        .chain(access.used_memory.iter())
        .any(|mem| mem.instantiate_ref(inst).inst.iter().any(|ty| ty.is_open()))
}

/// [`call_effects`] without the frames of a native's function-typed parameters.
fn own_call_effects(
    env: &GlobalEnv,
    fun: &FunctionEnv,
    fun_id: QualifiedId<FunId>,
    inst: &[Type],
    summary_of: &dyn Fn(QualifiedId<FunId>) -> Option<UsageState>,
) -> Option<ClosureEffects> {
    if is_encoded_from_contract(fun) {
        let mut writes = BTreeSet::new();
        if let Some(frame) = fun.get_frame_spec() {
            if frame.modifies_all {
                return None;
            }
            for target in &frame.modifies_targets {
                let Type::Struct(mid, sid, targs) =
                    env.get_node_type(target.node_id()).skip_reference().clone()
                else {
                    return None;
                };
                let mem = mid.qualified_inst(sid, targs).instantiate(inst);
                if mem.inst.iter().any(|ty| ty.is_open()) {
                    return None;
                }
                writes.insert(mem);
            }
        }
        let mut accessed = writes.clone();
        accessed.extend(fun.get_spec_used_memory_instantiated(inst));
        // A direct call also havocs what the body writes outside the frame, so a closure
        // over this target must be charged with the same.
        if !fun.is_native() {
            let summary = summary_of(fun_id)?;
            if summary.unbounded_invoke || summary.invoke_frame_wildcard {
                return None;
            }
            writes.extend(summary.modified.get_all_inst(inst));
            writes.extend(summary.invoke_frame.get_all_inst(inst));
            accessed.extend(summary.accessed.get_all_inst(inst));
            accessed.extend(writes.iter().cloned());
        }
        return Some(ClosureEffects { writes, accessed });
    }
    let summary = summary_of(fun_id)?;
    if summary.unbounded_invoke || summary.invoke_frame_wildcard {
        return None;
    }
    let mut writes = summary.modified.get_all_inst(inst);
    writes.extend(summary.invoke_frame.get_all_inst(inst));
    let mut accessed = summary.accessed.get_all_inst(inst);
    accessed.extend(writes.iter().cloned());
    Some(ClosureEffects { writes, accessed })
}

/// Whether `target` invokes a function value whose effects nothing bounds (see
/// `UsageState::unbounded_invoke`).
///
/// An invocation is bounded only when its operand is one of the function's own parameters,
/// never reassigned in the body, whose argument is checked against a bound at every call
/// site, capture and invocation (`check_fun_arg_frames`, which runs in every mode): the
/// declared `modifies_of`/`reads_of` frame (the writes are in `invoke_frame`), the empty
/// frame when there is no declaration, or, for an opaque function, a frame left to the call
/// site, which must supply a closure with known effects. Any other operand -- a value read
/// from storage or a struct field, a local of any other origin -- is unbounded.
///
/// The check runs on target modules only, and a caller that forwards or captures its own
/// parameter is itself bounded only by its callers. So an undeclared parameter of a
/// transparent function is bounded only when the function and all its transitive users are in
/// target modules ([`used_only_from_targets`]), and no dependency names a target module at all
/// ([`no_dependency_uses_target`]), so that no dependency code can reach one of its functions.
/// A function value a target stores in a dependency's own struct is outside both conditions;
/// the check at the store relies on the field's frame, as for any stored parameter.
fn has_unbounded_invoke(target: &FunctionTarget) -> bool {
    let fun = target.func_env;
    let params = fun.get_parameters();
    let code = target.get_bytecode();
    let reassigned: BTreeSet<TempIndex> = code.iter().flat_map(|bc| bc.dests()).collect();
    let all_uses_checked = OnceCell::new();
    let bounded_param = |idx: TempIndex| {
        idx < params.len()
            && !reassigned.contains(&idx)
            && params[idx].1.skip_reference().is_function()
            && (fun.is_opaque()
                || fun
                    .get_fun_param_access_of()
                    .iter()
                    .any(|access| access.fun_param == params[idx].0)
                || *all_uses_checked.get_or_init(|| all_callers_checked(fun)))
    };
    code.iter().any(|bc| match bc {
        Bytecode::Call(_, _, Operation::Invoke, srcs, _) => {
            srcs.last().is_none_or(|operand| !bounded_param(*operand))
        },
        _ => false,
    })
}

/// Whether every site that can supply a function-typed argument to `fun` is checked against the
/// parameter's frame: `fun` and all its transitive users are in target modules, and no
/// dependency names a target module ([`no_dependency_uses_target`]). An undeclared parameter of
/// a transparent function is bounded by the empty frame only then, whether the function invokes
/// it or forwards it.
pub fn all_callers_checked(fun: &FunctionEnv) -> bool {
    let env = fun.module_env.env;
    if !no_dependency_uses_target(env) {
        return false;
    }
    if !env.has_extension::<UsedOnlyFromTargets>() {
        env.set_extension(UsedOnlyFromTargets::default());
    }
    let cache = env
        .get_extension::<UsedOnlyFromTargets>()
        .expect("extension set above");
    let id = fun.get_qualified_id();
    if let Some(answer) = cache.0.borrow().get(&id) {
        return *answer;
    }
    let answer = used_only_from_targets(fun);
    cache.0.borrow_mut().insert(id, answer);
    answer
}

/// Cached answers of [`used_only_from_targets`], per function.
#[derive(Default)]
struct UsedOnlyFromTargets(std::cell::RefCell<BTreeMap<QualifiedId<FunId>, bool>>);

/// Whether `fun` and every function that reaches it through calls and closure constructions
/// (`FunctionEnv::get_using_functions`, transitively) are in target modules. `false` when a
/// user set is not available.
fn used_only_from_targets(fun: &FunctionEnv) -> bool {
    let env = fun.module_env.env;
    let mut visited = BTreeSet::new();
    let mut todo = vec![fun.get_qualified_id()];
    while let Some(id) = todo.pop() {
        if !visited.insert(id) {
            continue;
        }
        let user = env.get_function(id);
        if !user.module_env.is_target() {
            return false;
        }
        let Some(users) = user.get_using_functions() else {
            return false;
        };
        todo.extend(users);
    }
    true
}

/// Cached answer of [`no_dependency_uses_target`].
struct NoDependencyUsesTarget(bool);

/// Whether no module outside the target modules uses one of them, in code or in specifications.
/// Always true in a package build, where a dependency cannot name the package being verified;
/// false only when a dependency source names a target module.
fn no_dependency_uses_target(env: &GlobalEnv) -> bool {
    if let Some(cached) = env.get_extension::<NoDependencyUsesTarget>() {
        return cached.0;
    }
    let answer = env.get_modules().filter(|m| !m.is_target()).all(|m| {
        m.get_used_modules(true)
            .iter()
            .all(|id| !env.get_module(*id).is_target())
    });
    env.set_extension(NoDependencyUsesTarget(answer));
    answer
}

/// The closures built in `code` whose effects the prover can state, by the temporary each is
/// bound to.
///
/// A closure qualifies when:
///
/// - its temporary is defined exactly once, by the `Closure` operation (a closure rebuilt in
///   a loop, or overwritten, has no single target);
/// - its target is not `enclosing`, the function being analysed, whose summary is still
///   being computed;
/// - its target leaves none of its own function-typed parameters' frames to its call sites:
///   such a target's effects omit the closure it runs, so a closure that partially applies it
///   (`|y| apply(h, y)`, lowered to `Closure(apply, [h])`) would hide the captured `h`;
/// - every function-typed parameter of its target is captured, in a target module: the
///   target's summary bounds what invoking such a parameter writes by the check made on the
///   value supplied for it, which for a closure is the capture check; a value supplied by
///   whoever invokes the closure is not checked (see [`closure_target_effects`]);
/// - a call to its target has known effects ([`call_effects`]): for a native or an
///   unverified opaque function, its declared frame; otherwise its usage summary together with
///   what the functions encoded from their contracts that its code reaches do
///   ([`contract_effects_reached`], as `reached_of` returns it, within `enclosing`), which the
///   summary omits;
/// - those effects write no spec variable (ghost memory): a call-site havoc never covers
///   one, so deferring would drop the write.
///
/// Every analysis that needs a closure's effects, and every check that decides whether a
/// callee may leave a closure's frame to its call site, must use this one set, so that a
/// closure is deferred exactly when its effects are accounted for. Any other closure has no
/// footprint, and an undeclared frame stays empty for it.
pub fn closures_with_known_footprint(
    env: &GlobalEnv,
    enclosing: QualifiedId<FunId>,
    code: &[Bytecode],
    summary_of: &dyn Fn(QualifiedId<FunId>) -> Option<UsageState>,
    reached_of: &dyn Fn(QualifiedId<FunId>, &[Type]) -> Option<ReachedEffects>,
) -> BTreeMap<TempIndex, ClosureEffects> {
    let mut def_counts: BTreeMap<TempIndex, usize> = BTreeMap::new();
    for bc in code {
        for dest in bc.dests() {
            *def_counts.entry(dest).or_default() += 1;
        }
    }
    code.iter()
        .filter_map(|bc| match bc {
            Bytecode::Call(_, dests, Operation::Closure(mid, fid, targs, mask), _, _)
                if dests.len() == 1 && def_counts[&dests[0]] == 1 =>
            {
                let target_id = mid.qualified(*fid);
                let mut effects = closure_target_effects(
                    env,
                    enclosing,
                    target_id,
                    targs,
                    Some(*mask),
                    summary_of,
                )?;
                if !is_encoded_from_contract(&env.get_function(target_id)) {
                    let reached = reached_of(target_id, targs)?.within(env, enclosing)?;
                    if reached
                        .writes
                        .iter()
                        .any(|mem| env.get_struct_qid(mem.to_qualified_id()).is_ghost_memory())
                    {
                        return None;
                    }
                    effects.accessed.extend(reached.writes.iter().cloned());
                    effects.writes.extend(reached.writes);
                    effects.accessed.extend(reached.accessed);
                }
                Some((dests[0], effects))
            },
            _ => None,
        })
        .collect()
}

/// The effects of a closure over `target_id` at `targs` built in `enclosing`, when the prover
/// can state them: every condition of [`closures_with_known_footprint`] except the single
/// definition of the closure's temporary.
///
/// With `captured`, the closure's mask, a target whose function-typed parameters are all
/// captured qualifies: each captured value is checked against the parameter's frame where the
/// closure is built (`check_fun_arg_frames`), which bounds what the target writes through it.
/// That check runs on target modules only, and a parameter of `enclosing` captured there is
/// bounded by its frame only if every caller of `enclosing` is checked too. So the mask counts
/// only when `enclosing` is in a target module and no dependency uses a target module
/// ([`no_dependency_uses_target`]): a dependency calling `enclosing` supplies the value unchecked.
/// A value supplied by whoever invokes the closure is not checked against it, so a target
/// with an uncaptured function-typed parameter never qualifies. The effects include each
/// captured parameter's declared frame; a `*` frame makes them unknown. A native or intrinsic
/// target qualifies only when every function-typed parameter declares a frame: its contract
/// says nothing about what it does through an undeclared one.
pub fn closure_target_effects(
    env: &GlobalEnv,
    enclosing: QualifiedId<FunId>,
    target_id: QualifiedId<FunId>,
    targs: &[Type],
    captured: Option<ClosureMask>,
    summary_of: &dyn Fn(QualifiedId<FunId>) -> Option<UsageState>,
) -> Option<ClosureEffects> {
    let target = env.get_function(target_id);
    let captured = captured.filter(|_| {
        env.get_function(enclosing).module_env.is_target() && no_dependency_uses_target(env)
    });
    let takes_fun_value = target
        .get_parameters()
        .iter()
        .enumerate()
        .any(|(i, param)| {
            param.1.skip_reference().is_function()
                && !captured.is_some_and(|mask| mask.is_captured(i))
        });
    let defers_itself = target
        .get_parameters()
        .iter()
        .any(|param| target.leaves_fun_param_frame_to_call_site(param.0));
    let undeclared_native_param = target.is_native_or_intrinsic()
        && target.get_parameters().iter().any(|param| {
            param.1.skip_reference().is_function()
                && !target
                    .get_fun_param_access_of()
                    .iter()
                    .any(|access| access.fun_param == param.0)
        });
    if takes_fun_value || target_id == enclosing || defers_itself || undeclared_native_param {
        return None;
    }
    let mut effects = call_effects(env, target_id, targs, summary_of)?;
    for access in target.get_fun_param_access_of() {
        if access.frame_spec.modifies_all
            || access.frame_spec.reads_all
            || frame_names_open_memory(access, targs)
        {
            return None;
        }
        effects.writes.extend(
            access
                .old_memory
                .iter()
                .map(|mem| mem.instantiate_ref(targs)),
        );
        effects.accessed.extend(
            access
                .used_memory
                .iter()
                .map(|mem| mem.instantiate_ref(targs)),
        );
    }
    effects.accessed.extend(effects.writes.iter().cloned());
    Some(effects).filter(|effects| {
        !effects
            .writes
            .iter()
            .any(|mem| env.get_struct_qid(mem.to_qualified_id()).is_ghost_memory())
    })
}

/// Bound on the instantiated functions `contract_effects_reached` walks before giving up.
const CONTRACT_EFFECTS_WALK_LIMIT: usize = 512;

/// The result of [`contract_effects_reached`].
#[derive(Clone, Debug)]
pub struct ReachedEffects {
    effects: ClosureEffects,
    /// Every function whose body the walk read, and every contract-encoded function whose
    /// effects it took.
    through: BTreeSet<QualifiedId<FunId>>,
}

impl ReachedEffects {
    /// The effects as seen from `enclosing`: `None` when the walk passed through it, or through
    /// a function that reaches it. The usage and loop analyses walk while `enclosing`'s body is
    /// removed from the holder and while the functions of its recursive cycle have no summary
    /// yet, so they cannot see what those reach; every user must give the same answer they do,
    /// or the frame check would accept a footprint the function's own summary never gained.
    pub fn within(self, env: &GlobalEnv, enclosing: QualifiedId<FunId>) -> Option<ClosureEffects> {
        let cyclic = self.through.iter().any(|fun| {
            *fun == enclosing
                || env
                    .get_function(*fun)
                    .get_transitive_closure_of_used_functions()
                    .contains(&enclosing)
        });
        (!cyclic).then_some(self.effects)
    }
}

/// What the functions encoded from their contracts ([`is_encoded_from_contract`])
/// that a call to `fun_id` at `inst` reaches through code may write and access. Usage
/// summaries omit their `modifies` frames, so a summary of code calling them does too. `None`
/// when one of those effects is not known, the walk exceeds its bound, or it reaches a function
/// whose body is absent from `targets` or cleared: the answer must come from the bodies as
/// they were before instrumentation, which removes or rewrites them.
pub fn contract_effects_reached(
    env: &GlobalEnv,
    targets: &FunctionTargetsHolder,
    summary_of: &dyn Fn(QualifiedId<FunId>) -> Option<UsageState>,
    fun_id: QualifiedId<FunId>,
    inst: &[Type],
) -> Option<ReachedEffects> {
    let calls_of = |id: QualifiedId<FunId>| {
        let data = targets.get_data(&id, &FunctionVariant::Baseline)?;
        (!data.code.is_empty()).then(|| calls_in(&data.code))
    };
    contract_effects_reached_by(env, &calls_of, summary_of, fun_id, inst)
}

/// [`contract_effects_reached`] over the calls `calls_of` gives for a function's body, `None`
/// for a function without one.
fn contract_effects_reached_by(
    env: &GlobalEnv,
    calls_of: &dyn Fn(QualifiedId<FunId>) -> Option<Vec<(QualifiedId<FunId>, Vec<Type>)>>,
    summary_of: &dyn Fn(QualifiedId<FunId>) -> Option<UsageState>,
    fun_id: QualifiedId<FunId>,
    inst: &[Type],
) -> Option<ReachedEffects> {
    let mut effects = ClosureEffects {
        writes: BTreeSet::new(),
        accessed: BTreeSet::new(),
    };
    let mut through = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut todo = vec![(fun_id, inst.to_vec())];
    while let Some((id, inst)) = todo.pop() {
        if !visited.insert((id, inst.clone())) {
            continue;
        }
        if visited.len() > CONTRACT_EFFECTS_WALK_LIMIT {
            return None;
        }
        through.insert(id);
        // An inlined body the spec instrumentation has processed marks an opaque call by
        // `OpaqueCallBegin` in place of the call (`calls_in`).
        for (callee_id, callee_targs) in calls_of(id)? {
            let callee_inst = Type::instantiate_vec(callee_targs, &inst);
            if is_encoded_from_contract(&env.get_function(callee_id)) {
                let callee_effects = call_effects(env, callee_id, &callee_inst, summary_of)?;
                through.insert(callee_id);
                effects.writes.extend(callee_effects.writes);
                effects.accessed.extend(callee_effects.accessed);
            } else {
                todo.push((callee_id, callee_inst));
            }
        }
    }
    Some(ReachedEffects { effects, through })
}

/// The effects of the closures a call to `callee` with arguments `srcs` runs on the callee's
/// behalf without the callee's own summary accounting for them.
///
/// A callee that leaves a function-typed parameter's frame to its call sites
/// (`FunctionEnv::leaves_fun_param_frame_to_call_site`) records nothing for that parameter.
/// Whatever the closure passed for it does is therefore part of what *this call* does, and
/// every analysis that asks what a call modifies -- the summary of the function making it,
/// the havoc at a loop head that contains it -- must add the effects returned here.
/// `closures` is [`closures_with_known_footprint`] of the calling function; an argument of
/// any other origin has no footprint and is rejected by the frame check, so it never reaches
/// the prover.
pub fn deferred_closure_targets<'a>(
    callee: &FunctionEnv,
    srcs: &[TempIndex],
    closures: &'a BTreeMap<TempIndex, ClosureEffects>,
) -> Vec<&'a ClosureEffects> {
    if !callee.is_opaque() {
        return vec![];
    }
    callee
        .get_parameters()
        .iter()
        .zip(srcs)
        .filter(|(param, _)| callee.leaves_fun_param_frame_to_call_site(param.0))
        .filter_map(|(_, src)| closures.get(src))
        .collect()
}

pub struct UsageProcessor();

impl UsageProcessor {
    pub fn new() -> Box<Self> {
        Box::new(UsageProcessor())
    }

    /// Summarizes the function. A recursive call of the function itself stands for its summary
    /// so far, starting from the one recorded in `data`; the analysis is repeated until the
    /// summary no longer grows. Summaries only grow, over the finitely many memories the
    /// function and its callees name, so this terminates.
    pub fn analyze(
        targets: &FunctionTargetsHolder,
        func_env: &FunctionEnv,
        data: &FunctionData,
    ) -> UsageState {
        let fun_id = func_env.get_qualified_id();
        let calls_itself = data.code.iter().any(|bc| {
            matches!(
                bc,
                Bytecode::Call(
                    _,
                    _,
                    Operation::Function(mid, fid, _)
                        | Operation::OpaqueCallBegin(mid, fid, _)
                        | Operation::OpaqueCallEnd(mid, fid, _),
                    _,
                    _
                ) if mid.qualified(*fid) == fun_id
            )
        });
        let mut own_summary = data.annotations.get::<UsageState>().cloned();
        let mut rounds = 0;
        loop {
            let summary = Self::analyze_once(targets, func_env, data, own_summary.clone());
            if !calls_itself || own_summary.as_ref() == Some(&summary) {
                return summary;
            }
            rounds += 1;
            debug_assert!(
                rounds < 1000,
                "usage analysis of {} does not converge",
                func_env.get_full_name_str()
            );
            own_summary = Some(summary);
        }
    }

    fn analyze_once(
        targets: &FunctionTargetsHolder,
        func_env: &FunctionEnv,
        data: &FunctionData,
        own_summary: Option<UsageState>,
    ) -> UsageState {
        let func_target = FunctionTarget::new(func_env, data);
        let cache = SummaryCache::new(targets, func_env.module_env.env);
        let analysis = MemoryUsageAnalysis {
            cache,
            fun_id: func_env.get_qualified_id(),
            own_summary,
        };
        let mut summary = analysis.summarize(&func_target, UsageState::default());
        analysis.compute_spec_usage(&func_env.get_spec(), &mut summary);
        analysis.compute_invoke_usage(&func_target, &mut summary);
        analysis.compute_deferred_closure_usage(&func_target, &mut summary);
        summary
    }
}

impl FunctionTargetProcessor for UsageProcessor {
    fn process(
        &self,
        targets: &mut FunctionTargetsHolder,
        func_env: &FunctionEnv,
        mut data: FunctionData,
        scc_opt: Option<&[FunctionEnv]>,
    ) -> FunctionData {
        let previous = data.annotations.get::<UsageState>().cloned();
        let summary = Self::analyze(targets, func_env, &data);
        // In a cycle of mutually recursive functions, the pipeline processes the cycle again
        // until no summary changes; a summary seen for the first time is not final.
        let fixedpoint = scc_opt.is_none() || previous.as_ref() == Some(&summary);
        data.annotations.set(summary, fixedpoint);
        data
    }

    fn name(&self) -> String {
        "usage_analysis".to_string()
    }

    fn dump_result(
        &self,
        f: &mut Formatter<'_>,
        env: &GlobalEnv,
        targets: &FunctionTargetsHolder,
    ) -> fmt::Result {
        writeln!(f, "\n\n********* Result of usage analysis *********\n\n")?;
        for module in env.get_modules() {
            if !module.is_target() {
                continue;
            }
            for fun in module.get_functions() {
                if fun.is_not_prover_target() {
                    continue;
                }
                for (_, ref target) in targets.get_targets(&fun) {
                    let usage = get_memory_usage(target);
                    writeln!(
                        f,
                        "function {} [{}] {{",
                        target.func_env.get_full_name_str(),
                        target.data.variant
                    )?;

                    let mut print_usage = |set: &MemoryUsage, name: &str| -> fmt::Result {
                        writeln!(
                            f,
                            "  {} = {{{}}}",
                            name,
                            set.all
                                .iter()
                                .map(|qid| env.display(qid).to_string())
                                .join(", ")
                        )?;
                        writeln!(
                            f,
                            "  directly {} = {{{}}}",
                            name,
                            set.direct
                                .iter()
                                .map(|qid| env.display(qid).to_string())
                                .join(", ")
                        )
                    };

                    print_usage(&usage.accessed, "accessed")?;
                    print_usage(&usage.modified, "modified")?;
                    print_usage(&usage.assumed, "assumed")?;
                    print_usage(&usage.asserted, "asserted")?;

                    writeln!(f, "}}")?;
                }
            }
        }
        writeln!(f)?;
        Ok(())
    }
}
