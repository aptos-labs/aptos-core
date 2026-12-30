// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! This module supports translations of specifications as found in the move-model to
//! expressions which can be used in assumes/asserts in bytecode.

use crate::{
    ast::{
        BehaviorKind, Condition, ConditionKind, Exp, ExpData, GlobalInvariant, MemoryLabel,
        MemoryRange, Operation, Pattern, Proof, QuantKind, RewriteResult, Spec, TempIndex,
        TraceKind,
    },
    exp_generator::ExpGenerator,
    exp_rewriter::{
        strip_all_olds, ExpRewriter, ExpRewriterFunctions, MemoryLabelFreshener, RewriteTarget,
    },
    model::{
        FunctionEnv, GlobalEnv, GlobalId, Loc, NodeId, Parameter, QualifiedId, QualifiedInstId,
        SpecVarId, StructId,
    },
    pragmas::{
        ABORTS_IF_IS_STRICT_PRAGMA, CONDITION_ABSTRACT_PROP, CONDITION_CONCRETE_PROP,
        CONDITION_EXPORT_PROP, CONDITION_INJECTED_PROP,
    },
    spec_derivation,
    symbol::Symbol,
    ty::{PrimitiveType, Type, BOOL_TYPE},
    well_known,
};
use codespan_reporting::diagnostic::Severity;
use itertools::Itertools;
use std::collections::{BTreeMap, BTreeSet};

/// A helper which reduces specification conditions to assume/assert statements.
pub struct SpecTranslator<'a, 'b, T: ExpGenerator<'a>> {
    /// Whether we should autogenerate TRACE calls for top-level expressions of the VC.
    auto_trace: bool,
    /// The builder for the function we are currently translating.
    /// Note this is not necessarily the same as the function for which we translate specs.
    /// The builder must implement the expression generation trait.
    builder: &'b mut T,
    /// The function for which we translate specifications.
    fun_env: &'b FunctionEnv<'a>,
    /// The type instantiation of the function.
    type_args: &'b [Type],
    /// An optional substitution for parameters of the above function.
    param_substitution: Option<&'b [TempIndex]>,
    /// Whether we translate the expression in a post state.
    in_post_state: bool,
    /// An optional substitution for return vales.
    ret_locals: &'b [TempIndex],
    /// A set of locals which are declared by outer block, lambda, or quant expressions.
    shadowed: Vec<BTreeSet<Symbol>>,
    /// A map from let symbols to temporaries allocated for them.
    let_locals: BTreeMap<Symbol, TempIndex>,
    /// The translated spec.
    result: TranslatedSpec,
    /// Whether we are in "old" (pre-state) context
    in_old: bool,
    /// Shared label for all `old()` memory saves within the current old-state
    /// scope of this translator. Outside of `WithStateAnchor` wrappers, all
    /// `old()` references refer to the same program point (function entry),
    /// so all saved memories can share one label; inside a wrapper, the label
    /// is the wrapper's anchor label. Sharing one label per scope avoids
    /// conflicts when multiple invariants/conditions reference overlapping
    /// memory types.
    shared_old_label: Option<MemoryLabel>,
    /// The anchor label of the innermost enclosing `WithStateAnchor` wrapper,
    /// if any. Determines the save scope of parameter snapshots: `None` means
    /// function entry (`saved_params`), `Some(label)` the matching
    /// `SaveStateAnchor` marker (`anchored_saved_params`).
    current_anchor: Option<MemoryLabel>,
    /// Whether we translate an inline property (an assertion or loop invariant in the
    /// function body), where a parameter denotes its current value, which the body may
    /// have reassigned, rather than its value at entry.
    in_inline_property: bool,
}

/// A flattened proof action produced by translating a structured `Proof` tree.
/// Each action has already had its expressions rewritten (old(), result, params, etc.)
/// and been guarded with any path conditions from enclosing `if/else` proof blocks.
#[derive(Debug, Clone)]
pub enum ProofAction {
    /// Assert an expression with a VC error message.
    Assert(Exp, String),
    /// Assume an expression (e.g., lemma ensures, trusted assumption).
    Assume(Exp),
    /// Case-split on a boolean/enum, creating verification variants.
    /// The optional second expression is a guard (path condition): when present,
    /// an extra verification variant is created for `!guard`, and the base cases
    /// are conjuncted with `guard`.
    Split(Exp, Option<Exp>),
}

impl ProofAction {
    /// Freshen memory labels in this proof action's expressions.
    pub fn freshen_labels(&mut self, freshener: &mut MemoryLabelFreshener<'_>) {
        match self {
            ProofAction::Assert(exp, _) => *exp = freshener.rewrite_exp(exp.clone()),
            ProofAction::Assume(exp) => *exp = freshener.rewrite_exp(exp.clone()),
            ProofAction::Split(exp, opt_exp) => {
                *exp = freshener.rewrite_exp(exp.clone());
                if let Some(e) = opt_exp {
                    *e = freshener.rewrite_exp(e.clone());
                }
            },
        }
    }
}

/// Represents a translated spec.
#[derive(Default)]
pub struct TranslatedSpec {
    /// The memories saved under a label, that is, the `(resource, label)`
    /// pairs for which a `SaveMem` needs to be emitted. The same resource can
    /// be saved under multiple labels: a single condition may reference the
    /// pre-states of multiple `SaveStateAnchor` program points (in addition
    /// to the function-entry state), and each of those states needs its own
    /// snapshot of the resource.
    pub saved_memory: BTreeSet<(QualifiedInstId<StructId>, MemoryLabel)>,
    /// The spec vars saved under a label, analogous to `saved_memory`.
    pub saved_spec_vars: BTreeSet<(QualifiedInstId<SpecVarId>, MemoryLabel)>,
    /// The labels of `SaveStateAnchor` program points at which parts of this
    /// (inline property) spec are anchored: `old(..)` references translated
    /// inside a `WithStateAnchor(label)` wrapper refer to the state at the
    /// matching marker rather than at function entry. Spec instrumentation
    /// emits the state saves registered under each of these labels at the
    /// matching marker, and all remaining saves at function entry.
    pub anchors: BTreeSet<MemoryLabel>,
    /// Parameters saved at function entry: maps the parameter temp to the
    /// snapshot temp holding its entry value.
    pub saved_params: BTreeMap<TempIndex, TempIndex>,
    /// Parameters saved at a `SaveStateAnchor` program point, grouped by the
    /// anchor label: their snapshot assignments are emitted at the matching
    /// marker rather than at function entry.
    pub anchored_saved_params: BTreeMap<MemoryLabel, BTreeMap<TempIndex, TempIndex>>,
    /// For a specification translated at a call: the entry-state labels of the behavioral
    /// predicates over a function value (a function-typed parameter, or a `let` bound to a
    /// function value). `saved_memory` holds under them only what the specification itself
    /// names, which is none of the closure's memory where the parameter's frame is left to
    /// the call site or is `*`. The call site saves there, in addition, the memory of every
    /// closure it passes for a function-typed parameter: a state the specification names
    /// after the entry resolves back to the entry for memory the closure run into it does
    /// not write, whichever parameter that memory belongs to. Labels written in the
    /// specification are never entered here.
    pub fun_param_entry_labels: BTreeSet<MemoryLabel>,
    pub debug_traces: Vec<(NodeId, TraceKind, Exp)>,
    pub pre: Vec<(Loc, Exp)>,
    pub post: Vec<(Loc, Exp)>,
    pub aborts: Vec<(Loc, Exp, Option<Exp>)>,
    pub aborts_with: Vec<(Loc, Vec<Exp>)>,
    /// The message, the handle, and the condition of each `emits`. The handle of a module
    /// event is the unit expression.
    pub emits: Vec<(Loc, Exp, Exp, Option<Exp>)>,
    pub modifies: Vec<(Loc, Exp)>,
    pub invariants: Vec<(Loc, GlobalId, Exp)>,
    pub lets: Vec<(Loc, bool, TempIndex, Exp)>,
    pub updates: Vec<(Loc, Exp, Exp)>,
    pub pre_proof: Vec<(Loc, ProofAction)>,
    pub post_proof: Vec<(Loc, ProofAction)>,
}

impl TranslatedSpec {
    /// Creates a boolean expression which describes the overall abort condition. This is
    /// a disjunction of the individual abort conditions.
    pub fn aborts_condition<'a, T: ExpGenerator<'a>>(&self, builder: &T) -> Option<Exp> {
        builder.mk_join_bool(Operation::Or, self.aborts.iter().map(|(_, e, _)| e.clone()))
    }

    /// Creates a boolean expression which describes the overall condition which constraints
    /// the abort code.
    ///
    /// Let (P1, C1)..(Pj, Cj) be aborts_if with a code, Pk..Pl aborts_if without a code, and the
    /// Cm..Cn standalone aborts codes from an aborts_with:
    ///
    ///  ```notrust
    ///   P1 && abort_code == C1 || .. || Pj && abort_code == Cj
    ///       || Pk || .. || Pl
    ///       || abort_code == Cm || .. || abort_code == Cn
    /// ```
    ///
    /// This characterizes the allowed value of the code. In the presence of aborts_if with code,
    /// whenever the aborts condition is true, the code must also be the specified ones. Notice
    /// that still allows any other member of the disjunction to make the overall condition true.
    /// Specifically, if someone specifies `aborts_if P with C1; aborts_with C2`, then even if
    /// P is true, C2 is allowed as an abort code.
    pub fn aborts_code_condition<'a, T: ExpGenerator<'a>>(
        &self,
        builder: &T,
        actual_code: &Exp,
    ) -> Option<Exp> {
        let eq_code = |e: &Exp| builder.mk_eq(e.clone(), actual_code.clone());
        builder.mk_join_bool(
            Operation::Or,
            self.aborts
                .iter()
                .map(|(_, exp, code)| {
                    builder
                        .mk_join_opt_bool(
                            Operation::And,
                            Some(exp.clone()),
                            code.as_ref().map(eq_code),
                        )
                        .unwrap()
                })
                .chain(
                    self.aborts_with
                        .iter()
                        .flat_map(|(_, codes)| codes.iter())
                        .map(eq_code),
                ),
        )
    }

    /// Returns true if there are any specs about the abort code.
    pub fn has_aborts_code_specs(&self) -> bool {
        !self.aborts_with.is_empty() || self.aborts.iter().any(|(_, _, c)| c.is_some())
    }

    /// Return an iterator of effective pre conditions.
    pub fn pre_conditions<'a, T: ExpGenerator<'a>>(
        &self,
        _builder: &T,
    ) -> impl Iterator<Item = (Loc, Exp)> + '_ + use<'_, T> {
        self.pre.iter().cloned()
    }

    /// Returns a sequence of EventStoreIncludes expressions which verify the `emits` clauses of a
    /// function spec. While logically we could generate a single EventStoreIncludes, for better
    /// error reporting we construct incrementally multiple EventStoreIncludes expressions with some
    /// redundancy for each individual `emits, so we the see the exact failure at the right
    /// emit condition.
    pub fn emits_conditions<'a, T: ExpGenerator<'a>>(&self, builder: &T) -> Vec<(Loc, Exp)> {
        let es_ty = Type::Primitive(PrimitiveType::EventStore);
        let mut result = vec![];
        for i in 0..self.emits.len() {
            let loc = self.emits[i].0.clone();
            let es = Self::build_event_store(
                builder,
                builder.mk_call(&es_ty, Operation::EmptyEventStore, vec![]),
                &self.emits[0..i + 1],
            );
            result.push((
                loc,
                builder.mk_bool_call(Operation::EventStoreIncludes, vec![es]),
            ));
        }
        result
    }

    pub fn emits_completeness_condition<'a, T: ExpGenerator<'a>>(&self, builder: &T) -> Exp {
        let es_ty = Type::Primitive(PrimitiveType::EventStore);
        let es = Self::build_event_store(
            builder,
            builder.mk_call(&es_ty, Operation::EmptyEventStore, vec![]),
            &self.emits,
        );
        builder.mk_bool_call(Operation::EventStoreIncludedIn, vec![es])
    }

    fn build_event_store<'a, T: ExpGenerator<'a>>(
        builder: &T,
        es: Exp,
        emits: &[(Loc, Exp, Exp, Option<Exp>)],
    ) -> Exp {
        if emits.is_empty() {
            es
        } else {
            let (_, event, handle, cond) = &emits[0];
            let mut args = vec![es, event.clone(), handle.clone()];
            if let Some(c) = cond {
                args.push(c.clone())
            }
            let es_ty = Type::Primitive(PrimitiveType::EventStore);
            let extend_exp = builder.mk_call(&es_ty, Operation::ExtendEventStore, args);
            Self::build_event_store(builder, extend_exp, &emits[1..])
        }
    }

    /// Freshen all memory labels in this translated spec by replacing them
    /// with new labels from the environment's global id allocator, the
    /// single source of memory labels (see `MemoryLabelFreshener`).
    pub fn freshen_labels(&mut self, env: &GlobalEnv) {
        let mut freshener = MemoryLabelFreshener::new(env);
        for (_, exp) in &mut self.post {
            *exp = freshener.rewrite_exp(exp.clone());
        }
        for (_, exp, code_exp) in &mut self.aborts {
            *exp = freshener.rewrite_exp(exp.clone());
            if let Some(c) = code_exp {
                *c = freshener.rewrite_exp(c.clone());
            }
        }
        for (_, exp) in &mut self.modifies {
            *exp = freshener.rewrite_exp(exp.clone());
        }
        for (_, exps) in &mut self.aborts_with {
            for exp in exps {
                *exp = freshener.rewrite_exp(exp.clone());
            }
        }
        for (_, exp, exp2, opt_exp) in &mut self.emits {
            *exp = freshener.rewrite_exp(exp.clone());
            *exp2 = freshener.rewrite_exp(exp2.clone());
            if let Some(e) = opt_exp {
                *e = freshener.rewrite_exp(e.clone());
            }
        }
        for (_, exp, exp2) in &mut self.updates {
            *exp = freshener.rewrite_exp(exp.clone());
            *exp2 = freshener.rewrite_exp(exp2.clone());
        }
        for (_, exp) in &mut self.pre {
            *exp = freshener.rewrite_exp(exp.clone());
        }
        for (_, action) in &mut self.pre_proof {
            action.freshen_labels(&mut freshener);
        }
        for (_, action) in &mut self.post_proof {
            action.freshen_labels(&mut freshener);
        }
        for (_, _, _, exp) in &mut self.lets {
            *exp = freshener.rewrite_exp(exp.clone());
        }
        for (_, _, exp) in &mut self.invariants {
            *exp = freshener.rewrite_exp(exp.clone());
        }
        for (_, _, exp) in &mut self.debug_traces {
            *exp = freshener.rewrite_exp(exp.clone());
        }
        // Freshen labels in saved_memory, saved_spec_vars, anchors, and
        // anchored_saved_params.
        let map = freshener.label_map();
        self.saved_memory = self
            .saved_memory
            .iter()
            .map(|(k, v)| (k.clone(), map.get(v).copied().unwrap_or(*v)))
            .collect();
        self.saved_spec_vars = self
            .saved_spec_vars
            .iter()
            .map(|(k, v)| (k.clone(), map.get(v).copied().unwrap_or(*v)))
            .collect();
        self.anchors = self
            .anchors
            .iter()
            .map(|l| map.get(l).copied().unwrap_or(*l))
            .collect();
        self.anchored_saved_params = std::mem::take(&mut self.anchored_saved_params)
            .into_iter()
            .map(|(l, params)| (map.get(&l).copied().unwrap_or(l), params))
            .collect();
        self.fun_param_entry_labels = self
            .fun_param_entry_labels
            .iter()
            .map(|l| map.get(l).copied().unwrap_or(*l))
            .collect();
    }
}

impl<'a, 'b, T: ExpGenerator<'a>> SpecTranslator<'a, 'b, T> {
    /// Translates the specification of function `fun_env`. This can happen for a call of the
    /// function or for its definition (parameter `for_call`). This will process all the
    /// conditions found in the spec block of the function, dealing with references to `old(..)`,
    /// and creating respective memory/spec var saves. If `for_call` is true, abort conditions
    /// will be translated for the current state, otherwise they will be treated as in an `old`.
    /// and creating respective memory/spec var saves. It also allows to provide type arguments
    /// with which the specifications are instantiated, as well as a substitution for temporaries.
    /// The later two parameters are used to instantiate a function specification for a given
    /// call context.
    pub fn translate_fun_spec(
        auto_trace: bool,
        for_call: bool,
        builder: &'b mut T,
        fun_env: &'b FunctionEnv<'a>,
        type_args: &[Type],
        param_substitution: Option<&'b [TempIndex]>,
        ret_locals: &'b [TempIndex],
    ) -> TranslatedSpec {
        let mut translator = SpecTranslator {
            auto_trace,
            builder,
            fun_env,
            type_args,
            param_substitution,
            ret_locals,
            in_post_state: false,
            shadowed: Default::default(),
            result: Default::default(),
            let_locals: Default::default(),
            in_old: false,
            shared_old_label: None,
            current_anchor: None,
            in_inline_property: false,
        };
        translator.translate_spec(for_call);
        translator.result
    }

    /// Translates a set of invariants with type instantiations. If there are any references to
    /// `old(...)` they will be rewritten and respective memory/spec var saves will be generated.
    pub fn translate_invariants(
        auto_trace: bool,
        builder: &'b mut T,
        invariants: impl Iterator<Item = (&'b GlobalInvariant, Vec<Type>)>,
    ) -> TranslatedSpec {
        let fun_env = builder.function_env().clone();
        let mut translator = SpecTranslator {
            auto_trace,
            builder,
            fun_env: &fun_env,
            type_args: &[],
            param_substitution: Default::default(),
            ret_locals: Default::default(),
            in_post_state: false,
            shadowed: Default::default(),
            result: Default::default(),
            let_locals: Default::default(),
            in_old: false,
            shared_old_label: None,
            current_anchor: None,
            in_inline_property: false,
        };
        // Clone invariants so `inst` lives for the entire loop
        let invariants = invariants.collect_vec();
        for (inv, inst) in &invariants {
            translator.type_args = inst;
            let exp = translator.translate_exp(&translator.auto_trace(&inv.loc, &inv.cond), false);
            translator
                .result
                .invariants
                .push((inv.loc.clone(), inv.id, exp));
        }
        translator.result
    }

    /// Translate one inline property. If there are any references to `old(...)` they
    /// will be rewritten and respective memory/spec var saves will be generated.
    pub fn translate_inline_property(
        loc: &Loc,
        auto_trace: bool,
        builder: &'b mut T,
        prop: &Exp,
    ) -> (TranslatedSpec, Exp) {
        let fun_env = builder.function_env().clone();
        let mut translator = SpecTranslator {
            auto_trace,
            builder,
            fun_env: &fun_env,
            type_args: &[],
            param_substitution: Default::default(),
            ret_locals: Default::default(),
            in_post_state: false,
            shadowed: Default::default(),
            result: Default::default(),
            let_locals: Default::default(),
            in_old: false,
            shared_old_label: None,
            current_anchor: None,
            in_inline_property: true,
        };

        // Handle updating of global spec variables
        let binding = translator.fun_env.get_spec();
        let cond_opt = binding.update_map.get(&prop.node_id());
        if let Some(cond) = cond_opt {
            translator.in_post_state = false;
            let lhs = translator.translate_exp(
                &translator.auto_trace(&cond.loc, &cond.additional_exps[0]),
                false,
            );
            let rhs = translator.translate_exp(&translator.auto_trace(&cond.loc, &cond.exp), false);
            translator.result.updates.push((cond.loc.clone(), lhs, rhs));
            return (translator.result, cond.clone().exp);
        }

        let exp = translator.translate_exp(&translator.auto_trace(loc, prop), false);
        (translator.result, exp)
    }

    pub fn translate_invariants_by_id(
        auto_trace: bool,
        builder: &'b mut T,
        inv_ids: impl Iterator<Item = (GlobalId, Vec<Type>)>,
    ) -> TranslatedSpec {
        let global_env = builder.global_env();
        SpecTranslator::translate_invariants(
            auto_trace,
            builder,
            inv_ids.map(|(inv_id, inst)| (global_env.get_global_invariant(inv_id).unwrap(), inst)),
        )
    }

    fn translate_spec(&mut self, for_call: bool) {
        let fun_env = self.fun_env;
        let env = fun_env.module_env.env;
        let spec = fun_env.get_spec();

        // A function which determines whether a condition is applicable in the context, which
        // is `for_call` for the function being called, and `!for_call` if its verified.
        // If a condition has the `[abstract]` property, it will only be included for calls,
        // and if it has the `[concrete]` property only for verification. Also, conditions
        // which are injected from a schema are only included on call site if they are also
        // exported.
        let is_applicable = |cond: &&Condition| {
            let abstract_ = env
                .is_property_true(&cond.properties, CONDITION_ABSTRACT_PROP)
                .unwrap_or(false);
            let concrete = env
                .is_property_true(&cond.properties, CONDITION_CONCRETE_PROP)
                .unwrap_or(false);
            let injected = env
                .is_property_true(&cond.properties, CONDITION_INJECTED_PROP)
                .unwrap_or(false);
            let exported = env
                .is_property_true(&cond.properties, CONDITION_EXPORT_PROP)
                .unwrap_or(false);
            if for_call {
                (!injected || exported) && (abstract_ || !concrete)
            } else {
                concrete || !abstract_
            }
        };

        // First process `let` so subsequently expressions can refer to them.
        self.translate_lets(false, &spec);

        // Next process requires
        for cond in spec
            .filter_kind(ConditionKind::Requires)
            .filter(is_applicable)
        {
            self.in_post_state = false;
            let exp = self.translate_exp(&self.auto_trace(&cond.loc, &cond.exp), false);
            self.result.pre.push((cond.loc.clone(), exp));
        }

        // Next process updates. They come between pre and post conditions.
        for cond in spec
            .filter_kind(ConditionKind::Update)
            .filter(is_applicable)
        {
            self.in_post_state = false;
            let lhs =
                self.translate_exp(&self.auto_trace(&cond.loc, &cond.additional_exps[0]), false);
            let rhs = self.translate_exp(&self.auto_trace(&cond.loc, &cond.exp), false);
            self.result.updates.push((cond.loc.clone(), lhs, rhs));
        }

        // Aborts conditions are translated in post state when they aren't handled for a call
        // but for a definition. Otherwise, they are translated for a call of an opaque function
        // and are evaluated in pre state.
        self.in_post_state = !for_call;
        for cond in spec
            .filter_kind(ConditionKind::AbortsIf)
            .filter(is_applicable)
        {
            let code_opt = if cond.additional_exps.is_empty() {
                None
            } else {
                Some(self.translate_exp(&cond.additional_exps[0], self.in_post_state))
            };
            let exp =
                self.translate_exp(&self.auto_trace(&cond.loc, &cond.exp), self.in_post_state);
            self.result.aborts.push((cond.loc.clone(), exp, code_opt));
        }

        for cond in spec
            .filter_kind(ConditionKind::AbortsWith)
            .filter(is_applicable)
        {
            let codes = cond
                .all_exps()
                .map(|e| self.translate_exp(&self.auto_trace_no_loc(e), self.in_post_state))
                .collect_vec();
            self.result.aborts_with.push((cond.loc.clone(), codes));
        }

        // If there are no aborts_if and aborts_with, and the pragma `aborts_if_is_strict` is set,
        // add an implicit aborts_if false.
        if self.result.aborts.is_empty()
            && self.result.aborts_with.is_empty()
            && self
                .fun_env
                .is_pragma_true(ABORTS_IF_IS_STRICT_PRAGMA, || false)
        {
            self.result.aborts.push((
                self.fun_env.get_loc().at_end(),
                self.builder.mk_bool_const(false),
                None,
            ));
        }

        // Translate modifies targets from function's frame spec.
        {
            self.in_post_state = false;
            let fun_env = self.fun_env;
            let modifies_targets: Vec<Exp> = fun_env
                .get_frame_spec()
                .map(|fs| fs.modifies_targets.clone())
                .unwrap_or_default();
            for target in modifies_targets.iter() {
                let loc = self.fun_env.get_loc();
                // Auto trace the inner address expression.
                let exp = match target.as_ref() {
                    ExpData::Call(id, oper, args) if args.len() == 1 => {
                        ExpData::Call(*id, oper.clone(), vec![self.auto_trace(&loc, &args[0])])
                            .into_exp()
                    },
                    _ => target.clone(),
                };
                let exp = self.translate_exp(&exp, false);
                self.result.modifies.push((loc, exp));
            }
        }

        // Now translate `let update` which are evaluated in post state.
        self.translate_lets(true, &spec);

        // Translate ensures.
        for cond in spec
            .filter_kind(ConditionKind::Ensures)
            .filter(is_applicable)
        {
            self.in_post_state = true;
            let exp = self.translate_exp(&self.auto_trace(&cond.loc, &cond.exp), false);
            self.result.post.push((cond.loc.clone(), exp));
        }

        // Translate proof block for verification context: flatten into pre_proof/post_proof.
        if !for_call {
            if let Some(proof) = spec.proof.clone() {
                self.in_post_state = false;
                self.translate_proof(&proof, None);
            }
        }

        // Translate emits.
        for cond in spec.filter_kind(ConditionKind::Emits).filter(is_applicable) {
            let env = self.builder.global_env();
            let handle = &cond.additional_exps[0];
            let handle_ty = env.get_node_type(handle.node_id());
            let is_module_event = handle_ty.is_unit();
            if !is_module_event && !env.is_wellknown_event_handle_type(handle_ty.skip_reference()) {
                env.error(
                    &env.get_node_loc(handle.node_id()),
                    &format!(
                        "expected a `0x1::event::EventHandle` to emit the event to, but found \
                         `{}`",
                        handle_ty.display(&env.get_type_display_ctx())
                    ),
                );
                continue;
            }
            self.in_post_state = true;
            let event_exp = self.translate_exp(&self.auto_trace(&cond.loc, &cond.exp), false);
            let handle_exp = if is_module_event {
                handle.clone()
            } else {
                self.translate_exp(&self.auto_trace_no_loc(handle), false)
            };
            let cond_exp = if cond.additional_exps.len() > 1 {
                Some(self.translate_exp(&self.auto_trace_no_loc(&cond.additional_exps[1]), false))
            } else {
                None
            };
            self.result
                .emits
                .push((cond.loc.clone(), event_exp, handle_exp, cond_exp));
        }

        self.save_labeled_memory_at_entry();
    }

    /// A state label is defined by the memories its defining condition
    /// changes; any other memory at that label is the one of the label's
    /// pre-state, which for an unlabeled start is the entry snapshot. So each
    /// memory read at a state label is also saved in the entry snapshot.
    fn save_labeled_memory_at_entry(&mut self) {
        let Some(old_label) = self.shared_old_label else {
            return;
        };
        let env = self.builder.global_env();
        let mut memories = BTreeSet::new();
        let result = &self.result;
        let exps = result
            .pre
            .iter()
            .chain(&result.post)
            .chain(&result.modifies)
            .map(|(_, e)| e)
            .chain(
                result
                    .aborts
                    .iter()
                    .flat_map(|(_, e, c)| std::iter::once(e).chain(c)),
            )
            .chain(result.lets.iter().map(|(_, _, _, e)| e))
            .chain(result.updates.iter().flat_map(|(_, l, r)| [l, r]))
            .chain(
                result
                    .emits
                    .iter()
                    .flat_map(|(_, e, h, c)| [e, h].into_iter().chain(c)),
            );
        for exp in exps {
            exp.visit_pre_order(&mut |e| {
                let ExpData::Call(id, oper, args) = e else {
                    return true;
                };
                let labeled = |range: &MemoryRange| range.labels().any(|l| l != old_label);
                match oper {
                    Operation::Global(Some(l)) | Operation::Exists(Some(l)) if *l != old_label => {
                        memories.insert(self.builder.get_memory_of_node(*id));
                    },
                    Operation::SpecPublish(range)
                    | Operation::SpecRemove(range)
                    | Operation::SpecUpdate(range)
                        if labeled(range) =>
                    {
                        memories.insert(self.builder.get_memory_of_node(*id));
                    },
                    Operation::SpecFunction(mid, fid, range) if labeled(range) => {
                        let inst = env.get_node_instantiation(*id);
                        memories.extend(
                            env.get_module(*mid)
                                .get_spec_fun(*fid)
                                .used_memory_instantiated(&inst),
                        );
                    },
                    Operation::Behavior(_, range) if labeled(range) => {
                        if let Some(ExpData::Call(cid, Operation::Closure(mid, fid, _), _)) =
                            args.first().map(|a| a.as_ref())
                        {
                            let inst = env.get_node_instantiation(*cid);
                            memories.extend(spec_derivation::behavioral_target_memory(
                                env,
                                mid.qualified(*fid),
                                &inst,
                            ));
                        }
                    },
                    _ => {},
                }
                true
            });
        }
        for memory in memories {
            self.result.saved_memory.insert((memory, old_label));
        }
    }

    fn translate_lets(&mut self, post_state: bool, spec: &Spec) {
        for cond in &spec.conditions {
            let sym = match &cond.kind {
                ConditionKind::LetPost(sym, _) if post_state => sym,
                ConditionKind::LetPre(sym, _) if !post_state => sym,
                _ => continue,
            };
            let exp = self.translate_exp(&self.auto_trace(&cond.loc, &cond.exp), false);
            let ty = self.builder.global_env().get_node_type(exp.node_id());
            let temp = self.builder.add_local(ty.skip_reference().clone());
            self.let_locals.insert(*sym, temp);
            self.result
                .lets
                .push((cond.loc.clone(), post_state, temp, exp));
        }
    }

    fn auto_trace(&self, loc: &Loc, exp: &Exp) -> Exp {
        if self.auto_trace {
            self.auto_trace_exp(loc, self.auto_trace_sub(exp), TraceKind::Auto)
        } else {
            exp.to_owned()
        }
    }

    fn auto_trace_sub(&self, exp: &Exp) -> Exp {
        ExpData::rewrite(exp.to_owned(), &mut |e| {
            let (trace_this, e) = match e.as_ref() {
                ExpData::Temporary(..)
                | ExpData::Call(_, Operation::Old, ..)
                | ExpData::Call(_, Operation::Result(_), ..) => (true, e),
                ExpData::Call(id, op @ Operation::SpecFunction(..), args) => (
                    true,
                    ExpData::Call(
                        *id,
                        op.clone(),
                        args.iter().map(|e| self.auto_trace_sub(e)).collect(),
                    )
                    .into_exp(),
                ),
                ExpData::LocalVar(_, sym) => (self.let_locals.contains_key(sym), e),
                ExpData::Call(id, Operation::Global(None), args) => (
                    true,
                    ExpData::Call(*id, Operation::Global(None), vec![
                        self.auto_trace_sub(&args[0])
                    ])
                    .into_exp(),
                ),
                ExpData::Call(id, Operation::Exists(None), args) => (
                    true,
                    ExpData::Call(*id, Operation::Exists(None), vec![
                        self.auto_trace_sub(&args[0])
                    ])
                    .into_exp(),
                ),
                _ => (false, e),
            };
            if trace_this {
                let l = self.builder.global_env().get_node_loc(e.node_id());
                let traced = self.auto_trace_exp(&l, e, TraceKind::SubAuto);
                RewriteResult::Rewritten(traced)
            } else {
                // descent
                RewriteResult::Unchanged(e)
            }
        })
    }

    fn auto_trace_exp(&self, loc: &Loc, exp: Exp, kind: TraceKind) -> Exp {
        let env = self.builder.global_env();
        let id = exp.node_id();
        let ty = env.get_node_type(id);
        let new_id = env.new_node(loc.clone(), ty.clone());
        env.set_node_instantiation(new_id, vec![ty]);
        ExpData::Call(new_id, Operation::Trace(kind), vec![exp]).into_exp()
    }

    fn auto_trace_no_loc(&self, exp: &Exp) -> Exp {
        self.auto_trace(&self.builder.global_env().get_node_loc(exp.node_id()), exp)
    }

    fn translate_exp(&mut self, exp: &Exp, in_old: bool) -> Exp {
        self.in_old = in_old;
        self.rewrite_exp(exp.to_owned())
    }

    fn is_shadowed(&self, sym: Symbol) -> bool {
        self.shadowed.iter().any(|bs| bs.contains(&sym))
    }

    /// Apply parameter substitution if present.
    fn apply_param_substitution(&self, idx: TempIndex) -> TempIndex {
        if let Some(map) = self.param_substitution {
            map[idx]
        } else {
            idx
        }
    }

    /// Returns the shared label for all `old()` saves in this translator,
    /// creating one on first use.
    fn get_or_create_old_label(&mut self) -> MemoryLabel {
        if let Some(label) = self.shared_old_label {
            label
        } else {
            let label = MemoryLabel::new(self.builder.global_env().new_global_id().as_usize());
            self.shared_old_label = Some(label);
            label
        }
    }

    fn save_memory(&mut self, qid: QualifiedInstId<StructId>) -> MemoryLabel {
        let label = self.get_or_create_old_label();
        self.result.saved_memory.insert((qid, label));
        label
    }

    /// Save memory for multiple resources using the shared old label.
    fn save_memory_shared<'c>(
        &mut self,
        used_memory: impl IntoIterator<Item = &'c QualifiedInstId<StructId>>,
        inst: &[Type],
    ) -> MemoryLabel {
        let label = self.get_or_create_old_label();
        let mems: Vec<_> = used_memory
            .into_iter()
            .map(|m| m.to_owned().instantiate(inst))
            .collect();
        for mem in mems {
            self.result.saved_memory.insert((mem, label));
        }
        label
    }

    /// Save already-instantiated resource memory under the shared old label.
    fn save_memory_concrete(
        &mut self,
        used_memory: impl IntoIterator<Item = QualifiedInstId<StructId>>,
    ) -> MemoryLabel {
        let label = self.get_or_create_old_label();
        for memory in used_memory {
            self.result.saved_memory.insert((memory, label));
        }
        label
    }

    /// Walks a `Proof` tree, rewrites all embedded expressions via `translate_exp`,
    /// and flattens the tree into `result.pre_proof` / `result.post_proof` vectors.
    /// Path conditions from enclosing `if/else` blocks are accumulated and applied
    /// as `Implies` guards on each leaf action.
    fn translate_proof(&mut self, proof: &Proof, path_cond: Option<Exp>) {
        match proof {
            Proof::Let(loc, sym, exp) => {
                let exp = self.translate_exp(exp, false);
                let ty = self.builder.global_env().get_node_type(exp.node_id());
                let temp = self.builder.add_local(ty.skip_reference().clone());
                self.let_locals.insert(*sym, temp);
                self.result
                    .lets
                    .push((loc.clone(), self.in_post_state, temp, exp));
                // No proof action emitted for Let — it's already in result.lets.
            },
            Proof::Assert(loc, exp) => {
                let exp = self.translate_exp(exp, false);
                let guarded = self.guard_proof_exp(exp, &path_cond);
                self.push_proof_action(
                    loc.clone(),
                    ProofAction::Assert(guarded, "proof assertion not satisfied".to_string()),
                );
            },
            Proof::Assume(loc, exp) => {
                let exp = self.translate_exp(exp, false);
                let guarded = self.guard_proof_exp(exp, &path_cond);
                self.push_proof_action(loc.clone(), ProofAction::Assume(guarded));
            },
            Proof::Split(loc, exp) => {
                let exp = self.translate_exp(exp, false);
                // Don't wrap with `==>`: for splits the guard is handled separately
                // by the instrumentation to preserve the split expression's type and
                // to produce correct case-split semantics.
                self.push_proof_action(loc.clone(), ProofAction::Split(exp, path_cond.clone()));
            },
            Proof::IfElse(_loc, cond, then_p, else_p) => {
                let cond = self.translate_exp(cond, false);
                let then_cond = match &path_cond {
                    Some(pc) => self
                        .builder
                        .mk_bool_call(Operation::And, vec![pc.clone(), cond.clone()]),
                    None => cond.clone(),
                };
                // Save/restore let_locals per branch so bindings don't leak.
                let saved = self.let_locals.clone();
                self.translate_proof(then_p, Some(then_cond));
                self.let_locals = saved.clone();
                if let Some(eb) = else_p {
                    let not_cond = self.builder.mk_not(cond);
                    let else_cond = match &path_cond {
                        Some(pc) => self
                            .builder
                            .mk_bool_call(Operation::And, vec![pc.clone(), not_cond]),
                        None => not_cond,
                    };
                    self.translate_proof(eb, Some(else_cond));
                    self.let_locals = saved;
                }
            },
            Proof::Block(_loc, stmts) => {
                let saved_let_locals = self.let_locals.clone();
                for stmt in stmts {
                    self.translate_proof(stmt, path_cond.clone());
                }
                self.let_locals = saved_let_locals;
            },
            Proof::Post(_loc, inner) => {
                let saved = self.in_post_state;
                self.in_post_state = true;
                self.translate_proof(inner, path_cond);
                self.in_post_state = saved;
            },
            Proof::Apply(loc, qid, args) => {
                let args: Vec<Exp> = args.iter().map(|a| self.translate_exp(a, false)).collect();
                self.expand_lemma_apply(loc, *qid, &args, &path_cond);
            },
            Proof::ForallApply(loc, binds, pats, qid, args, weight) => {
                let args: Vec<Exp> = args.iter().map(|a| self.translate_exp(a, false)).collect();
                let pats: Vec<Vec<Exp>> = pats
                    .iter()
                    .map(|pat_vec| {
                        pat_vec
                            .iter()
                            .map(|p| self.translate_exp(p, false))
                            .collect()
                    })
                    .collect();
                self.expand_forall_lemma_apply(loc, binds, &pats, *qid, &args, *weight, &path_cond);
            },
            Proof::Calc(loc, steps) => {
                let env = self.builder.global_env();
                for (lhs, op, rhs) in steps {
                    let lhs = self.translate_exp(lhs, false);
                    let rhs = self.translate_exp(rhs, false);
                    let cmp_node_id = env.new_node(loc.clone(), BOOL_TYPE.clone());
                    let cmp_exp = ExpData::Call(cmp_node_id, op.clone(), vec![lhs, rhs]).into_exp();
                    let guarded = self.guard_proof_exp(cmp_exp, &path_cond);
                    self.push_proof_action(
                        loc.clone(),
                        ProofAction::Assert(guarded, "calc step not satisfied".to_string()),
                    );
                }
            },
        }
    }

    /// Push a proof action to the appropriate vector based on `in_post_state`.
    fn push_proof_action(&mut self, loc: Loc, action: ProofAction) {
        if self.in_post_state {
            self.result.post_proof.push((loc, action));
        } else {
            self.result.pre_proof.push((loc, action));
        }
    }

    /// If there's a path condition, wrap `exp` as `path_cond ==> exp`.
    fn guard_proof_exp(&self, exp: Exp, path_cond: &Option<Exp>) -> Exp {
        match path_cond {
            Some(cond) => self
                .builder
                .mk_bool_call(Operation::Implies, vec![cond.clone(), exp]),
            None => exp,
        }
    }

    /// Substitute lemma parameters with argument expressions in a condition expression.
    fn substitute_lemma_params(
        env: &GlobalEnv,
        params: &[Parameter],
        args: &[Exp],
        exp: &Exp,
    ) -> Exp {
        let mut replacer = |_node_id: NodeId, target: RewriteTarget| -> Option<Exp> {
            match target {
                RewriteTarget::LocalVar(sym) => {
                    for (i, Parameter(param_name, _, _)) in params.iter().enumerate() {
                        if sym == *param_name {
                            return args.get(i).cloned();
                        }
                    }
                    None
                },
                RewriteTarget::Temporary(idx) => args.get(idx).cloned(),
            }
        };
        ExpRewriter::new(env, &mut replacer).rewrite_exp(exp.clone())
    }

    /// Expand `apply lemma(args)`: assert each requires, assume each ensures.
    fn expand_lemma_apply(
        &mut self,
        loc: &Loc,
        qid: QualifiedId<crate::ast::LemmaId>,
        args: &[Exp],
        path_cond: &Option<Exp>,
    ) {
        // Clone lemma data upfront to avoid borrow conflict with &mut self.
        let env = self.builder.global_env();
        let module_env = env.get_module(qid.module_id);
        let lemma = module_env.get_lemma(qid.id);
        let params = lemma.params.clone();
        let conditions = lemma.conditions.clone();
        let applied_measure = lemma.measure(env);
        let applied_group = lemma.recursion_group;

        // An application within the lemma's own recursion group must decrease
        // the measure; see doc/dev/lemma_well_foundedness.md.
        if let Some(enclosing) = self.enclosing_lemma() {
            let (enclosing_group, enclosing_measure) = {
                let env = self.builder.global_env();
                let module_env = env.get_module(enclosing.module_id);
                let decl = module_env.get_lemma(enclosing.id);
                (decl.recursion_group, decl.measure(env))
            };
            let same_group = applied_group.is_some()
                && enclosing.module_id == qid.module_id
                && enclosing_group == applied_group;
            if same_group {
                let current: Vec<Exp> = enclosing_measure
                    .iter()
                    .map(|e| self.translate_exp(e, false))
                    .collect();
                let env = self.builder.global_env();
                let next: Vec<Exp> = applied_measure
                    .iter()
                    .map(|e| Self::substitute_lemma_params(env, &params, args, e))
                    .collect();
                let decreases = self.mk_lexicographic_decrease(loc, &next, &current);
                let guarded = self.guard_proof_exp(decreases, path_cond);
                self.push_proof_action(
                    loc.clone(),
                    ProofAction::Assert(
                        guarded,
                        "recursive lemma application does not decrease the measure".to_string(),
                    ),
                );
            }
        }

        // Process requires first (assert), then ensures (assume), to avoid
        // assuming conclusions before checking premises when conditions are
        // declared out of order.
        for cond in conditions
            .iter()
            .filter(|c| c.kind == ConditionKind::Requires)
        {
            let env = self.builder.global_env();
            let subst_exp = Self::substitute_lemma_params(env, &params, args, &cond.exp);
            let guarded = self.guard_proof_exp(subst_exp, path_cond);
            self.push_proof_action(
                loc.clone(),
                ProofAction::Assert(guarded, "lemma requirement not satisfied".to_string()),
            );
        }
        for cond in conditions
            .iter()
            .filter(|c| c.kind == ConditionKind::Ensures)
        {
            let env = self.builder.global_env();
            let subst_exp = Self::substitute_lemma_params(env, &params, args, &cond.exp);
            let guarded = self.guard_proof_exp(subst_exp, path_cond);
            self.push_proof_action(loc.clone(), ProofAction::Assume(guarded));
        }
    }

    /// The lemma whose proof is being translated, if the current function is
    /// a lemma's synthetic function.
    fn enclosing_lemma(&self) -> Option<QualifiedId<crate::ast::LemmaId>> {
        if !self.fun_env.is_lemma() {
            return None;
        }
        let module_env = &self.fun_env.module_env;
        module_env
            .find_lemma_by_name(self.fun_env.get_name())
            .map(|(id, _)| module_env.get_id().qualified(id))
    }

    /// `next <_lex current`, well-founded by bounding the component that
    /// strictly decreases: `(n0 < c0 && 0 <= c0) || (n0 == c0 && (n1 < c1 && 0 <= c1)) || ...`
    fn mk_lexicographic_decrease(&self, loc: &Loc, next: &[Exp], current: &[Exp]) -> Exp {
        let env = self.builder.global_env();
        let zero = || {
            ExpData::Value(
                env.new_node(loc.clone(), crate::ty::NUM_TYPE),
                crate::ast::Value::Number(0.into()),
            )
            .into_exp()
        };
        let mut disjuncts = vec![];
        for k in 0..next.len().min(current.len()) {
            let mut conjuncts: Vec<Exp> = (0..k)
                .map(|j| self.builder.mk_eq(next[j].clone(), current[j].clone()))
                .collect();
            conjuncts.push(
                self.builder
                    .mk_bool_call(Operation::Lt, vec![next[k].clone(), current[k].clone()]),
            );
            conjuncts.push(
                self.builder
                    .mk_bool_call(Operation::Le, vec![zero(), current[k].clone()]),
            );
            disjuncts.push(self.builder.mk_and_n(conjuncts));
        }
        if disjuncts.is_empty() {
            self.builder.mk_bool_const(false)
        } else {
            self.builder.mk_or_n(disjuncts)
        }
    }

    /// Expand `forall binds [triggers] apply lemma(args)`:
    /// Build `assume forall binds :: {triggers} (conj(requires) ==> conj(ensures))`
    fn expand_forall_lemma_apply(
        &mut self,
        loc: &Loc,
        binds: &[(Symbol, Type)],
        patterns: &[Vec<Exp>],
        qid: QualifiedId<crate::ast::LemmaId>,
        args: &[Exp],
        weight: Option<u32>,
        path_cond: &Option<Exp>,
    ) {
        // Clone lemma data upfront to avoid borrow conflict.
        let env = self.builder.global_env();
        let module_env = env.get_module(qid.module_id);
        let lemma = module_env.get_lemma(qid.id);
        let params = lemma.params.clone();
        let conditions = lemma.conditions.clone();

        let env = self.builder.global_env();

        // Build substituted requires and ensures conjunctions.
        let requires: Vec<Exp> = conditions
            .iter()
            .filter(|c| matches!(c.kind, ConditionKind::Requires))
            .map(|c| Self::substitute_lemma_params(env, &params, args, &c.exp))
            .collect();
        let ensures: Vec<Exp> = conditions
            .iter()
            .filter(|c| matches!(c.kind, ConditionKind::Ensures))
            .map(|c| Self::substitute_lemma_params(env, &params, args, &c.exp))
            .collect();

        // Build: conj(requires) ==> conj(ensures)
        let req_conj = self
            .builder
            .mk_join_bool(Operation::And, requires.into_iter());
        let ens_conj = self
            .builder
            .mk_join_bool(Operation::And, ensures.into_iter());
        let body = if let Some(req) = req_conj {
            if let Some(ens) = ens_conj {
                self.builder
                    .mk_bool_call(Operation::Implies, vec![req, ens])
            } else {
                return; // no ensures, nothing to assume
            }
        } else if let Some(ens) = ens_conj {
            ens
        } else {
            return;
        };

        // Build quantifier ranges.
        let env = self.builder.global_env();
        let ranges: Vec<(Pattern, Exp)> = binds
            .iter()
            .map(|(sym, ty)| {
                let var_node_id = env.new_node(loc.clone(), Type::TypeDomain(Box::new(ty.clone())));
                let range_exp =
                    ExpData::Call(var_node_id, Operation::TypeDomain, vec![]).into_exp();
                let pat_node_id = env.new_node(loc.clone(), ty.clone());
                let pat = Pattern::Var(pat_node_id, *sym);
                (pat, range_exp)
            })
            .collect();

        // Build forall expression.
        let quant_node_id = env.new_node(loc.clone(), BOOL_TYPE.clone());
        if let Some(w) = weight {
            env.set_quant_weight(quant_node_id, w);
        }
        let quant_exp = ExpData::Quant(
            quant_node_id,
            QuantKind::Forall,
            ranges,
            patterns.to_vec(),
            None,
            body,
        )
        .into_exp();

        let guarded = self.guard_proof_exp(quant_exp, path_cond);
        self.push_proof_action(loc.clone(), ProofAction::Assume(guarded));
    }

    /// Returns the temporary's old-state snapshot in the current anchor scope.
    /// Whether `exp` reads a parameter of the function. In an inline property the body may
    /// have reassigned it, so `old` of it is the entry value rather than a no-op.
    fn mentions_parameter(&self, exp: &Exp) -> bool {
        let param_count = self.fun_env.get_parameter_count();
        exp.used_temporaries()
            .into_iter()
            .any(|idx| idx < param_count)
    }

    fn save_param(&mut self, idx: TempIndex) -> TempIndex {
        let saved_opt = match self.current_anchor {
            None => self.result.saved_params.get(&idx),
            Some(label) => self
                .result
                .anchored_saved_params
                .get(&label)
                .and_then(|params| params.get(&idx)),
        };
        if let Some(saved) = saved_opt {
            *saved
        } else {
            let saved = self
                .builder
                .new_temp(self.builder.get_local_type(idx).skip_reference().clone());
            match self.current_anchor {
                None => {
                    self.result.saved_params.insert(idx, saved);
                },
                Some(label) => {
                    self.result
                        .anchored_saved_params
                        .entry(label)
                        .or_default()
                        .insert(idx, saved);
                },
            }
            saved
        }
    }

    /// Whether this specification is translated for a call and the translated `fun_exp` is a
    /// temporary: the argument passed for a function-typed parameter, its entry copy, or a
    /// specification `let` bound to a function value.
    fn is_fun_value_at_call(&self, fun_exp: Option<&Exp>) -> bool {
        self.param_substitution.is_some()
            && matches!(fun_exp.map(|e| e.as_ref()), Some(ExpData::Temporary(..)))
    }

    /// Bridge the user-facing behavioral-predicate syntax to the canonical
    /// form the Boogie backend consumes. Each stateful `&mut T` input gets
    /// `Old(...)`-wrapped (triggering `save_param` for the captured pre-state
    /// temp). For `EnsuresOf` and `ResultOf`, a live post-state clone of each
    /// wrapped `&mut T` arg is appended after the existing user-provided
    /// trailing args (the result slot, if any). Idempotent.
    fn wrap_mut_ref_bp_inputs(&self, exp: &Exp) -> Exp {
        let env = self.builder.global_env();
        let ExpData::Call(node_id, Operation::Behavior(kind, range), args) = exp.as_ref() else {
            return exp.clone();
        };
        if matches!(kind, BehaviorKind::FoldsOf) {
            // The arguments of `folds_of` are `(v, i)` / `(g, i)`, not the
            // target's parameter list; there are no `&mut` input slots.
            return exp.clone();
        }
        let Some(fun_exp) = args.first() else {
            return exp.clone();
        };
        let fun_type = env.get_node_type(fun_exp.node_id());
        let Type::Fun(arg_ty_box, result_ty_box, _) = fun_type else {
            return exp.clone();
        };
        let arg_types: Vec<Type> = (*arg_ty_box).flatten();
        let num_inputs = arg_types.len();
        let num_explicit_results = (*result_ty_box).flatten().len();
        if args.len() < 1 + num_inputs {
            return exp.clone();
        }

        // Wrap `&mut` slots whose arg is stateful (ref-typed, `Borrow(Mut,
        // ...)`, `Old(...)`, or a `Temporary` of a `&mut`-typed local).
        let wrap_mask: Vec<bool> = (0..num_inputs)
            .map(|k| {
                if !arg_types[k].is_mutable_reference() {
                    return false;
                }
                let Some(arg) = args.get(k + 1) else {
                    return false;
                };
                self.is_stateful_mut_ref(arg)
            })
            .collect();
        let post_state_slot_count = wrap_mask.iter().filter(|b| **b).count();
        if post_state_slot_count == 0 {
            return exp.clone();
        }

        // `EnsuresOf` and `ResultOf` carry trailing post-state clones.
        // `EnsuresOf` also has explicit result slots between inputs and post.
        let has_post_slots = matches!(kind, BehaviorKind::EnsuresOf | BehaviorKind::ResultOf);
        let result_slots = if matches!(kind, BehaviorKind::EnsuresOf) {
            num_explicit_results
        } else {
            0
        };
        let augmented_arity = 1
            + num_inputs
            + if has_post_slots {
                result_slots + post_state_slot_count
            } else {
                0
            };
        let needs_post_state = has_post_slots && args.len() < augmented_arity;

        // Idempotent short-circuit when canonical form is already present.
        let all_wrapped = wrap_mask.iter().enumerate().all(|(k, needs_wrap)| {
            if !needs_wrap {
                return true;
            }
            matches!(
                args.get(k + 1).map(|a| a.as_ref()),
                Some(ExpData::Call(_, Operation::Old, _))
            )
        });
        if all_wrapped && !needs_post_state {
            return exp.clone();
        }

        let mut new_args: Vec<Exp> = Vec::with_capacity(augmented_arity);
        new_args.push(fun_exp.clone());
        let mut post_state_clones: Vec<Exp> = Vec::new();
        for k in 0..num_inputs {
            let arg = args[k + 1].clone();
            if wrap_mask[k] {
                // Live form (all `Old` wrappers stripped at every level):
                // `old(p).x → p.x`, `old(Select(p, x)) → p.x`, …
                let live = strip_all_olds(&arg);
                if needs_post_state {
                    post_state_clones.push(live.clone());
                }
                if matches!(arg.as_ref(), ExpData::Call(_, Operation::Old, _)) {
                    new_args.push(arg);
                } else {
                    // `in_old` propagates through `Select`/`SelectVariants`
                    // so the inner `Temporary`'s `save_param` still fires.
                    let arg_ty = env.get_node_type(arg.node_id());
                    let arg_loc = env.get_node_loc(arg.node_id());
                    let new_id = env.new_node(arg_loc, arg_ty);
                    new_args.push(ExpData::Call(new_id, Operation::Old, vec![arg]).into_exp());
                }
            } else {
                new_args.push(arg);
            }
        }
        if has_post_slots {
            for arg in args.iter().skip(1 + num_inputs) {
                new_args.push(arg.clone());
            }
            new_args.extend(post_state_clones);
        }
        ExpData::Call(
            *node_id,
            Operation::Behavior(*kind, range.clone()),
            new_args,
        )
        .into_exp()
    }

    /// True if `arg` is a stateful `&mut`-source shape: a ref-typed
    /// expression, `Borrow(Mut, ...)`, `Old(...)` of a stateful inner,
    /// a `Select`/`SelectVariants` rooted in a stateful inner, or a
    /// `Temporary` of a `&mut`-typed local.
    fn is_stateful_mut_ref(&self, arg: &Exp) -> bool {
        let env = self.builder.global_env();
        if env.get_node_type(arg.node_id()).is_reference() {
            return true;
        }
        match arg.as_ref() {
            ExpData::Call(_, Operation::Borrow(crate::ty::ReferenceKind::Mutable), _) => true,
            ExpData::Call(_, Operation::Old, inner) if inner.len() == 1 => {
                self.is_stateful_mut_ref(&inner[0])
            },
            ExpData::Call(_, Operation::Select(..), inner) if inner.len() == 1 => {
                self.is_stateful_mut_ref(&inner[0])
            },
            ExpData::Call(_, Operation::SelectVariants(..), inner) if inner.len() == 1 => {
                self.is_stateful_mut_ref(&inner[0])
            },
            ExpData::Temporary(_, idx) => self
                .fun_env
                .get_local_type(*idx)
                .as_ref()
                .is_some_and(Type::is_reference),
            _ => false,
        }
    }
}

impl<'a, T: ExpGenerator<'a>> ExpRewriterFunctions for SpecTranslator<'a, '_, T> {
    fn rewrite_exp(&mut self, exp: Exp) -> Exp {
        // A `WithStateAnchor(L)` wrapper anchors `old(..)` references of the
        // wrapped condition at the `SaveStateAnchor(L)` program point instead
        // of function entry: within the wrapper, old-state saves use `L`.
        // A single condition can contain multiple wrappers with different
        // labels (e.g. a conjunction of behavioral predicates over distinct
        // state-effecting lambda parameters), so the anchors are collected as
        // a set and each save is registered under the label of its enclosing
        // scope.
        if let ExpData::Call(_, Operation::WithStateAnchor(label), args) = exp.as_ref() {
            let saved_label = self.shared_old_label.replace(*label);
            let saved_anchor = self.current_anchor.replace(*label);
            self.result.anchors.insert(*label);
            let inner = self.rewrite_exp(args[0].clone());
            self.shared_old_label = saved_label;
            self.current_anchor = saved_anchor;
            return inner;
        }
        // `Old`-wrap stateful `&mut` BP args so `save_param` routes their
        // pre-state through captured temps.
        let exp = if let ExpData::Call(_, Operation::Behavior(_, _), _) = exp.as_ref() {
            self.wrap_mut_ref_bp_inputs(&exp)
        } else {
            exp
        };
        // For a two-state spec_fun call whose declaration takes `&mut` parameters,
        // double each `&mut` argument into a `(Old(arg), arg)` pair to match the
        // dual `(old_p, p)` parameters emitted by the Boogie backend. The `Old`
        // wrapper triggers `save_param` during descent, capturing the pre-state
        // value through a snapshot temp.
        let exp = wrap_mut_ref_spec_fun_inputs(self.builder.global_env(), &exp).unwrap_or(exp);

        // Do some pre-processing of the expression before actual rewrite, reporting
        // errors.
        let env = self.builder.global_env();
        let mut is_old = false;
        match exp.as_ref() {
            ExpData::Call(id, Operation::Old, args) => {
                is_old = true;
                // Generate an error if an `old` function is applied to a pure expression.
                let arg = &args[0];
                // Behavioral evaluators are conservatively treated as
                // stateful here even if `is_pure` cannot see their target's
                // memory summary yet. The rewrite below labels both sides of
                // the evaluator at the old state.
                let is_behavior =
                    matches!(arg.as_ref(), ExpData::Call(_, Operation::Behavior(..), _));
                // Internal anchors may snapshot otherwise-pure owned locals.
                if self.current_anchor.is_none()
                    && arg.is_pure(self.builder.global_env())
                    && !is_behavior
                    && !(self.in_inline_property && self.mentions_parameter(arg))
                {
                    let loc = self.builder.global_env().get_node_loc(*id);
                    // Compute labels for any sub-expressions which are included into this
                    // expression via substitution (from schema inclusion, for example). This
                    // is done via checking the location of the sub-expression. We also try
                    // to avoid to report a sub-expression which is a sub-expression of an
                    // already reported one.
                    let mut labels = vec![];
                    let loc_contained = |loc: &Loc, cont: &Loc| {
                        loc.file_id() == cont.file_id()
                            && cont.span().start() >= loc.span().start()
                            && cont.span().end() <= loc.span().end()
                    };
                    arg.visit_pre_order(&mut |e: &ExpData| {
                        let sub_loc = self.builder.global_env().get_node_loc(e.node_id());
                        if !loc_contained(&loc, &sub_loc)
                            && !labels.iter().any(|(l, _)| loc_contained(l, &sub_loc))
                        {
                            labels.push((sub_loc, "substituted sub-expression".to_owned()))
                        }
                        true // continue visit
                    });
                    self.builder.global_env().diag_with_labels(
                        Severity::Error,
                        &loc,
                        "`old(..)` applied to expression which does not depend on state; \
                         remove `old(..)` to use the state-independent value",
                        labels,
                    )
                }
            },
            ExpData::Call(id, Operation::Trace(TraceKind::User), args) => {
                // Generate an error if a TRACE is applied to an expression where it is not
                // allowed, i.e. if there are free LocalVar terms, excluding locals from lets.
                let loc = env.get_node_loc(*id);
                let has_free_vars = args[0]
                    .free_vars_with_types(env)
                    .iter()
                    .any(|(s, _)| !self.let_locals.contains_key(s));
                if has_free_vars {
                    env.error(
                        &loc,
                        "`TRACE(..)` function cannot be used for expressions depending \
                             on quantified variables or spec function parameters",
                    )
                }
            },
            _ => {},
        }
        // Save and restore `in_old` rather than unconditionally clearing it on
        // exit: when we are already inside an outer `old(...)` (or the wrapper
        // `wrap_mut_ref_spec_fun_inputs` synthesizes a nested `Old(c)`), the
        // surrounding context must survive the descent into this node.
        let prev_in_old = self.in_old;
        if is_old {
            self.in_old = true;
        }
        let exp = self.rewrite_exp_descent(exp);
        self.in_old = prev_in_old;
        exp
    }

    fn rewrite_local_var(&mut self, id: NodeId, sym: Symbol) -> Option<Exp> {
        if !self.is_shadowed(sym) {
            if let Some(temp) = self.let_locals.get(&sym) {
                // Need to create new node id since the replacement `temp` may
                // differ w.r.t. references.
                let env = self.builder.global_env();
                let new_node_id =
                    env.new_node(env.get_node_loc(id), self.builder.get_local_type(*temp));
                return Some(ExpData::Temporary(new_node_id, *temp).into_exp());
            }
        }
        None
    }

    fn rewrite_temporary(&mut self, id: NodeId, idx: TempIndex) -> Option<Exp> {
        // Compute the effective index.
        let mut effective_idx = self.apply_param_substitution(idx);
        let local_type = self.builder.get_local_type(effective_idx);
        if self.in_old || (self.in_post_state && !local_type.is_mutable_reference()) {
            // We access a param inside of old context, or a value which might have been
            // mutated as we are in the post state. We need to create a temporary
            // to save their value at function entry, and deliver this temporary here.
            //
            // Notice that a redundant copy of a value (i.e. one which is not mutated)
            // is removed by copy propagation, so we do not need to
            // care about optimizing this here.
            effective_idx = self.save_param(effective_idx);
        }
        if effective_idx != idx {
            let effective_type = self.builder.get_local_type(effective_idx);
            let loc = self.builder.global_env().get_node_loc(id);
            let new_id = self.builder.global_env().new_node(loc, effective_type);
            Some(ExpData::Temporary(new_id, effective_idx).into_exp())
        } else {
            None
        }
    }

    fn rewrite_call(&mut self, id: NodeId, oper: &Operation, args: &[Exp]) -> Option<Exp> {
        use ExpData::*;
        use Operation::*;
        match oper {
            // Global(None): fall back to save_memory when in old context
            Global(None) if self.in_old => Some(
                Call(
                    id,
                    Global(Some(self.save_memory(self.builder.get_memory_of_node(id)))),
                    args.to_owned(),
                )
                .into_exp(),
            ),
            Exists(None) if self.in_old => Some(
                Call(
                    id,
                    Exists(Some(self.save_memory(self.builder.get_memory_of_node(id)))),
                    args.to_owned(),
                )
                .into_exp(),
            ),
            // Snapshot the enclosing pre-state explicitly, just as for old
            // reads. It is function entry for a definition, but call entry
            // for a callee contract and the anchor point for an inline spec.
            // Boogie-native old() would incorrectly use the caller's entry
            // when the resource changed before an opaque call.
            SpecPublish(range) | SpecRemove(range) | SpecUpdate(range) if range.pre.is_none() => {
                let label = self.save_memory(self.builder.get_memory_of_node(id));
                let new_range = MemoryRange {
                    pre: Some(label),
                    post: range.post,
                };
                let new_oper = match oper {
                    SpecPublish(_) => SpecPublish(new_range),
                    SpecRemove(_) => SpecRemove(new_range),
                    SpecUpdate(_) => SpecUpdate(new_range),
                    _ => unreachable!(),
                };
                Some(Call(id, new_oper, args.to_owned()).into_exp())
            },
            // SpecFunction with labels from state labels: still may need pre-state SaveMem
            SpecFunction(mid, fid, range) if !range.is_default() => {
                // If the spec fun uses old() and has no pre-label, save memory
                // for the pre-state. This happens with `..S |~ spec_fun(a)` where
                // post=S but pre=None (function entry).
                let inst = self.builder.global_env().get_node_instantiation(id);
                let (uses_old, old_memory, used_memory) = {
                    let module_env = self.builder.global_env().get_module(*mid);
                    let decl = module_env.get_spec_fun(*fid);
                    (
                        decl.uses_old,
                        decl.old_memory_instantiated(&inst),
                        decl.used_memory_instantiated(&inst),
                    )
                };
                if uses_old && !old_memory.is_empty() && range.pre.is_none() {
                    let label = self.save_memory_concrete(used_memory);
                    let new_range = MemoryRange {
                        pre: Some(label),
                        post: range.post,
                    };
                    Some(Call(id, SpecFunction(*mid, *fid, new_range), args.to_owned()).into_exp())
                } else {
                    None
                }
            },
            // SpecFunction in old context: save memory for pre-state
            SpecFunction(mid, fid, range) if self.in_old => {
                let inst = self.builder.global_env().get_node_instantiation(id);
                let used_memory = {
                    let env = self.builder.global_env();
                    let decl = env.get_module(*mid).get_spec_fun(*fid).clone();
                    let mut used_memory = decl.used_memory_instantiated(&inst);
                    used_memory.extend(well_known::object_spec_exists_at_memory(
                        env,
                        mid.qualified(*fid),
                        &inst,
                    ));
                    used_memory
                };
                let label = self.save_memory_concrete(used_memory);
                let new_range = MemoryRange {
                    pre: Some(label),
                    post: range.post,
                };
                Some(Call(id, SpecFunction(*mid, *fid, new_range), args.to_owned()).into_exp())
            },
            // SpecFunction outside old but uses_old: save memory for pre-state
            SpecFunction(mid, fid, range) if !self.in_old => {
                let inst = self.builder.global_env().get_node_instantiation(id);
                let (uses_old, old_memory, used_memory) = {
                    let module_env = self.builder.global_env().get_module(*mid);
                    let decl = module_env.get_spec_fun(*fid);
                    (
                        decl.uses_old,
                        decl.old_memory_instantiated(&inst),
                        decl.used_memory_instantiated(&inst),
                    )
                };
                if uses_old && !old_memory.is_empty() {
                    let label = self.save_memory_concrete(used_memory);
                    let new_range = MemoryRange {
                        pre: Some(label),
                        post: range.post,
                    };
                    Some(Call(id, SpecFunction(*mid, *fid, new_range), args.to_owned()).into_exp())
                } else {
                    None
                }
            },
            // An explicit post label does not supply the implicit entry state.
            // Save that entry state for `..S` just as for an unlabeled call.
            Behavior(_, range) if range.pre.is_some() => None,
            // Behavior that needs a pre-state label. When the whole
            // evaluator is under `old(..)`, both of its states are the old
            // state: leaving `post` unlabeled would let `result_of` and other
            // post-reading evaluators observe current memory.
            Behavior(kind, range) if needs_pre_label(kind, self.in_old) => {
                let env = self.builder.global_env();
                if let Some(ExpData::Call(closure_id, Operation::Closure(mid, fid, _), _)) =
                    args.first().map(|a| a.as_ref())
                {
                    let inst = env.get_node_instantiation(*closure_id);
                    let used_memory = crate::spec_derivation::behavioral_target_memory(
                        env,
                        mid.qualified(*fid),
                        &inst,
                    );
                    if range.post.is_some() && used_memory.is_empty() {
                        return None;
                    }
                    let label = self.save_memory_concrete(used_memory);
                    let new_range = MemoryRange {
                        pre: Some(label),
                        post: self.in_old.then_some(label).or(range.post),
                    };
                    Some(Call(id, Behavior(*kind, new_range), args.to_owned()).into_exp())
                } else if let Some(ExpData::Call(_, Operation::Select(smid, sid, field_id), _)) =
                    args.first().map(|a| a.as_ref())
                {
                    // Struct-field function value (e.g. `pool.pricing.0`):
                    // the closure's memory footprint is declared by the
                    // struct's field spec (`reads_of<f> …` / `modifies_of<f> …`).
                    // Using `self.fun_env.get_spec_used_memory()` here would miss
                    // these resources, leaving the pre-state label unsaved at
                    // procedure entry.
                    let struct_env = env.get_module(*smid).into_struct(*sid);
                    let field_sym = field_id.symbol();
                    let memory = collect_field_access_memory(env, &struct_env, field_sym);
                    if range.post.is_some() && memory.is_empty() {
                        return None;
                    }
                    let label = self.save_memory_shared(&memory, self.type_args);
                    let new_range = MemoryRange {
                        pre: Some(label),
                        post: self.in_old.then_some(label).or(range.post),
                    };
                    Some(Call(id, Behavior(*kind, new_range), args.to_owned()).into_exp())
                } else {
                    // Any other function value: the enclosing function's spec_used_memory,
                    // which includes the memory of a declared `modifies_of` / `reads_of`
                    // frame. At a call, the call site also saves under this label the memory
                    // of the closures passed for function-typed parameters; the label is kept
                    // under a post label (`..S |~ ..`) too, where leaving the pre-state
                    // unlabeled would read it from the memory after the call.
                    let at_call = self.is_fun_value_at_call(args.first());
                    let used_memory = self.fun_env.get_spec_used_memory().clone();
                    if !at_call && range.post.is_some() && used_memory.is_empty() {
                        return None;
                    }
                    let label = self.save_memory_shared(&used_memory, self.type_args);
                    if at_call {
                        self.result.fun_param_entry_labels.insert(label);
                    }
                    let new_range = MemoryRange {
                        pre: Some(label),
                        post: self.in_old.then_some(label).or(range.post),
                    };
                    Some(Call(id, Behavior(*kind, new_range), args.to_owned()).into_exp())
                }
            },
            Old => Some(args[0].to_owned()),
            Result(n) => {
                self.builder.set_loc_from_node(id);
                Some(self.builder.mk_temporary(self.ret_locals[*n]))
            },
            Trace(kind) => {
                let exp = args[0].to_owned();
                let env = self.builder.global_env();
                let loc = env.get_node_loc(id);
                let trace_id = env.new_node(loc, env.get_node_type(exp.node_id()));
                self.result
                    .debug_traces
                    .push((trace_id, *kind, exp.clone()));
                Some(exp)
            },
            _ => None,
        }
    }

    fn rewrite_node_id(&mut self, id: NodeId) -> Option<NodeId> {
        if self.type_args.is_empty() {
            None
        } else {
            ExpData::instantiate_node(self.builder.global_env(), id, self.type_args)
        }
    }

    fn rewrite_enter_scope<'c>(
        &mut self,
        _id: NodeId,
        decls: impl Iterator<Item = &'c (NodeId, Symbol)>,
    ) {
        self.shadowed.push(decls.map(|(_, name)| *name).collect())
    }

    fn rewrite_exit_scope(&mut self, _id: NodeId) {
        self.shadowed.pop();
    }
}

/// Returns true if a behavioral predicate of given kind needs a pre-state memory label.
/// `ensures_of`, `result_of`, and `write_of` always need pre-state (they compare pre vs post).
/// `aborts_of` and `requires_of` only need pre-state if inside `old()`.
fn needs_pre_label(kind: &BehaviorKind, in_old: bool) -> bool {
    in_old || kind.is_two_state()
}

/// Memory accessed by a struct field's function value, as declared by the
/// struct's `reads_of<f> …` / `modifies_of<f> …` specs. Used to populate
/// `saved_memory` when a behavioral predicate like `result_of<s.f>(…)` needs
/// a pre-state label: without this the Boogie evaluator's `old_*` memory
/// slot would reference an unsaved snapshot variable.
///
/// Wildcard (`*`) is approximated by all `key` structs reachable from the
/// current `GlobalEnv`. Mono-based exact expansion isn't available here
/// (the spec translator runs before `mono_analysis`), so over-saving is
/// acceptable: extra saved memory only adds a cheap `SaveMem` at procedure
/// entry without affecting verification soundness.
/// For a two-state spec_fun call (whose declaration emits dual `(old_p, p)`
/// Boogie parameters for each `&mut` input), double each `&mut` argument into
/// a `(Old(arg), arg)` pair. The `Old` wrapper triggers `save_param` during
/// `rewrite_temporary`, so the pre-state value is captured via a snapshot temp
/// at function entry — matching the mechanism used for `&mut` arguments to
/// behavioral predicates.
///
/// Inspects only the top node; returns `None` when nothing needs doubling.
/// Idempotent: detects when args have already been doubled by comparing
/// `args.len()` against `decl.params.len()`.
pub fn wrap_mut_ref_spec_fun_inputs(env: &GlobalEnv, exp: &Exp) -> Option<Exp> {
    let ExpData::Call(node_id, Operation::SpecFunction(mid, fid, range), args) = exp.as_ref()
    else {
        return None;
    };
    let (uses_old, params) = {
        let module_env = env.get_module(*mid);
        let decl = module_env.get_spec_fun(*fid);
        (decl.uses_old, decl.params.clone())
    };
    let any_mut = params
        .iter()
        .any(|Parameter(_, ty, _)| ty.is_mutable_reference());
    // The length test rejects args already doubled by a prior pass.
    if !uses_old || !any_mut || args.len() != params.len() {
        return None;
    }
    let mut new_args: Vec<Exp> = Vec::with_capacity(args.len() * 2);
    for (Parameter(_, ty, _), arg) in params.iter().zip(args.iter()) {
        if ty.is_mutable_reference() {
            let arg_ty = env.get_node_type(arg.node_id());
            let arg_loc = env.get_node_loc(arg.node_id());
            let new_id = env.new_node(arg_loc, arg_ty);
            new_args.push(ExpData::Call(new_id, Operation::Old, vec![arg.clone()]).into_exp());
        }
        new_args.push(arg.clone());
    }
    Some(
        ExpData::Call(
            *node_id,
            Operation::SpecFunction(*mid, *fid, range.clone()),
            new_args,
        )
        .into_exp(),
    )
}

/// Apply [`wrap_mut_ref_spec_fun_inputs`] to every spec-fun call in `exp`.
/// The instrumenting path doubles per node as it descends; callers that
/// translate a raw spec expression (with no instrumentation) need this
/// standalone traversal to reach the same canonical form.
pub fn wrap_mut_ref_spec_fun_inputs_deep(env: &GlobalEnv, exp: &Exp) -> Exp {
    struct Doubler<'a> {
        env: &'a GlobalEnv,
    }
    impl ExpRewriterFunctions for Doubler<'_> {
        fn rewrite_call(&mut self, id: NodeId, oper: &Operation, args: &[Exp]) -> Option<Exp> {
            if !matches!(oper, Operation::SpecFunction(..)) {
                return None;
            }
            let exp = ExpData::Call(id, oper.clone(), args.to_vec()).into_exp();
            wrap_mut_ref_spec_fun_inputs(self.env, &exp)
        }
    }
    Doubler { env }.rewrite_exp(exp.clone())
}

fn collect_field_access_memory(
    env: &crate::model::GlobalEnv,
    struct_env: &crate::model::StructEnv,
    field_sym: Symbol,
) -> BTreeSet<QualifiedInstId<StructId>> {
    let mut memory: BTreeSet<QualifiedInstId<StructId>> = BTreeSet::new();
    for access in struct_env.get_field_access_of() {
        if access.fun_param != field_sym {
            continue;
        }
        if access.frame_spec.modifies_all || access.frame_spec.reads_all {
            for module in env.get_modules() {
                for s in module.get_structs() {
                    if s.get_abilities().has_key() {
                        memory.insert(s.get_qualified_id().instantiate(vec![]));
                    }
                }
            }
        } else {
            memory.extend(access.used_memory.iter().cloned());
            memory.extend(access.old_memory.iter().cloned());
        }
        break;
    }
    memory
}
