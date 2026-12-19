// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    ast::{
        AbortKind, AccessSpecifier, AccessSpecifierKind, Address, AddressSpecifier, BehaviorKind,
        Exp, ExpData, LambdaCaptureKind, MatchArm, MemoryLabel, MemoryRange, ModuleName, Operation,
        Pattern, QualifiedSymbol, QuantKind, ResourceSpecifier, RewriteResult, Spec, TempIndex,
        Value,
    },
    builder::{
        model_builder::{
            AnyFunEntry, BuiltinReceiverType, ConstEntry, EntryVisibility, LocalVarEntry,
            StructEntry, StructLayout,
        },
        module_builder::{ModuleBuilder, SpecBlockContext},
    },
    exp_rewriter::ExpRewriterFunctions,
    metadata::{
        lang_feature_versions::{
            LANGUAGE_VERSION_FOR_ITER_UNSCOPED_BOUNDS, LANGUAGE_VERSION_FOR_SINT,
        },
        LanguageVersion, LATEST_STABLE_LANGUAGE_VERSION_VALUE,
    },
    model::{
        FieldData, FieldId, FunId, FunctionKind, GlobalEnv, Loc, ModuleId, NodeId, Parameter,
        QualifiedId, QualifiedInstId, SpecFunId, StructId, SurfaceSyntax, TypeParameter,
        TypeParameterKind, UserId, Visibility,
    },
    symbol::{Symbol, SymbolPool},
    ty::{
        AbilityContext, AbilityInference, Constraint, ConstraintContext, ErrorMessageContext,
        PrimitiveType, ReceiverFunctionInstance, ReferenceKind, Substitution, Type,
        TypeDisplayContext, TypeUnificationError, UnificationContext, Variance, WideningOrder,
        BOOL_TYPE,
    },
    well_known::{
        BORROW_GLOBAL, BORROW_GLOBAL_MUT, UNSPECIFIED_ABORT_CODE,
        VECTOR_FUNCS_WITH_BYTECODE_INSTRS, VECTOR_MODULE,
    },
};
use codespan_reporting::diagnostic::Severity;
use itertools::Itertools;
use legacy_move_compiler::{
    expansion::ast::{self as EA},
    parser::ast::{self as PA, CallKind, Field},
    shared::{unique_map::UniqueMap, Identifier, Name},
};
use move_core_types::{
    ability::{Ability, AbilitySet},
    account_address::AccountAddress,
    function::ClosureMask,
    language_storage::{BORROW, BORROW_MUT},
};
use move_ir_types::{
    location::{sp, Spanned},
    sp,
};
use num::{BigInt, FromPrimitive, Zero};
use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, LinkedList},
    mem,
};

#[derive(Debug)]
pub(crate) struct ExpTranslator<'env, 'translator, 'module_translator> {
    pub parent: &'module_translator mut ModuleBuilder<'env, 'translator>,
    /// Mode of translation: spec, impl, or impl-as-spec
    pub mode: ExpTranslationMode,
    /// A symbol table for type parameters.
    pub type_params_table: BTreeMap<Symbol, Type>,
    /// Type parameters in sequence they have been added.
    pub type_params: Vec<(Symbol, Type, TypeParameterKind, Loc)>,
    /// Function pointer table
    pub fun_ptrs_table: BTreeMap<Symbol, (Symbol, Vec<Symbol>)>,
    /// A scoped symbol table for local names. The first element in the list contains the most
    /// inner scope.
    pub local_table: LinkedList<BTreeMap<Symbol, LocalVarEntry>>,
    /// The name of the function this expression is associated with, if there is one.
    pub fun_name: Option<QualifiedSymbol>,
    /// Context for tracking constant usage. When set, user of the constant
    /// being translated will be recorded in it.
    pub constant_use_context: Option<UserId>,
    /// Whether we are translating an inline function body.
    pub fun_is_inline: bool,
    /// The result type of the function this expression is associated with.
    pub result_type: Option<Type>,
    /// A stack of return types for nested lambda expressions.
    /// The top of the stack refers to the nearest enclosing lambda expression.
    pub lambda_result_type_stack: Vec<Type>,
    /// Status for the `old(...)` expression form.
    pub old_status: OldExpStatus,
    /// The currently build type substitution.
    pub subs: Substitution,
    /// A counter for generating type variables.
    pub type_var_counter: u32,
    /// A marker to indicate the node_counter start state.
    pub node_counter_start: usize,
    /// The locals which have been accessed with this translator. The boolean indicates whether
    /// they ore accessed in `old(..)` context.
    pub accessed_locals: BTreeSet<(Symbol, bool)>,
    /// The number of outer context scopes in  `local_table` which are accounted for in
    /// `accessed_locals`. See also documentation of function `mark_context_scopes`.
    pub outer_context_scopes: usize,
    /// A flag to indicate whether errors have been generated so far.
    pub had_errors: RefCell<bool>,
    /// Set containing all the functions called during translation.
    pub called_spec_funs: BTreeSet<(ModuleId, SpecFunId)>,
    /// A mapping from SpecId to SpecBlock (expansion ast)
    pub spec_block_map: BTreeMap<EA::SpecId, EA::SpecBlock>,
    /// A mapping from SpecId to the parameter and return type of lambda
    /// which is populated during translation of lambda
    pub spec_lambda_map: BTreeMap<EA::SpecId, (Pattern, Type)>,
    /// A mapping from expression node id to associated placeholders which are to be processed
    /// after function body checking and all type inference is done.
    pub placeholder_map: BTreeMap<NodeId, ExpPlaceholder>,
    /// Whether `post_process_body` runs for `post_process_spec_exp`.
    in_spec_exp_post_process: bool,
    /// A flag to indicate whether to insert freeze operation
    pub insert_freeze: bool,
    /// A stack of open loops and their optional label
    pub loop_stack: Vec<Option<PA::Label>>,
    /// Map from state label names to their GlobalId, ensuring the same label name
    /// always resolves to the same MemoryLabel across behavior predicates.
    pub state_label_map: BTreeMap<Symbol, MemoryLabel>,
    /// True while translating an argument expression of a behavioral predicate
    /// (`ensures_of` / `result_of` / etc.). In this context, `&mut x.foo`
    /// selector borrows are accepted in spec mode (the spec rewriter and
    /// Boogie translator interpret them as field-path expressions over the
    /// underlying mut-ref param).
    pub in_behavior_pred_arg: bool,
    /// Whether the expression currently translated is the function target of
    /// a behavioral predicate. Inline functions are legal in this position:
    /// the inliner resolves the predicate before function-value lowering.
    pub in_behavior_pred_target: bool,
}

#[derive(Debug)]
pub enum ExpPlaceholder {
    /// If attached to an expression, a placeholder for a spec block.  We need to check spec
    /// blocks at the end of checking the function body such that they do not influence type
    /// inference.
    SpecBlockInfo {
        /// Spec block id assigned by the parser
        spec_id: EA::SpecId,
        /// Locals at the point of the spec block, with an optional assigned TempIndex.
        locals: BTreeMap<Symbol, (Loc, Type, Option<TempIndex>)>,
    },
    /// If attached to an expression, a placeholder for a field selection for which the full
    /// structure type was not known yet, but should be at the end of function body checking.
    FieldSelectInfo { struct_ty: Type, field_name: Symbol },
    /// If attached to an expression, a placeholder for a receiver call which has not been
    /// resolved yet, but should be at the end of function body checking.
    ReceiverCallInfo {
        name: Symbol,
        generics: Option<Vec<Type>>,
        arg_types: Vec<Type>,
        result_type: Type,
    },
}

/// Mode of translation
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum ExpTranslationMode {
    /// Translate the specification language fragment
    Spec,
    /// Translate the implementation language fragment
    Impl,
}

#[derive(Debug, PartialEq)]
pub(crate) enum OldExpStatus {
    NotSupported,
    OutsideOld,
    InsideOld,
}

/// # General

impl<'env, 'translator, 'module_translator> ExpTranslator<'env, 'translator, 'module_translator> {
    pub fn new(parent: &'module_translator mut ModuleBuilder<'env, 'translator>) -> Self {
        let node_counter_start = parent.parent.env.next_free_node_number();
        Self {
            parent,
            mode: ExpTranslationMode::Spec,
            type_params_table: BTreeMap::new(),
            type_params: vec![],
            fun_ptrs_table: BTreeMap::new(),
            local_table: LinkedList::new(),
            fun_name: None,
            constant_use_context: None,
            fun_is_inline: false,
            result_type: None,
            lambda_result_type_stack: vec![],
            old_status: OldExpStatus::NotSupported,
            subs: Substitution::new(),
            type_var_counter: 0,
            node_counter_start,
            accessed_locals: BTreeSet::new(),
            outer_context_scopes: 0,
            had_errors: RefCell::default(),
            called_spec_funs: BTreeSet::new(),
            spec_block_map: BTreeMap::new(),
            spec_lambda_map: BTreeMap::new(),
            placeholder_map: BTreeMap::new(),
            in_spec_exp_post_process: false,
            insert_freeze: true,
            loop_stack: vec![],
            state_label_map: BTreeMap::new(),
            in_behavior_pred_arg: false,
            in_behavior_pred_target: false,
        }
    }

    pub fn new_with_old(
        parent: &'module_translator mut ModuleBuilder<'env, 'translator>,
        allow_old: bool,
    ) -> Self {
        let mut et = ExpTranslator::new(parent);
        if allow_old {
            et.old_status = OldExpStatus::OutsideOld;
        } else {
            et.old_status = OldExpStatus::NotSupported;
        };
        et
    }

    /// Returns `Some(())` if language version checks out.  Otherwise,
    /// issues an error message and returns `None`.
    pub fn check_language_version(
        &self,
        loc: &Loc,
        feature: &str,
        version_min: LanguageVersion,
    ) -> Option<()> {
        self.parent
            .test_language_version(loc, feature, version_min)
            .then_some(())
    }

    pub fn set_spec_block_map(&mut self, map: BTreeMap<EA::SpecId, EA::SpecBlock>) {
        self.spec_block_map = map
    }

    pub fn set_fun_name(&mut self, name: QualifiedSymbol) {
        self.fun_is_inline = self
            .parent
            .parent
            .fun_table
            .get(&name)
            .map(|e| e.kind == FunctionKind::Inline)
            .unwrap_or_default();
        self.fun_name = Some(name)
    }

    pub fn set_constant_use_context(&mut self, context: UserId) {
        self.constant_use_context = Some(context)
    }

    pub fn set_result_type(&mut self, ty: Type) {
        self.result_type = Some(ty)
    }

    pub fn set_translate_move_fun(&mut self) {
        self.mode = ExpTranslationMode::Impl;
    }

    pub fn is_spec_mode(&self) -> bool {
        matches!(self.mode, ExpTranslationMode::Spec)
    }

    /// In specification expressions, ghost fields (`ghost f: T;` from the
    /// struct's spec block) are selectable like ordinary fields; in code
    /// contexts they do not exist. Returns the declared (uninstantiated) field type.
    pub fn lookup_ghost_field_decl(
        &self,
        id: &QualifiedId<StructId>,
        field_name: Symbol,
    ) -> Option<Type> {
        if self.is_spec_mode() {
            self.parent
                .parent
                .lookup_struct_ghost_field_decl(id, field_name)
        } else {
            None
        }
    }

    pub fn type_variance(&self) -> Variance {
        if self.mode == ExpTranslationMode::Impl {
            Variance::ShallowImplVariance
        } else {
            // In specification mode all integers are automatically extended to `num`, and
            // reference types are ignored.
            Variance::SpecVariance
        }
    }

    pub fn type_variance_for_inline(&self) -> Variance {
        if self.mode == ExpTranslationMode::Impl {
            Variance::ShallowImplInlineVariance
        } else {
            // In specification mode all integers are automatically extended to `num`, and
            // reference types are ignored.
            Variance::SpecVariance
        }
    }

    pub fn type_variance_if_inline(&self, for_inline: bool) -> Variance {
        if for_inline {
            self.type_variance_for_inline()
        } else {
            self.type_variance()
        }
    }

    /// Checks whether an entry declaration is visible in the current translation mode.
    pub fn is_visible(&self, visibility: EntryVisibility) -> bool {
        matches!(
            (self.mode, visibility),
            (_, EntryVisibility::SpecAndImpl)
                | (ExpTranslationMode::Impl, EntryVisibility::Impl)
                | (ExpTranslationMode::Spec, EntryVisibility::Spec,)
        )
    }

    /// Extract a map from names to types from the scopes of this translator.
    pub fn extract_var_map(&self) -> BTreeMap<Symbol, LocalVarEntry> {
        let mut vars: BTreeMap<Symbol, LocalVarEntry> = BTreeMap::new();
        for s in &self.local_table {
            vars.extend(s.clone());
        }
        vars
    }

    /// Get type parameters with names from this translator (old style)
    pub fn get_type_params_with_name(&self) -> Vec<(Symbol, Type, Loc)> {
        self.type_params
            .iter()
            .map(|(name, ty, _abilities, loc)| (*name, ty.clone(), loc.clone()))
            .collect()
    }

    /// Get type parameters declared so far.
    pub fn get_type_params(&self) -> Vec<TypeParameter> {
        self.type_params
            .iter()
            .map(|(name, _, kind, loc)| TypeParameter(*name, kind.clone(), loc.clone()))
            .collect()
    }

    /// Shortcut to access the env
    pub fn env(&self) -> &GlobalEnv {
        self.parent.parent.env
    }

    /// Shortcut for accessing symbol pool.
    pub fn symbol_pool(&self) -> &SymbolPool {
        self.env().symbol_pool()
    }

    /// Shortcut for translating a Move AST location into ours.
    pub fn to_loc(&self, loc: &move_ir_types::location::Loc) -> Loc {
        self.env().to_loc(loc)
    }

    /// Shortcut for reporting an error.
    pub fn error(&self, loc: &Loc, msg: &str) {
        self.error_with_notes(loc, msg, vec![])
    }

    /// Shortcut for reporting an error.
    pub fn error_with_notes(&self, loc: &Loc, msg: &str, notes: Vec<String>) {
        *self.had_errors.borrow_mut() = true;
        self.parent.parent.error_with_notes(loc, msg, notes);
    }

    /// Shortcut for reporting an error.
    pub fn error_with_labels(&self, loc: &Loc, msg: &str, labels: Vec<(Loc, String)>) {
        *self.had_errors.borrow_mut() = true;
        self.env().error_with_labels(loc, msg, labels);
    }

    /// Shortcut for reporting an error.
    pub fn error_with_notes_and_labels(
        &mut self,
        loc: &Loc,
        msg: &str,
        notes: Vec<String>,
        labels: Vec<(Loc, String)>,
    ) {
        *self.had_errors.borrow_mut() = true;
        self.env()
            .diag_with_primary_notes_and_labels(Severity::Error, loc, msg, "", notes, labels);
    }

    /// Shortcut for reporting a bug
    pub fn bug(&self, loc: &Loc, msg: &str) {
        self.env().diag(Severity::Bug, loc, msg)
    }

    /// Creates a fresh type variable.
    fn fresh_type_var(&mut self) -> Type {
        Type::Var(self.fresh_type_var_idx())
    }

    /// Creates a fresh type variable.
    fn fresh_type_var_idx(&mut self) -> u32 {
        let idx = self.type_var_counter;
        self.type_var_counter += 1;
        idx
    }

    /// Creates a fresh type variable with an associated constraint.
    fn fresh_type_var_constr(&mut self, loc: Loc, order: WideningOrder, ctr: Constraint) -> Type {
        let idx = self.fresh_type_var_idx();
        self.add_constraint(
            &loc,
            &Type::Var(idx),
            Variance::NoVariance,
            order,
            ctr,
            Some(ConstraintContext::default()),
        )
        .expect("success on fresh var");
        Type::Var(idx)
    }

    /// Creates N fresh type variables.
    fn fresh_type_vars(&mut self, n: usize) -> Vec<Type> {
        (0..n).map(|_| self.fresh_type_var()).collect()
    }

    /// Shortcut to create a new node id and assigns type and location to it.
    pub fn new_node_id_with_type_loc(&self, ty: &Type, loc: &Loc) -> NodeId {
        self.env().new_node(loc.clone(), ty.clone())
    }

    // Short cut for getting node type.
    pub fn get_node_type(&self, node_id: NodeId) -> Type {
        self.env().get_node_type(node_id)
    }

    // Short cut for getting node type.
    pub fn get_node_type_opt(&self, node_id: NodeId) -> Option<Type> {
        self.env().get_node_type_opt(node_id)
    }

    // Short cut for getting node location.
    pub fn get_node_loc(&self, node_id: NodeId) -> Loc {
        self.env().get_node_loc(node_id)
    }

    // Short cut for getting node instantiation.
    pub fn get_node_instantiation_opt(&self, node_id: NodeId) -> Option<Vec<Type>> {
        self.env().get_node_instantiation_opt(node_id)
    }

    /// Shortcut to update node type.
    pub fn update_node_type(&self, node_id: NodeId, ty: Type) {
        self.env().update_node_type(node_id, ty);
    }

    /// Shortcut to set/update instantiation for the given node id.
    fn set_node_instantiation(&self, node_id: NodeId, instantiation: Vec<Type>) {
        self.parent
            .parent
            .env
            .set_node_instantiation(node_id, instantiation);
    }

    fn update_node_instantiation(&self, node_id: NodeId, instantiation: Vec<Type>) {
        self.parent
            .parent
            .env
            .update_node_instantiation(node_id, instantiation);
    }

    /// Finalizes types in this translator, producing errors if post_process is true and
    /// some could not be inferred
    /// and remained incomplete.
    /// TODO: refactor `finalize_types` to avoid running it two times before and after post processing
    pub fn finalize_types(&mut self, post_process: bool) {
        if !*self.had_errors.borrow() {
            let mut reported_vars = BTreeSet::new();
            for i in self.node_counter_start..self.env().next_free_node_number() {
                let node_id = NodeId::new(i);
                if let Some(ty) = self.get_node_type_opt(node_id) {
                    let ty = self.finalize_type(node_id, &ty, &mut reported_vars, post_process);
                    self.update_node_type(node_id, ty);
                }
                if let Some(inst) = self.get_node_instantiation_opt(node_id) {
                    let inst = inst
                        .iter()
                        .map(|ty| self.finalize_type(node_id, ty, &mut reported_vars, post_process))
                        .collect_vec();
                    self.update_node_instantiation(node_id, inst);
                }
            }
        }
    }

    /// Finalize the given type, producing an error if it is not complete, or if
    /// invalid type instantiations are found. Free type variables found and
    /// reported are added to `reported_vars` to avoid duplicate errors.
    fn finalize_type(
        &mut self,
        node_id: NodeId,
        ty: &Type,
        reported_vars: &mut BTreeSet<u32>,
        post_process: bool,
    ) -> Type {
        let ty = self.subs.specialize_with_defaults(ty);
        let mut incomplete = false;
        let mut visitor = |t: &Type| {
            use Type::*;
            if let Var(id) = t {
                if !reported_vars.contains(id) {
                    incomplete = true;
                    reported_vars.insert(*id);
                }
            }
        };
        ty.visit(&mut visitor);
        if incomplete && post_process {
            let displayed_ty = format!("{}", ty.display(&self.type_display_context()));
            // Skip displaying the error message if there is already an error in the type;
            // we must have another message about it already.
            if !displayed_ty.contains("*error*") {
                let loc = self.env().get_node_loc(node_id);
                self.error(
                    &loc,
                    &format!(
                        "unable to infer instantiation of type `{}` \
                        (consider providing type arguments or annotating the type)",
                        displayed_ty
                    ),
                );
            }
        }
        ty
    }

    /// Constructs a type display context used to visualize types in error messages.
    pub fn type_display_context(&self) -> TypeDisplayContext<'_> {
        let mut ctx = self.parent.parent.type_display_context();
        ctx.type_param_names = Some(self.type_params.iter().map(|(s, ..)| *s).collect());
        ctx.subs_opt = Some(&self.subs);
        ctx.module_name = Some(self.parent.module_name.clone());
        ctx
    }

    /// Creates an error expression.
    pub fn new_error_exp(&mut self) -> ExpData {
        let id = self.new_node_id_with_type_loc(&Type::Error, &self.env().internal_loc());
        ExpData::Invalid(id)
    }

    /// Enters a new scope in the locals table.
    pub fn enter_scope(&mut self) {
        self.local_table.push_front(BTreeMap::new());
    }

    /// Exits the most inner scope of the locals table.
    pub fn exit_scope(&mut self) {
        self.local_table.pop_front();
    }

    /// Pushes the given lambda result type onto the stack.
    pub fn push_lambda_result_type(&mut self, result_type: &Type) {
        self.lambda_result_type_stack.push(result_type.clone());
    }

    /// Pops the top element from the lambda result type stack.
    pub fn pop_lambda_result_type(&mut self) {
        self.lambda_result_type_stack.pop();
    }

    /// Mark the current active scope level as context, i.e. symbols which are not
    /// declared in this expression. This is used to determine what
    /// `get_accessed_context_locals` returns.
    #[allow(unused)]
    pub fn mark_context_scopes(mut self) -> Self {
        self.outer_context_scopes = self.local_table.len();
        self
    }

    /// Gets the locals this translator has accessed so far and which belong to the
    /// context, i.a. are not declared in this expression.
    #[allow(unused)]
    pub fn get_accessed_context_locals(&self) -> Vec<(Symbol, bool)> {
        self.accessed_locals.iter().cloned().collect_vec()
    }

    /// Defines a type parameter.
    pub fn define_type_param(
        &mut self,
        loc: &Loc,
        name: Symbol,
        ty: Type,
        kind: TypeParameterKind,
        report_errors: bool,
    ) {
        if let Type::TypeParameter(..) = &ty {
            if self.type_params_table.insert(name, ty.clone()).is_some() && report_errors {
                let param_name = name.display(self.symbol_pool());
                let prev_loc = self
                    .type_params
                    .iter()
                    .find_map(
                        |(prev_name, _ty, _kind, loc)| {
                            if prev_name == &name {
                                Some(loc)
                            } else {
                                None
                            }
                        },
                    );
                self.error_with_labels(
                    loc,
                    &format!("duplicate declaration of type parameter `{}`", param_name),
                    vec![(
                        prev_loc.expect("location").clone(),
                        "previously declared here".to_string(),
                    )],
                );
            }
            self.type_params.push((name, ty, kind, loc.clone()));
        } else if report_errors {
            let param_name = name.display(self.symbol_pool());
            let context = TypeDisplayContext::new(self.env());
            self.error(
                loc,
                &format!(
                    "expect type placeholder `{}` to be a `TypeParameter`, found `{}`",
                    param_name,
                    ty.display(&context)
                ),
            );
        }
    }

    /// Defines a vector of formal type parameters.
    pub fn define_type_params(
        &mut self,
        _loc: &Loc,
        params: &[TypeParameter],
        report_errors: bool,
    ) {
        for (pos, TypeParameter(name, kind, loc)) in params.iter().enumerate() {
            self.define_type_param(
                loc,
                *name,
                Type::new_param(pos),
                kind.clone(),
                report_errors,
            )
        }
    }

    /// Defines a local in the most inner scope. This produces an error
    /// if the name already exists. The operation option is used for names
    /// which represent special operations.
    pub fn define_local(
        &mut self,
        loc: &Loc,
        name: Symbol,
        type_: Type,
        operation: Option<Operation>,
        temp_index: Option<usize>,
    ) {
        self.internal_define_local(loc, name, type_, operation, temp_index)
    }

    /// Defines a let local.
    pub fn define_let_local(&mut self, loc: &Loc, name: Symbol, type_: Type) {
        self.internal_define_local(loc, name, type_, None, None)
    }

    /// Defines all locals bound by pattern.
    pub fn define_locals_of_pat(&mut self, pat: &Pattern) {
        for (id, name) in pat.vars() {
            let var_ty = self.get_node_type(id);
            let var_loc = self.get_node_loc(id);
            self.define_let_local(&var_loc, name, var_ty);
        }
    }

    fn internal_define_local(
        &mut self,
        loc: &Loc,
        name: Symbol,
        type_: Type,
        operation: Option<Operation>,
        temp_index: Option<usize>,
    ) {
        // Impose constraints for the local's type
        for ctr in Constraint::for_local() {
            self.add_constraint_and_report(
                loc,
                &ErrorMessageContext::General,
                &type_,
                Variance::NoVariance,
                ctr,
                Some(ConstraintContext::default().for_local(name)),
            )
        }
        // Add declaration
        let entry = LocalVarEntry {
            loc: loc.clone(),
            type_,
            operation,
            temp_index,
        };
        if let Some(old) = self
            .local_table
            .front_mut()
            .expect("symbol table empty")
            .insert(name, entry)
        {
            let display = name.display(self.symbol_pool()).to_string();
            self.error_with_labels(
                loc,
                &format!("duplicate declaration of `{}`", display),
                vec![(
                    old.loc.clone(),
                    format!("previous declaration of `{}`", display),
                )],
            );
            // Put the old entry back
            self.local_table.front_mut().unwrap().insert(name, old);
        }
    }

    /// Lookup a local in this translator.
    pub fn lookup_local(&mut self, name: Symbol, in_old: bool) -> Option<&LocalVarEntry> {
        let mut depth = self.local_table.len();
        for scope in &self.local_table {
            if let Some(entry) = scope.get(&name) {
                if depth <= self.outer_context_scopes {
                    // Account for access if this belongs to one of the outer scopes
                    // considered context (i.e. not declared in this expression).
                    self.accessed_locals.insert((name, in_old));
                }
                return Some(entry);
            }
            depth -= 1;
        }
        None
    }

    pub fn lookup_struct_entry(&self, name: &QualifiedSymbol) -> &StructEntry {
        self.parent.parent.lookup_struct_entry_by_name(name)
    }

    /// Analyzes the sequence of type parameters as they are provided via the source AST and enters
    /// them into the environment. Returns a vector for representing them in the target AST.
    pub fn analyze_and_add_type_params<'a, I>(&mut self, type_params: I) -> Vec<TypeParameter>
    where
        I: IntoIterator<Item = (&'a Name, &'a EA::AbilitySet, bool)>,
    {
        type_params
            .into_iter()
            .enumerate()
            .map(|(i, (n, a, is_phantom))| {
                let ty = Type::new_param(i);
                let sym = self.symbol_pool().make(n.value.as_str());
                let abilities = self.parent.translate_abilities(a);
                let loc = self.to_loc(&n.loc);
                let kind = if is_phantom {
                    TypeParameterKind::new_phantom(abilities)
                } else {
                    TypeParameterKind::new(abilities)
                };
                self.define_type_param(&loc, sym, ty, kind, true /*report_errors*/);
                TypeParameter(
                    sym,
                    if is_phantom {
                        TypeParameterKind::new_phantom(abilities)
                    } else {
                        TypeParameterKind::new(abilities)
                    },
                    loc,
                )
            })
            .collect_vec()
    }

    /// Analyzes the sequence of function parameters as they are provided via the source AST and
    /// enters them into the environment. Returns a vector for representing them in the target AST.
    pub fn analyze_and_add_params(
        &mut self,
        params: &[(PA::Var, EA::Type)],
        for_move_fun: bool,
    ) -> Vec<Parameter> {
        params
            .iter()
            .enumerate()
            .map(|(idx, (v, ty))| {
                let ty = self.translate_type(ty);
                let var_str = v.0.value.as_str();
                let sym = self.symbol_pool().make(var_str);
                let loc = self.to_loc(&v.loc());

                if var_str != "_" {
                    self.define_local(
                        &loc,
                        sym,
                        ty.clone(),
                        None,
                        // If this is for a proper Move function (not spec function), add the
                        // index so we can resolve this to a `Temporary` expression instead of
                        // a `LocalVar`.
                        if for_move_fun { Some(idx) } else { None },
                    );
                }
                Parameter(sym, ty, loc)
            })
            .collect_vec()
    }

    /// Displays a call target for error messages.
    fn display_call_target(&mut self, module: &Option<ModuleName>, name: Symbol) -> String {
        if let Some(m) = module {
            if m != &self.parent.parent.builtin_module() {
                // Only print the module name if it is not the pseudo builtin module.
                return format!(
                    "{}",
                    QualifiedSymbol {
                        module_name: m.clone(),
                        symbol: name,
                    }
                    .display(self.env())
                );
            }
        }
        format!("{}", name.display(self.symbol_pool()))
    }

    /// Displays a call target candidate for error messages.
    fn display_call_cand(
        &mut self,
        module: &Option<ModuleName>,
        name: Symbol,
        entry: &AnyFunEntry,
    ) -> String {
        let target = self.display_call_target(module, name);
        let mut type_display_context = self.type_display_context();
        let (type_params, params, result_type) = entry.get_signature();
        let type_param_names = type_params.iter().map(|p| p.0).collect_vec();
        let type_param_str = if type_param_names.is_empty() {
            "".to_string()
        } else {
            format!(
                "<{}>",
                type_param_names
                    .iter()
                    .map(|s| s.display(type_display_context.env.symbol_pool()))
                    .join(",")
            )
        };
        type_display_context.type_param_names = Some(type_param_names.clone());
        format!(
            "{}{}({}): {}",
            target,
            type_param_str,
            params
                .iter()
                .map(|p| p.1.display(&type_display_context))
                .join(", "),
            result_type.display(&type_display_context)
        )
    }
}

/// # Unification Context

impl UnificationContext for ExpTranslator<'_, '_, '_> {
    fn get_struct_field_decls(
        &self,
        id: &QualifiedId<StructId>,
        field_name: Symbol,
    ) -> (Vec<(Option<Symbol>, Type)>, bool) {
        let result = self.parent.parent.lookup_struct_field_decl(id, field_name);
        if result.0.is_empty() {
            if let Some(ty) = self.lookup_ghost_field_decl(id, field_name) {
                return (vec![(None, ty)], false);
            }
        }
        result
    }

    fn get_function_wrapper_type(&self, id: &QualifiedInstId<StructId>) -> Option<Type> {
        self.parent.parent.get_function_wrapper_type(id)
    }

    fn get_receiver_function(
        &mut self,
        ty: &Type,
        name: Symbol,
    ) -> Option<ReceiverFunctionInstance> {
        if let Some(entry) = self
            .parent
            .parent
            .lookup_receiver_function(ty, name)
            .cloned()
        {
            let type_params = entry.type_params.clone();
            let type_inst = self.fresh_type_vars(type_params.len());
            let arg_types = entry
                .params
                .iter()
                .map(|Parameter(_, ty, _)| ty.instantiate(&type_inst))
                .collect();
            let result_type = entry.result_type.instantiate(&type_inst);
            Some(ReceiverFunctionInstance {
                id: entry.module_id.qualified(entry.fun_id),
                fun_name: name,
                type_params,
                type_inst,
                arg_types,
                result_type,
                is_inline: entry.kind == FunctionKind::Inline,
            })
        } else {
            None
        }
    }

    fn type_display_context(&self) -> TypeDisplayContext<'_> {
        self.type_display_context()
    }
}

/// # Ability Context

impl AbilityContext for ExpTranslator<'_, '_, '_> {
    fn type_param(&self, idx: u16) -> TypeParameter {
        let (name, _, kind, loc) = &self.type_params[idx as usize];
        TypeParameter(*name, kind.clone(), loc.clone())
    }

    fn struct_signature(
        &self,
        qid: QualifiedId<StructId>,
    ) -> (Symbol, Vec<TypeParameter>, AbilitySet) {
        if self.parent.module_id == qid.module_id {
            // This struct is not yet in the environment
            let qn = self.parent.parent.get_struct_name(qid);
            let entry = self.parent.parent.lookup_struct_entry(qid);
            (qn.symbol, entry.type_params.clone(), entry.abilities)
        } else {
            // We can safely look up the struct in the global env
            let struct_env = self.parent.parent.env.get_struct(qid);
            (
                struct_env.get_name(),
                struct_env.get_type_parameters().to_vec(),
                struct_env.get_abilities(),
            )
        }
    }
}

impl AbilityInference for ExpTranslator<'_, '_, '_> {}

/// # Type Translation

impl ExpTranslator<'_, '_, '_> {
    /// Translates a source AST type into a target AST type.
    pub fn translate_type(&mut self, ty: &EA::Type) -> Type {
        use EA::Type_::*;
        let loc = &self.to_loc(&ty.loc);
        match &ty.value {
            Apply(access, args) => {
                if let EA::ModuleAccess_::Name(n) = &access.value {
                    let check_zero_args = |et: &Self, ty: Type| {
                        if args.is_empty() {
                            ty
                        } else {
                            et.error(
                                loc,
                                &ErrorMessageContext::TypeArgument.arity_mismatch(
                                    true,
                                    args.len(),
                                    0,
                                ),
                            );
                            Type::Error
                        }
                    };
                    let sint_gated_check_zero_args = |et: &Self, ty: Type| {
                        if !self
                            .env()
                            .language_version
                            .is_at_least(LANGUAGE_VERSION_FOR_SINT)
                        {
                            et.error(
                                loc,
                                &format!("signed integer types not supported prior to language version {}", LANGUAGE_VERSION_FOR_SINT.to_str()),
                            );
                            Type::Error
                        } else {
                            check_zero_args(et, ty)
                        }
                    };
                    // Attempt to resolve as builtin type.
                    match n.value.as_str() {
                        "bool" => {
                            return check_zero_args(self, Type::new_prim(PrimitiveType::Bool));
                        },
                        "u8" => return check_zero_args(self, Type::new_prim(PrimitiveType::U8)),
                        "u16" => return check_zero_args(self, Type::new_prim(PrimitiveType::U16)),
                        "u32" => return check_zero_args(self, Type::new_prim(PrimitiveType::U32)),
                        "u64" => return check_zero_args(self, Type::new_prim(PrimitiveType::U64)),
                        "u128" => {
                            return check_zero_args(self, Type::new_prim(PrimitiveType::U128));
                        },
                        "u256" => {
                            return check_zero_args(self, Type::new_prim(PrimitiveType::U256));
                        },
                        "i8" => {
                            return sint_gated_check_zero_args(
                                self,
                                Type::new_prim(PrimitiveType::I8),
                            )
                        },
                        "i16" => {
                            return sint_gated_check_zero_args(
                                self,
                                Type::new_prim(PrimitiveType::I16),
                            )
                        },
                        "i32" => {
                            return sint_gated_check_zero_args(
                                self,
                                Type::new_prim(PrimitiveType::I32),
                            )
                        },
                        "i64" => {
                            return sint_gated_check_zero_args(
                                self,
                                Type::new_prim(PrimitiveType::I64),
                            )
                        },
                        "i128" => {
                            return sint_gated_check_zero_args(
                                self,
                                Type::new_prim(PrimitiveType::I128),
                            )
                        },
                        "i256" => {
                            return sint_gated_check_zero_args(
                                self,
                                Type::new_prim(PrimitiveType::I256),
                            )
                        },
                        "num" => return check_zero_args(self, Type::new_prim(PrimitiveType::Num)),
                        "range" => {
                            return check_zero_args(self, Type::new_prim(PrimitiveType::Range));
                        },
                        "address" => {
                            return check_zero_args(self, Type::new_prim(PrimitiveType::Address));
                        },
                        "signer" => {
                            return check_zero_args(self, Type::new_prim(PrimitiveType::Signer));
                        },
                        "vector" => {
                            if args.len() != 1 {
                                self.error(
                                    &self.to_loc(&ty.loc),
                                    &ErrorMessageContext::TypeArgument.arity_mismatch(
                                        true,
                                        args.len(),
                                        1,
                                    ),
                                );
                                return Type::Error;
                            } else {
                                let elem_type = self.translate_type(&args[0]);
                                for ctr in Constraint::for_vector() {
                                    self.add_constraint_and_report(
                                        loc,
                                        &ErrorMessageContext::General,
                                        &elem_type,
                                        Variance::NoVariance,
                                        ctr,
                                        Some(ConstraintContext::default().for_vector_type_param()),
                                    );
                                }
                                return Type::Vector(Box::new(elem_type));
                            }
                        },
                        _ => {},
                    }
                    // Attempt to resolve as a type parameter.
                    let sym = self.symbol_pool().make(n.value.as_str());
                    if let Some(ty) = self.type_params_table.get(&sym).cloned() {
                        return check_zero_args(self, ty);
                    }
                }
                let loc = self.to_loc(&access.loc);
                let (arg_locs, arg_types) = self.translate_types_with_loc(args);
                let sym = self.parent.module_access_to_qualified(access);
                let rty = self.parent.parent.lookup_type(&loc, &sym);
                // Replace type instantiation.
                if let Type::Struct(mid, sid, params) = &rty {
                    if params.len() != arg_types.len() {
                        self.error(
                            &loc,
                            &ErrorMessageContext::TypeArgument.arity_mismatch(
                                true,
                                args.len(),
                                params.len(),
                            ),
                        );
                        Type::Error
                    } else {
                        let entry = self.parent.parent.lookup_struct_entry(mid.qualified(*sid));
                        for (param, (arg_ty, arg_loc)) in entry
                            .type_params
                            .clone()
                            .into_iter()
                            .zip(arg_types.iter().zip(arg_locs.iter()))
                        {
                            self.add_type_param_constraints(
                                arg_loc, arg_ty, true, sym.symbol, &param,
                            )
                            .unwrap_or_else(|err| {
                                self.report_unification_error(
                                    arg_loc,
                                    err,
                                    &ErrorMessageContext::TypeArgument,
                                )
                            })
                        }
                        Type::Struct(*mid, *sid, arg_types)
                    }
                } else if !args.is_empty() {
                    self.error(&loc, "type cannot have type arguments");
                    Type::Error
                } else {
                    rty
                }
            },
            Ref(is_mut, ty) => {
                let inner = self.translate_type(ty);
                if inner.is_reference() {
                    self.error(loc, "reference to a reference is not allowed");
                }
                if inner.is_tuple() {
                    self.error(loc, "reference to a tuple is not allowed");
                }
                Type::Reference(ReferenceKind::from_is_mut(*is_mut), Box::new(inner))
            },
            Fun(args, result, abilities) => {
                let arg_tys = args
                    .iter()
                    .map(|ty| self.translate_function_param_or_return_type(ty))
                    .collect_vec();
                let result_tys = match &result.value {
                    Multiple(tys) => tys
                        .iter()
                        .map(|ty| self.translate_function_param_or_return_type(ty))
                        .collect_vec(),
                    Unit => vec![],
                    _ => {
                        vec![self.translate_function_param_or_return_type(result)]
                    },
                };
                let ability_set = self.parent.translate_abilities(abilities);
                if ability_set.has_key() {
                    self.error(loc, "function types cannot have `key` ability");
                }
                Type::function(Type::tuple(arg_tys), Type::tuple(result_tys), ability_set)
            },
            Unit => Type::Tuple(vec![]),
            Multiple(vst) => {
                let (inner_locs, inner_types) = self.translate_types_with_loc(vst.as_ref());
                for (inner_ty, inner_loc) in inner_types.iter().zip(inner_locs.iter()) {
                    if inner_ty.is_tuple() {
                        self.error(inner_loc, "tuples cannot be nested");
                    }
                }
                Type::Tuple(inner_types)
            },
            UnresolvedError => Type::Error,
        }
    }

    /// Translates a type and impose constraints for function parameters or return.
    fn translate_function_param_or_return_type(&mut self, ty: &EA::Type) -> Type {
        let loc = self.to_loc(&ty.loc);
        let ty = self.translate_type(ty);
        for ctr in Constraint::for_fun_parameter() {
            self.add_constraint_and_report(
                &loc,
                &ErrorMessageContext::General,
                ty.skip_reference(),
                Variance::NoVariance,
                ctr,
                Some(ConstraintContext::default()),
            )
        }
        ty
    }

    /// Translates a type and imposes the type parameter constraint.
    pub fn translate_type_for_param(
        &mut self,
        ty: &EA::Type,
        is_struct: bool,
        name: Symbol,
        param: &TypeParameter,
    ) -> Type {
        let loc = self.to_loc(&ty.loc);
        let ty = self.translate_type(ty);
        self.add_type_param_constraints(&loc, &ty, is_struct, name, param)
            .unwrap_or_else(|err| {
                self.report_unification_error(&loc, err, &ErrorMessageContext::TypeArgument)
            });
        ty
    }

    /// Translates a slice of single types.
    pub fn translate_types(&mut self, tys: &[EA::Type]) -> Vec<Type> {
        tys.iter().map(|t| self.translate_type(t)).collect()
    }

    /// Translates a slice of single types, with locations
    pub fn translate_types_with_loc(&mut self, tys: &[EA::Type]) -> (Vec<Loc>, Vec<Type>) {
        (
            tys.iter().map(|t| self.to_loc(&t.loc)).collect(),
            tys.iter().map(|t| self.translate_type(t)).collect(),
        )
    }

    /// Translates option a slice of single types.
    pub fn translate_types_opt(&mut self, tys_opt: &Option<Vec<EA::Type>>) -> Vec<Type> {
        tys_opt
            .as_deref()
            .map(|tys| self.translate_types(tys))
            .unwrap_or_default()
    }
}

/// # Access Specifier Translation

impl ExpTranslator<'_, '_, '_> {
    pub(crate) fn translate_access_specifiers(
        &mut self,
        specifiers: &Option<Vec<EA::AccessSpecifier>>,
    ) -> Option<Vec<AccessSpecifier>> {
        specifiers.as_ref().map(|v| {
            v.iter()
                .filter_map(|s| self.translate_access_specifier(s))
                .collect()
        })
    }

    fn translate_access_specifier(
        &mut self,
        specifier: &EA::AccessSpecifier,
    ) -> Option<AccessSpecifier> {
        fn is_wildcard(name: &Name) -> bool {
            name.value.as_str() == "*"
        }

        let loc = self.to_loc(&specifier.loc);
        let EA::AccessSpecifier_ {
            kind,
            module_address,
            module_name,
            resource_name,
            type_args,
            address,
        } = &specifier.value;
        match kind {
            EA::AccessSpecifierKind::LegacyAcquires => {
                if type_args.is_some() || address.value != EA::AddressSpecifier_::Empty {
                    self.error(
                        &loc,
                        "only simple resource names can be used with `acquires`",
                    )
                }
            },
        }
        let resource = match (module_address, module_name, resource_name) {
            (None, None, None) => {
                // This stems from a  specifier of the form `acquires *(0x1)`
                ResourceSpecifier::Any
            },
            (Some(address), None, None) => {
                ResourceSpecifier::DeclaredAtAddress(self.translate_address(&loc, address))
            },
            (Some(address), Some(module), None) if is_wildcard(&module.0) => {
                ResourceSpecifier::DeclaredAtAddress(self.translate_address(&loc, address))
            },
            (Some(address), Some(module), Some(resource))
                if is_wildcard(&module.0) && is_wildcard(resource) =>
            {
                ResourceSpecifier::DeclaredAtAddress(self.translate_address(&loc, address))
            },
            (Some(address), Some(module), Some(resource)) if !is_wildcard(&module.0) => {
                let module_name = ModuleName::new(
                    self.translate_address(&loc, address),
                    self.symbol_pool().make(module.0.value.as_str()),
                );
                let module_id = if self.parent.module_name == module_name {
                    self.parent.module_id
                } else if let Some(module_env) = self.env().find_module(&module_name) {
                    module_env.get_id()
                } else {
                    self.error(&loc, &format!("undeclared module `{}`", module));
                    self.parent.module_id
                };
                if is_wildcard(resource) {
                    ResourceSpecifier::DeclaredInModule(module_id)
                } else {
                    let mident = sp(specifier.loc, EA::ModuleIdent_ {
                        address: *address,
                        module: *module,
                    });
                    let maccess = sp(
                        specifier.loc,
                        EA::ModuleAccess_::ModuleAccess(mident, *resource, None),
                    );
                    let sym = self.parent.module_access_to_qualified(&maccess);
                    if let Type::Struct(mid, sid, _) = self.parent.parent.lookup_type(&loc, &sym) {
                        if type_args.is_none() {
                            // If no type args are provided, we assume this is either a non-generic
                            // or a generic type without instantiation, which is a valid wild card.
                            ResourceSpecifier::Resource(mid.qualified_inst(sid, vec![]))
                        } else {
                            // Otherwise construct an expansion type so we can feed it through the standard translation
                            // process.
                            let ety = sp(
                                specifier.loc,
                                EA::Type_::Apply(
                                    maccess,
                                    type_args.as_ref().cloned().unwrap_or_default(),
                                ),
                            );
                            let ty = self.translate_type(&ety);
                            if let Type::Struct(mid, sid, inst) = ty {
                                ResourceSpecifier::Resource(mid.qualified_inst(sid, inst))
                            } else {
                                // errors reported
                                debug_assert!(self.env().has_errors());
                                ResourceSpecifier::Any
                            }
                        }
                    } else {
                        // error reported
                        ResourceSpecifier::Any
                    }
                }
            },
            (Some(_), Some(module), Some(resource))
                if is_wildcard(&module.0) && !is_wildcard(resource) =>
            {
                self.error(
                    &loc,
                    "invalid access specifier: a wildcard \
                cannot be followed by a non-wildcard name component",
                );
                ResourceSpecifier::Any
            },
            _ => {
                self.error(&loc, "invalid access specifier");
                ResourceSpecifier::Any
            },
        };
        let address = self.translate_address_specifier(address)?;
        let kind = match kind {
            EA::AccessSpecifierKind::LegacyAcquires => AccessSpecifierKind::LegacyAcquires,
        };
        Some(AccessSpecifier {
            loc: loc.clone(),
            kind,
            resource: (loc, resource),
            address,
        })
    }

    fn translate_address_specifier(
        &mut self,
        specifier: &EA::AddressSpecifier,
    ) -> Option<(Loc, AddressSpecifier)> {
        let loc = self.to_loc(&specifier.loc);
        let res = match &specifier.value {
            EA::AddressSpecifier_::Empty => (loc, AddressSpecifier::Any),
            EA::AddressSpecifier_::Any => (loc, AddressSpecifier::Any),
            EA::AddressSpecifier_::Literal(addr) => (
                loc,
                AddressSpecifier::Address(Address::Numerical(addr.into_inner())),
            ),
            EA::AddressSpecifier_::Name(name) => {
                // Construct an expansion name exp for regular type check
                let maccess = sp(name.loc, EA::ModuleAccess_::Name(*name));
                self.translate_name(
                    &self.to_loc(&maccess.loc),
                    &maccess,
                    &None,
                    &Type::new_prim(PrimitiveType::Address),
                    &ErrorMessageContext::General,
                );
                (
                    loc,
                    AddressSpecifier::Parameter(self.symbol_pool().make(name.value.as_str())),
                )
            },
            EA::AddressSpecifier_::Call(maccess, type_args, name) => {
                // Construct an expansion function call for regular type check
                let name_exp = sp(
                    name.loc,
                    EA::Exp_::Name(sp(name.loc, EA::ModuleAccess_::Name(*name)), None),
                );
                if let ExpData::Call(id, Operation::MoveFunction(mid, fid), _) = self
                    .translate_fun_call(
                        &Type::new_prim(PrimitiveType::Address),
                        &loc,
                        CallKind::Regular,
                        maccess,
                        type_args,
                        &[&name_exp],
                        &ErrorMessageContext::Argument,
                    )
                {
                    let inst = self.env().get_node_instantiation(id);
                    (
                        loc,
                        AddressSpecifier::Call(
                            mid.qualified_inst(fid, inst),
                            self.symbol_pool().make(name.value.as_str()),
                        ),
                    )
                } else {
                    // Error reported
                    debug_assert!(self.env().has_errors());
                    (loc, AddressSpecifier::Any)
                }
            },
        };
        Some(res)
    }

    fn translate_address(&mut self, loc: &Loc, addr: &EA::Address) -> Address {
        let x = self.parent.parent.resolve_address(loc, addr);
        Address::Numerical(x.into_inner())
    }
}

/// # Expression Translation

impl ExpTranslator<'_, '_, '_> {
    /// Translates an expression representing a modify target
    pub fn translate_modify_target(&mut self, exp: &EA::Exp) -> ExpData {
        let loc = self.to_loc(&exp.loc);
        let (_, exp) = self.translate_exp_free(exp);
        match &exp {
            ExpData::Call(_, Operation::Global(_), _) => exp,
            _ => {
                self.error(&loc, "global resource access expected");
                self.new_error_exp()
            },
        }
    }

    /// Require that implementation language features are allowed.
    fn require_impl_language(&mut self, loc: &Loc) {
        if self.mode != ExpTranslationMode::Impl {
            self.error(loc, "expression construct not supported in specifications")
        }
    }

    /// Translates an expression, with given expected type, which might be a type variable.
    pub fn translate_exp(&mut self, exp: &EA::Exp, expected_type: &Type) -> ExpData {
        self.translate_exp_in_context(exp, expected_type, &ErrorMessageContext::General)
    }

    /// Translates LambdaCaptureKind
    pub fn translate_lambda_capture_kind(kind: PA::LambdaCaptureKind) -> LambdaCaptureKind {
        match kind {
            PA::LambdaCaptureKind::Default => LambdaCaptureKind::Default,
            PA::LambdaCaptureKind::Copy => LambdaCaptureKind::Copy,
            PA::LambdaCaptureKind::Move => LambdaCaptureKind::Move,
        }
    }

    /// Translates an expression in a specific error message context.
    pub fn translate_exp_in_context(
        &mut self,
        exp: &EA::Exp,
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        let loc = self.to_loc(&exp.loc);
        let make_value = |et: &mut ExpTranslator, val: Value, ty: Type| {
            let _rty = et.check_type(&loc, &ty, expected_type, context);
            let id = et.new_node_id_with_type_loc(&ty, &loc);
            ExpData::Value(id, val)
        };
        match &exp.value {
            EA::Exp_::Value(v) => {
                if let Some((v, ty)) = self.translate_value(v, expected_type, context) {
                    make_value(self, v, ty)
                } else {
                    self.new_error_exp()
                }
            },
            EA::Exp_::Name(maccess, type_params) => self.translate_name(
                &self.to_loc(&maccess.loc),
                maccess,
                type_params,
                expected_type,
                context,
            ),
            EA::Exp_::Move(var) | EA::Exp_::Copy(var) => {
                let fake_access = sp(var.loc(), EA::ModuleAccess_::Name(var.0));
                let name_exp = self
                    .translate_name(
                        &self.to_loc(&fake_access.loc),
                        &fake_access,
                        &None,
                        expected_type,
                        context,
                    )
                    .into_exp();
                let id = self.new_node_id_with_type_loc(expected_type, &loc);
                ExpData::Call(
                    id,
                    if matches!(&exp.value, EA::Exp_::Copy(_)) {
                        Operation::Copy
                    } else {
                        Operation::Move
                    },
                    vec![name_exp],
                )
            },
            EA::Exp_::Vector(loc, ty_opt, exps) => {
                let loc = self.to_loc(loc);
                let (elem_ty, elem_loc, constr_ctx) = if let Some(tys) = ty_opt {
                    if tys.len() != 1 {
                        self.error(
                            &loc,
                            &ErrorMessageContext::TypeArgument.arity_mismatch(true, tys.len(), 1),
                        );
                        (Type::Error, loc.clone(), ConstraintContext::default())
                    } else {
                        (
                            self.translate_type(&tys[0]),
                            self.env().to_loc(&tys[0].loc),
                            ConstraintContext::default(),
                        )
                    }
                } else {
                    (
                        self.fresh_type_var(),
                        loc.clone(),
                        ConstraintContext::inferred(),
                    )
                };
                // Impose vector constraints on element type.
                for ctr in Constraint::for_vector() {
                    self.add_constraint_and_report(
                        &elem_loc,
                        &ErrorMessageContext::TypeArgument,
                        &elem_ty,
                        Variance::NoVariance,
                        ctr,
                        Some(constr_ctx.clone().for_vector_type_param()),
                    )
                }
                let result_ty = self.check_type(
                    &loc,
                    &Type::Vector(Box::new(elem_ty.clone())),
                    expected_type,
                    context,
                );
                let mut elems = vec![];
                if !exps.value.is_empty() {
                    if self.subs.is_free_var(&elem_ty) {
                        // Translate expressions as free and join types
                        let (mut joined_ty, elem) = self.translate_exp_free(&exps.value[0]);
                        elems.push(elem.into_exp());
                        for exp in &exps.value[1..] {
                            let (ty, elem) = self.translate_exp_free(exp);
                            elems.push(elem.into_exp());
                            joined_ty =
                                self.join_type(&self.to_loc(&exp.loc), &ty, &joined_ty, context);
                        }
                        self.check_type(&loc, &joined_ty, &elem_ty, &ErrorMessageContext::General);
                    } else {
                        // Check each element against elem_ty
                        for exp in &exps.value {
                            let elem = self.translate_exp(exp, &elem_ty);
                            elems.push(elem.into_exp())
                        }
                    }
                }
                let id = self.new_node_id_with_type_loc(&result_ty, &loc);
                self.set_node_instantiation(id, vec![elem_ty.clone()]);
                ExpData::Call(id, Operation::Vector, elems)
            },
            EA::Exp_::Call(maccess, kind, type_params, args) => {
                if *kind == CallKind::Macro {
                    self.translate_macro_call(maccess, type_params, args, expected_type, context)
                } else {
                    // Need to make a &[&Exp] out of args.
                    let args = args.value.iter().collect_vec();
                    self.translate_fun_call(
                        expected_type,
                        &loc,
                        *kind,
                        maccess,
                        type_params,
                        &args,
                        context,
                    )
                }
            },
            EA::Exp_::ExpCall(efexp, args) => {
                let args_ref: Vec<_> = args.value.iter().collect();
                let (arg_types, args) = self.translate_exp_list(&args_ref);
                let (fun_t, fexp) = self.translate_exp_free(efexp);
                self.add_constraint_and_report(
                    &loc,
                    context,
                    &fun_t,
                    self.type_variance(),
                    Constraint::SomeFunctionValue(Type::tuple(arg_types), expected_type.clone()),
                    None,
                );
                let id = self.new_node_id_with_type_loc(expected_type, &loc);
                ExpData::Invoke(id, fexp.into_exp(), args)
            },
            EA::Exp_::Pack(maccess, generics, fields) => self
                .translate_pack(
                    &loc,
                    maccess,
                    generics,
                    Some(fields),
                    expected_type,
                    context,
                    false,
                )
                .unwrap_or_else(|| self.new_error_exp()),
            EA::Exp_::IfElse(cond, then, else_) => {
                let try_freeze_if_else = |et: &mut ExpTranslator,
                                          expected_ty: &Type,
                                          then: ExpData,
                                          ty1: Type,
                                          else_: ExpData,
                                          ty2: Type| {
                    let then_exp = et.try_freeze(expected_ty, &ty1, then.into_exp());
                    let else_exp = et.try_freeze(expected_ty, &ty2, else_.into_exp());
                    (then_exp, else_exp)
                };
                let (rty, then, else_): (Type, ExpData, ExpData) =
                    if self.subs.is_free_var(expected_type) {
                        // Check both branches independently and join their types
                        let (ty1, then) = self.translate_exp_free(then);
                        let (ty2, else_) = self.translate_exp_free(else_);
                        let jt = self.join_type(&loc, &ty1, &ty2, context);
                        let (then_exp, else_exp) =
                            try_freeze_if_else(self, &jt, then, ty1, else_, ty2);
                        (
                            self.check_type(&loc, &jt, expected_type, context),
                            then_exp.into(),
                            else_exp.into(),
                        )
                    } else {
                        // Check branches against expected type
                        let then = self.translate_exp_in_context(then, expected_type, context);
                        let else_ = self.translate_exp_in_context(else_, expected_type, context);
                        let ty1 = self.get_node_type(then.node_id());
                        let ty2 = self.get_node_type(else_.node_id());
                        let (then_exp, else_exp) =
                            try_freeze_if_else(self, expected_type, then, ty1, else_, ty2);
                        (expected_type.clone(), then_exp.into(), else_exp.into())
                    };
                let cond = self.translate_exp(cond, &Type::new_prim(PrimitiveType::Bool));
                let id = self.new_node_id_with_type_loc(&rty, &loc);
                ExpData::IfElse(id, cond.into_exp(), then.into_exp(), else_.into_exp())
            },
            EA::Exp_::Match(discriminator, arms) => {
                self.translate_match(loc, context, expected_type, discriminator, arms)
            },
            EA::Exp_::While(label, cond, body) => {
                let cond = self.translate_exp(cond, &Type::new_prim(PrimitiveType::Bool));
                let body_type = self.check_type(&loc, &Type::unit(), expected_type, context);
                self.push_loop_label(label);
                let body = self.translate_exp(body, &body_type);
                self.pop_loop_label();
                let id = self.new_node_id_with_type_loc(&body_type, &loc);
                ExpData::Loop(
                    id,
                    ExpData::IfElse(
                        id,
                        cond.into_exp(),
                        body.into_exp(),
                        ExpData::LoopCont(id, 0, false).into_exp(),
                    )
                    .into_exp(),
                )
            },
            EA::Exp_::For(iter, lb, ub, body, spec_opt) => self.translate_for_loop(
                &loc,
                iter,
                lb,
                ub,
                body,
                spec_opt.as_deref(),
                expected_type,
                context,
            ),
            EA::Exp_::Loop(label, body) => {
                self.push_loop_label(label);
                let body = self.translate_exp(body, &Type::unit());
                self.pop_loop_label();
                // See the Move book for below treatment: if the loop has no exit, the type
                // is arbitrary, otherwise `()`.
                let loop_type = if body.branches_to(0..usize::MAX) {
                    self.check_type(&loc, &Type::unit(), expected_type, context)
                } else {
                    expected_type.clone()
                };
                let id = self.new_node_id_with_type_loc(&loop_type, &loc);
                ExpData::Loop(id, body.into_exp())
            },
            EA::Exp_::Break(label) => {
                let nest = self.find_loop_nest(label);
                // Type of `break` is arbitrary
                let id = self.new_node_id_with_type_loc(expected_type, &loc);
                ExpData::LoopCont(id, nest, false)
            },
            EA::Exp_::Continue(label) => {
                let nest = self.find_loop_nest(label);
                // Type of `continue` is arbitrary
                let id = self.new_node_id_with_type_loc(expected_type, &loc);
                ExpData::LoopCont(id, nest, true)
            },
            EA::Exp_::Block(seq) => self.translate_seq(&loc, seq, expected_type, context),
            EA::Exp_::Lambda(bindings, exp, capture_kind, spec_opt) => self.translate_lambda(
                &loc,
                bindings,
                exp,
                expected_type,
                context,
                Self::translate_lambda_capture_kind(*capture_kind),
                spec_opt.as_deref(),
            ),
            EA::Exp_::Quant(kind, ranges, triggers, weight, condition, body) => self
                .translate_quant(
                    &loc,
                    *kind,
                    ranges,
                    triggers,
                    *weight,
                    condition,
                    body,
                    expected_type,
                    context,
                ),
            EA::Exp_::BinopExp(l, op, r) => {
                let args = vec![l.as_ref(), r.as_ref()];
                let QualifiedSymbol {
                    module_name,
                    symbol,
                } = self.parent.parent.bin_op_symbol(&op.value);
                self.translate_call(
                    &loc,
                    &self.to_loc(&op.loc),
                    CallKind::Regular,
                    &Some(module_name),
                    symbol,
                    &None,
                    &args,
                    expected_type,
                    context,
                )
            },
            EA::Exp_::UnaryExp(op, exp) => {
                let args = vec![exp.as_ref()];
                let QualifiedSymbol {
                    module_name,
                    symbol,
                } = self.parent.parent.unary_op_symbol(&op.value);
                self.translate_call(
                    &loc,
                    &self.to_loc(&op.loc),
                    CallKind::Regular,
                    &Some(module_name),
                    symbol,
                    &None,
                    &args,
                    expected_type,
                    context,
                )
            },
            EA::Exp_::ExpDotted(dotted) => {
                self.translate_dotted(dotted, expected_type, false, context)
            },
            EA::Exp_::Index(target, index) => {
                self.translate_index(&loc, target, index, expected_type, context)
            },
            EA::Exp_::ExpList(ea_exps) => {
                let mut exps = vec![];
                let mut exp_tys = vec![];
                let expected_tys_opt = if let Type::Tuple(expected_tys) = expected_type {
                    Some(expected_tys)
                } else {
                    None
                };
                for (i, exp) in ea_exps.iter().enumerate() {
                    let (ty, exp) = self.translate_exp_free(exp);
                    if ty.is_tuple() {
                        self.error(
                            &self.env().get_node_loc(exp.node_id()),
                            "Expected a single type, but found a tuple type",
                        );
                    }
                    // Insert freeze for each expression in the exp list
                    let target_exp = if self.insert_freeze
                        && let Some(expected_tys) = expected_tys_opt
                    {
                        let expected_ty_opt = expected_tys.get(i);
                        if let Some(expected_ty) = expected_ty_opt {
                            self.try_freeze(expected_ty, &ty, exp.into())
                        } else {
                            exp.into()
                        }
                    } else {
                        exp.into()
                    };
                    exps.push(target_exp);
                    exp_tys.push(ty)
                }
                self.check_type(&loc, &Type::tuple(exp_tys), expected_type, context);
                let id = self.new_node_id_with_type_loc(expected_type, &loc);
                ExpData::Call(id, Operation::Tuple, exps)
            },
            EA::Exp_::Unit { trailing: _ } => {
                let ty = self.check_type(&loc, &Type::unit(), expected_type, context);
                let id = self.new_node_id_with_type_loc(&ty, &loc);
                ExpData::Call(id, Operation::Tuple, vec![])
            },
            EA::Exp_::Return(exp) => {
                self.require_impl_language(&loc);
                let return_type = if self.lambda_result_type_stack.is_empty() {
                    // Use the function's result type as we are not in a lambda.
                    if let Some(ty) = &self.result_type {
                        ty.clone()
                    } else {
                        Type::unit()
                    }
                } else {
                    // Use the nearest enclosing lambda's result type.
                    self.lambda_result_type_stack
                        .last()
                        .expect("stack is not empty")
                        .clone()
                };
                let exp =
                    self.translate_exp_in_context(exp, &return_type, &ErrorMessageContext::Return);
                let id = self.new_node_id_with_type_loc(expected_type, &loc);
                ExpData::Return(id, exp.into_exp())
            },
            EA::Exp_::Assign(lhs, rhs) => {
                self.require_impl_language(&loc);
                let (rhs_ty, rhs) = self.translate_exp_free(rhs);
                let lhs = self.translate_lvalue_list(
                    lhs,
                    &rhs_ty,
                    WideningOrder::RightToLeft,
                    true,  /*match_locals*/
                    false, /*allow_wildcard_for_tuple*/
                    &ErrorMessageContext::Assignment,
                );
                self.check_duplicate_assign(&lhs);
                // The type of the assign is Unit
                let result_ty = self.check_type(&loc, &Type::unit(), expected_type, context);
                let id = self.new_node_id_with_type_loc(&result_ty, &loc);
                let lhs_ty = self.env().get_node_type(lhs.node_id());
                let rhs_ty = self
                    .subs
                    .specialize(&self.env().get_node_type(rhs.node_id()));
                let rhs = rhs.into_exp();
                // Insert freeze for rhs of the assignment
                let rhs = if lhs_ty.is_tuple()
                    && rhs_ty.is_tuple()
                    && matches!(rhs.as_ref(), ExpData::Call(_, Operation::Tuple, _))
                {
                    if let (Pattern::Tuple(_, lhs_pats), Type::Tuple(rhs_tys)) = (&lhs, &rhs_ty) {
                        let lhs_tys = lhs_pats
                            .iter()
                            .map(|pat| self.get_node_type(pat.node_id()))
                            .collect_vec();
                        self.freeze_tuple_exp(&lhs_tys, rhs_tys, rhs, &loc)
                    } else {
                        self.try_freeze(&lhs_ty, &rhs_ty, rhs)
                    }
                } else {
                    self.try_freeze(&lhs_ty, &rhs_ty, rhs)
                };
                ExpData::Assign(id, lhs, rhs)
            },
            EA::Exp_::Mutate(lhs, rhs) => {
                let (rhs_ty, rhs) = self.translate_exp_free(rhs);
                // Do not freeze when translating the lhs of a mutate operation
                self.insert_freeze = false;
                let (lhs_ty, lhs) = if let EA::Exp_::Index(target, index) = &lhs.value {
                    let result_ty =
                        Type::Reference(ReferenceKind::Mutable, Box::new(rhs_ty.clone()));
                    if let Some(call) = self.try_resource_or_vector_index(
                        &loc, target, index, context, &result_ty, true,
                    ) {
                        (result_ty, call)
                    } else {
                        self.translate_exp_free(lhs)
                    }
                } else {
                    self.translate_exp_free(lhs)
                };
                self.insert_freeze = true;
                self.check_type(
                    &self.get_node_loc(lhs.node_id()),
                    &Type::Reference(ReferenceKind::Mutable, Box::new(rhs_ty)),
                    &lhs_ty,
                    &ErrorMessageContext::Assignment,
                );
                let result_ty = self.check_type(&loc, &Type::unit(), expected_type, context);
                let id = self.new_node_id_with_type_loc(&result_ty, &loc);
                ExpData::Mutate(id, lhs.into_exp(), rhs.into_exp())
            },
            EA::Exp_::FieldMutate(lhs, rhs) => {
                let (ty, rhs) = self.translate_exp_free(rhs);
                // Do not freeze when translating the lhs of a mutate operation
                self.insert_freeze = false;
                let lhs = self.translate_dotted(lhs, &ty, true, &ErrorMessageContext::Assignment);
                self.insert_freeze = true;
                let result_ty = self.check_type(&loc, &Type::unit(), expected_type, context);
                let id = self.new_node_id_with_type_loc(&result_ty, &loc);
                ExpData::Mutate(id, lhs.into_exp(), rhs.into_exp())
            },
            EA::Exp_::Dereference(exp) => {
                self.require_impl_language(&loc);
                let var = self.fresh_type_var_constr(
                    loc.clone(),
                    WideningOrder::LeftToRight,
                    Constraint::SomeReference(expected_type.clone()),
                );
                let target_exp = self.translate_exp(exp, &var);
                let id = self.new_node_id_with_type_loc(expected_type, &loc);
                ExpData::Call(id, Operation::Deref, vec![target_exp.into_exp()])
            },
            EA::Exp_::Borrow(mutable, exp) => {
                // Behavioral predicate arguments accept `&mut x.foo` selector
                // borrows even in spec mode — the model spec rewriter / Boogie
                // translator interpret them as field-path expressions.
                if !self.in_behavior_pred_arg {
                    self.require_impl_language(&loc);
                }
                let ref_kind = ReferenceKind::from_is_mut(*mutable);
                let target_ty = self.fresh_type_var();
                let ty = Type::Reference(ref_kind, Box::new(target_ty.clone()));
                let result_ty = self.check_type(&loc, &ty, expected_type, context);
                if let EA::Exp_::Index(target, index) = &exp.value {
                    if let Some(call) = self.try_resource_or_vector_index(
                        &loc, target, index, context, &result_ty, *mutable,
                    ) {
                        return call;
                    }
                }
                let target_exp = if let EA::Exp_::ExpDotted(exp) = &exp.value {
                    self.translate_dotted(exp, &target_ty, *mutable, context)
                } else {
                    self.translate_exp(exp, &target_ty)
                };
                let specialized_target_ty = self.subs.specialize(&target_ty);
                if specialized_target_ty.is_reference() {
                    self.error(&loc, "cannot borrow from a reference")
                }
                if specialized_target_ty.is_tuple() {
                    self.error(&loc, "cannot borrow a tuple")
                }
                let id = self.new_node_id_with_type_loc(&result_ty, &loc);
                let target_exp =
                    ExpData::Call(id, Operation::Borrow(ref_kind), vec![target_exp.into_exp()])
                        .into();
                // Insert freeze for &mut when the expected type is &
                let target_exp = if self.insert_freeze {
                    self.try_freeze(expected_type, &ty, target_exp)
                } else {
                    target_exp
                };
                target_exp.into()
            },
            EA::Exp_::Cast(exp, typ) => {
                let ty = self.translate_type(typ);
                let ty = self.check_type(&loc, &ty, expected_type, context);
                let (exp_ty, exp) = self.translate_exp_free(exp);
                if !ty.is_number() {
                    self.error(&loc, "cast target type must be a number");
                    return self.new_error_exp();
                } else {
                    self.add_constraint_and_report(
                        &loc,
                        &ErrorMessageContext::General,
                        &exp_ty,
                        self.type_variance(),
                        Constraint::SomeNumber(
                            PrimitiveType::all_int_types()
                                .into_iter()
                                .chain([PrimitiveType::Num])
                                .collect(),
                        ),
                        Some(ConstraintContext::default()),
                    )
                }
                ExpData::Call(
                    self.new_node_id_with_type_loc(&ty, &loc),
                    Operation::Cast,
                    vec![exp.into_exp()],
                )
            },
            EA::Exp_::Test(exp, tys) => self.translate_test(&loc, exp, tys, expected_type, context),
            EA::Exp_::Annotate(exp, typ) => {
                let ty = self.translate_type(typ);
                let exp =
                    self.translate_exp_in_context(exp, &ty, &ErrorMessageContext::TypeAnnotation);
                self.check_type(&loc, &ty, expected_type, context);
                exp
            },
            EA::Exp_::Abort(exp) => {
                if let Some((abort_kind, args)) = self.translate_abort(context, exp) {
                    ExpData::Call(
                        self.new_node_id_with_type_loc(expected_type, &loc),
                        Operation::Abort(abort_kind),
                        args,
                    )
                } else {
                    self.new_error_exp()
                }
            },
            EA::Exp_::Spec(spec_id, ..) => {
                let rt = self.check_type(&loc, &Type::unit(), expected_type, context);
                let id = self.new_node_id_with_type_loc(&rt, &loc);
                if self.mode == ExpTranslationMode::Impl {
                    // Remember information about this spec block for deferred checking.
                    self.placeholder_map
                        .insert(id, ExpPlaceholder::SpecBlockInfo {
                            spec_id: *spec_id,
                            locals: self.get_locals(),
                        });
                }
                ExpData::Call(id, Operation::NoOp, vec![])
            },
            EA::Exp_::Behavior(kind, target, sp!(_, args)) => {
                self.translate_behavior_predicate(&loc, *kind, target, args, expected_type, context)
            },
            EA::Exp_::StateLabeled(pre_label, inner, post_label) => {
                let inner_exp = self.translate_exp(inner, expected_type);
                // Translate labels
                let pre = pre_label.as_ref().map(|l| self.translate_state_label(l));
                let post = post_label.as_ref().map(|l| self.translate_state_label(l));
                let range = MemoryRange { pre, post };
                // Propagate labels to leaf operations (Behavior, SpecFunction, Global, Exists)
                self.propagate_state_labels(inner_exp.into_exp(), &range)
                    .into()
            },
            EA::Exp_::UnresolvedError => {
                // Error reported
                self.new_error_exp()
            },
        }
    }

    /// Returns whether `body` contains a `continue` targeting the enclosing
    /// for-loop (rather than a loop nested within the body). `loop_depth` counts
    /// the loops between a position and the for-loop, so a for-targeting
    /// continuation is one whose nesting equals the current depth.
    fn for_body_has_continue(body: &Exp) -> bool {
        // Read-only scan: track the loop nesting between the current position and
        // the for-loop (incremented on entering a nested loop, decremented on
        // leaving it). A `continue` targets the for-loop when its nesting equals
        // that depth. Stop at the first match.
        let mut depth: usize = 0;
        let mut found = false;
        body.as_ref().visit_pre_post(&mut |post, e| match e {
            ExpData::Loop(..) => {
                if post {
                    depth -= 1;
                } else {
                    depth += 1;
                }
                true
            },
            ExpData::LoopCont(_, nest, true) if !post && *nest == depth => {
                found = true;
                false // for-targeting `continue` found; stop early
            },
            _ => true,
        });
        found
    }

    /// Rewrites a for-loop body so it can be wrapped in an inner single-pass loop.
    /// For continuations targeting the for-loop, a `continue` becomes a `break` of
    /// the inner loop and a `break` becomes a `break` of the outer loop; those
    /// targeting loops enclosing the for-loop are shifted out by one for the extra
    /// loop level, and those targeting loops nested in the body are left unchanged.
    fn rewrite_for_loop_continuations(body: Exp) -> Exp {
        struct Rewriter {
            loop_depth: usize,
        }
        impl ExpRewriterFunctions for Rewriter {
            fn rewrite_exp(&mut self, exp: Exp) -> Exp {
                match exp.as_ref() {
                    ExpData::LoopCont(id, nest, is_continue) => {
                        match (*nest).cmp(&self.loop_depth) {
                            std::cmp::Ordering::Less => exp,
                            std::cmp::Ordering::Equal => {
                                let nest = if *is_continue {
                                    self.loop_depth
                                } else {
                                    self.loop_depth + 1
                                };
                                ExpData::LoopCont(*id, nest, false).into_exp()
                            },
                            std::cmp::Ordering::Greater => {
                                ExpData::LoopCont(*id, nest + 1, *is_continue).into_exp()
                            },
                        }
                    },
                    ExpData::Loop(..) => {
                        self.loop_depth += 1;
                        let result = self.rewrite_exp_descent(exp);
                        self.loop_depth -= 1;
                        result
                    },
                    _ => self.rewrite_exp_descent(exp),
                }
            }
        }
        Rewriter { loop_depth: 0 }.rewrite_exp(body)
    }

    /// Translates a `for` loop. The loop
    /// ```move
    /// for (i in lb..ub spec { invariant I; }) body
    /// ```
    /// is lowered into the following primitive loop, with `$lb` and `$ub`
    /// compiler-generated locals which cannot be referenced from source:
    /// ```move
    /// let $lb = lb;
    /// let $ub = ub;
    /// let i = $lb;
    /// loop {
    ///     if ({spec { invariant I; }; i < $ub}) {
    ///         body;
    ///         i = i + 1;
    ///     } else break
    /// }
    /// ```
    /// The iterator is bound once before the loop, so the invariants (in the
    /// condition) are the first thing in the loop header, as the prover requires,
    /// and they are checked in the classical form: at the loop head `i` is the
    /// next value to be processed. The bounds are evaluated once, in source order,
    /// and outside the scope of the iterator.
    ///
    /// A `continue` would jump to the loop head, skipping the trailing increment.
    /// If (and only if) the body has a `continue` targeting this loop, the body is
    /// wrapped in an inner single-pass loop so a `continue` becomes a `break` of
    /// the inner loop, falling through to `i = i + 1`:
    /// ```move
    ///     if ({spec { invariant I; }; i < $ub}) {
    ///         loop { body; break };   // `continue` -> break inner; `break` -> break outer
    ///         i = i + 1;
    ///     } else break
    /// ```
    /// Placing the increment after the inner loop (outside the body) keeps it
    /// correct even when a `continue` sits inside a scope that shadows `i`.
    fn translate_for_loop(
        &mut self,
        loc: &Loc,
        iter: &PA::Var,
        lb: &EA::Exp,
        ub: &EA::Exp,
        body: &EA::Exp,
        spec_opt: Option<&EA::Exp>,
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        // A `for` expression has unit type.
        let for_type = self.check_type(loc, &Type::unit(), expected_type, context);
        let unit_ty = Type::unit();
        let bool_ty = Type::new_prim(PrimitiveType::Bool);

        // The iterator has an integer type, unified from both bounds.
        let iter_ty = self.fresh_type_var_constr(
            loc.clone(),
            WideningOrder::RightToLeft,
            Constraint::SomeNumber(PrimitiveType::all_int_types().into_iter().collect()),
        );
        // The lower bound is always evaluated before the iterator is in scope,
        // so it never refers to the iterator. From
        // `LANGUAGE_VERSION_FOR_ITER_UNSCOPED_BOUNDS` on, the upper bound is also
        // evaluated outside the iterator's scope; before that it is evaluated
        // *inside* the iterator's scope (matching the older `for` desugaring,
        // where e.g. `for (i in 0..i)` read the iterator and ran zero times).
        let lb_exp = self.translate_exp(lb, &iter_ty);
        let unscoped_bounds = self
            .env()
            .language_version()
            .is_at_least(LANGUAGE_VERSION_FOR_ITER_UNSCOPED_BOUNDS);
        let ub_exp_outer = unscoped_bounds.then(|| self.translate_exp(ub, &iter_ty));

        let iter_loc = self.to_loc(&iter.0.loc);
        // A `_` iterator discards the index; give it a fresh, unreferenceable
        // name so the generated counter reads/writes still resolve.
        let iter_sym = if iter.0.value.as_str() == "_" {
            let uniq = self.fresh_type_var_idx();
            self.symbol_pool().make(&format!("$for_iter_{}", uniq))
        } else {
            self.symbol_pool().make(iter.0.value.as_str())
        };

        // Record whether the iterator name shadows an enclosing binding, *before*
        // the iterator is defined below (read-only, so no spurious access is
        // recorded). `Some(idx)` is a parameter, `Some(None)` a `let`-local,
        // `None` means the name is not shadowed. Used by the warning below.
        let shadowed_enclosing = self
            .local_table
            .iter()
            .find_map(|scope| scope.get(&iter_sym))
            .map(|entry| entry.temp_index);

        let lb_sym = self.symbol_pool().make("$lb");
        let ub_sym = self.symbol_pool().make("$ub");

        // Scope for the compiler-generated bound variables.
        self.enter_scope();
        self.define_local(loc, lb_sym, iter_ty.clone(), None, None);
        self.define_local(loc, ub_sym, iter_ty.clone(), None, None);
        // Scope for the iterator, shadowing any user variable of the same name.
        self.enter_scope();
        self.define_local(&iter_loc, iter_sym, iter_ty.clone(), None, None);

        // Older language versions evaluate the upper bound inside the iterator's
        // scope, so translate it now (with the iterator visible).
        let ub_exp = match ub_exp_outer {
            Some(exp) => exp,
            None => self.translate_exp(ub, &iter_ty),
        };

        // Translate the loop invariants, if any, and the body within the scope
        // of the iterator.
        let spec_exp = spec_opt.map(|spec| self.translate_exp(spec, &unit_ty).into_exp());
        self.push_loop_label(&None);
        let body_exp = self.translate_exp(body, &unit_ty).into_exp();
        self.pop_loop_label();

        self.exit_scope();
        self.exit_scope();

        // Warn if the upper bound refers to a variable that the iterator shadows:
        // its meaning changed with `LANGUAGE_VERSION_FOR_ITER_UNSCOPED_BOUNDS`
        // (it reads the iterator before, the enclosing binding after), so
        // recompiling such a loop across that boundary changes its behavior.
        self.warn_if_upper_bound_shadows_iterator(iter, iter_sym, shadowed_enclosing, &ub_exp, ub);

        // The iterator is advanced at the bottom of the loop, so a `continue`
        // (which jumps to the head) would skip it. A body with a `continue`
        // targeting this loop therefore needs the inner-loop scaffolding built
        // below.
        let has_continue = Self::for_body_has_continue(&body_exp);

        // Construct the loop condition `{ [spec;] i < $ub }`, checking the loop
        // invariants at the loop head.
        let iter_use_id = self.new_node_id_with_type_loc(&iter_ty, &iter_loc);
        let ub_use_id = self.new_node_id_with_type_loc(&iter_ty, loc);
        let lt_id = self.new_node_id_with_type_loc(&bool_ty, loc);
        let cmp_exp = ExpData::Call(lt_id, Operation::Lt, vec![
            ExpData::LocalVar(iter_use_id, iter_sym).into_exp(),
            ExpData::LocalVar(ub_use_id, ub_sym).into_exp(),
        ])
        .into_exp();
        let cond_exp = if let Some(spec) = spec_exp {
            let seq_id = self.new_node_id_with_type_loc(&bool_ty, loc);
            ExpData::Sequence(seq_id, vec![spec, cmp_exp]).into_exp()
        } else {
            cmp_exp
        };

        // Build the then-branch `{ <body>; i = i + 1 }`. When the body has a
        // `continue`, wrap it in an inner single-pass loop so the `continue` falls
        // through to the increment rather than skipping it. Placing the increment
        // structurally outside the body keeps it correct even when a `continue`
        // sits inside a scope that shadows `i`: the increment always advances the
        // loop iterator, not the shadow. Loops without a `continue` avoid the extra
        // loop entirely.
        let incr_exp = self.make_for_iter_increment(&iter_loc, iter_sym, &iter_ty);
        let then_exp = if has_continue {
            // Wrap the body in an inner single-pass loop so a `continue` becomes a
            // `break` of the inner loop, falling through to the increment rather
            // than skipping it.
            let body_exp = Self::rewrite_for_loop_continuations(body_exp);
            let inner_break =
                ExpData::LoopCont(self.new_node_id_with_type_loc(&unit_ty, loc), 0, false)
                    .into_exp();
            let inner_seq_id = self.new_node_id_with_type_loc(&unit_ty, &iter_loc);
            let inner_body =
                ExpData::Sequence(inner_seq_id, vec![body_exp, inner_break]).into_exp();
            let inner_loop_id = self.new_node_id_with_type_loc(&unit_ty, &iter_loc);
            let inner_loop = ExpData::Loop(inner_loop_id, inner_body).into_exp();
            let then_id = self.new_node_id_with_type_loc(&unit_ty, loc);
            ExpData::Sequence(then_id, vec![inner_loop, incr_exp]).into_exp()
        } else {
            let then_id = self.new_node_id_with_type_loc(&unit_ty, loc);
            ExpData::Sequence(then_id, vec![body_exp, incr_exp]).into_exp()
        };

        // Construct the loop `loop { if (cond) { .. } else break }`.
        let else_break =
            ExpData::LoopCont(self.new_node_id_with_type_loc(&unit_ty, loc), 0, false).into_exp();
        let ite_id = self.new_node_id_with_type_loc(&unit_ty, loc);
        let ite_exp = ExpData::IfElse(ite_id, cond_exp, then_exp, else_break).into_exp();
        let id = self.new_node_id_with_type_loc(&for_type, loc);
        let loop_exp = ExpData::Loop(id, ite_exp);

        // Wrap so the bounds are evaluated once, in source order. When the bounds
        // are unscoped (>= LANGUAGE_VERSION_FOR_ITER_UNSCOPED_BOUNDS) both are
        // bound before the iterator (`let $lb; let $ub; let i = $lb`), so the
        // upper bound cannot see the iterator. Otherwise the iterator is bound
        // before the upper bound (`let $lb; let i = $lb; let $ub`), so the upper
        // bound sees the iterator (the older semantics).
        let iter_pat_id = self.new_node_id_with_type_loc(&iter_ty, &iter_loc);
        let lb_use_id = self.new_node_id_with_type_loc(&iter_ty, loc);
        let ub_pat_id = self.new_node_id_with_type_loc(&iter_ty, loc);
        let lb_pat_id = self.new_node_id_with_type_loc(&iter_ty, loc);
        let iter_init = ExpData::LocalVar(lb_use_id, lb_sym).into_exp();
        let inner = if unscoped_bounds {
            let iter_bind = self.new_bind_exp(
                loc,
                Pattern::Var(iter_pat_id, iter_sym),
                Some(iter_init),
                loop_exp.into_exp(),
            );
            self.new_bind_exp(
                loc,
                Pattern::Var(ub_pat_id, ub_sym),
                Some(ub_exp.into_exp()),
                iter_bind.into_exp(),
            )
        } else {
            let ub_bind = self.new_bind_exp(
                loc,
                Pattern::Var(ub_pat_id, ub_sym),
                Some(ub_exp.into_exp()),
                loop_exp.into_exp(),
            );
            self.new_bind_exp(
                loc,
                Pattern::Var(iter_pat_id, iter_sym),
                Some(iter_init),
                ub_bind.into_exp(),
            )
        };
        self.new_bind_exp(
            loc,
            Pattern::Var(lb_pat_id, lb_sym),
            Some(lb_exp.into_exp()),
            inner.into_exp(),
        )
    }

    /// Creates the expression `iter = iter + 1` for advancing a `for` loop iterator.
    fn make_for_iter_increment(&self, loc: &Loc, iter_sym: Symbol, iter_ty: &Type) -> Exp {
        let local_id = self.new_node_id_with_type_loc(iter_ty, loc);
        let one_id = self.new_node_id_with_type_loc(iter_ty, loc);
        let add_id = self.new_node_id_with_type_loc(iter_ty, loc);
        let pat_id = self.new_node_id_with_type_loc(iter_ty, loc);
        let assign_id = self.new_node_id_with_type_loc(&Type::unit(), loc);
        let add_exp = ExpData::Call(add_id, Operation::Add, vec![
            ExpData::LocalVar(local_id, iter_sym).into_exp(),
            ExpData::Value(one_id, Value::Number(BigInt::from(1))).into_exp(),
        ]);
        ExpData::Assign(
            assign_id,
            Pattern::Var(pat_id, iter_sym),
            add_exp.into_exp(),
        )
        .into_exp()
    }

    /// Warns if the `for`-loop upper bound `ub_exp` (translated; `ub_src` is its
    /// source) refers to a variable that the loop iterator shadows. Only the
    /// upper bound is affected: the lower bound is evaluated before the iterator
    /// is bound in every version, whereas the upper bound reads the iterator
    /// before `LANGUAGE_VERSION_FOR_ITER_UNSCOPED_BOUNDS` and the enclosing
    /// binding after, so recompiling such a loop across that boundary changes its
    /// behavior. `shadowed_enclosing` is the enclosing binding of the iterator
    /// name captured before the iterator was defined: `None` if the name is not
    /// shadowed, `Some(Some(idx))` a parameter, `Some(None)` a `let`-local. The
    /// warning retires automatically once the unscoped-bounds semantics are the
    /// stable default.
    fn warn_if_upper_bound_shadows_iterator(
        &self,
        iter: &PA::Var,
        iter_sym: Symbol,
        shadowed_enclosing: Option<Option<usize>>,
        ub_exp: &ExpData,
        ub_src: &EA::Exp,
    ) {
        if LATEST_STABLE_LANGUAGE_VERSION_VALUE
            .is_at_least(LANGUAGE_VERSION_FOR_ITER_UNSCOPED_BOUNDS)
        {
            return;
        }
        let Some(enclosing_temp) = shadowed_enclosing else {
            return;
        };
        // The upper bound refers to the iterator's name if it reads the iterator
        // directly (a `LocalVar`, under the older in-scope semantics) or the
        // shadowed enclosing binding (a `LocalVar` for a `let`, a `Temporary` for
        // a parameter, under the newer out-of-scope semantics).
        let refers = ub_exp.free_vars().contains(&iter_sym)
            || matches!(enclosing_temp, Some(idx) if ub_exp.used_temporaries().contains(&idx));
        if !refers {
            return;
        }
        let iter_name = iter.0.value.as_str();
        self.env().diag_with_notes(
            Severity::Warning,
            &self.to_loc(&ub_src.loc),
            &format!(
                "loop upper bound refers to `{0}`, which is shadowed by the loop iterator `{0}`",
                iter_name
            ),
            vec![format!(
                "the meaning of `{iter}` here depends on the language version: before {ver} the \
                 upper bound is evaluated with the iterator `{iter}` in scope, \
                 while from {ver} on it is evaluated outside the iterator's scope. \
                 Recompiling this loop across {ver} changes its \
                 behavior; consider renaming the iterator to avoid ambiguity.",
                iter = iter_name,
                ver = LANGUAGE_VERSION_FOR_ITER_UNSCOPED_BOUNDS.to_str(),
            )],
        );
    }

    fn find_loop_nest(&self, label: &Option<PA::Label>) -> usize {
        if let Some(label) = label {
            let label_sym = label.value();
            self.loop_stack
                .iter()
                .rev()
                .position(|s| s.map(|s| s.value()) == Some(label_sym))
                .unwrap_or_else(|| {
                    self.error(
                        &self.to_loc(&label.loc()),
                        &format!("label `{}` undefined", label.value().as_str()),
                    );
                    0
                })
        } else {
            0
        }
    }

    fn push_loop_label(&mut self, label: &Option<PA::Label>) {
        if let Some(label) = label {
            let label_sym = label.value();
            if let Some(Some(outer)) = self
                .loop_stack
                .iter()
                .find(|s| s.map(|s| s.value()) == Some(label_sym))
            {
                self.error_with_labels(
                    &self.to_loc(&label.loc()),
                    &format!(
                        "label `{}` already used by outer loop",
                        label.value().as_str()
                    ),
                    vec![(
                        self.to_loc(&outer.loc()),
                        "outer definition of label".to_string(),
                    )],
                );
            }
        }
        self.loop_stack.push(*label)
    }

    fn pop_loop_label(&mut self) {
        self.loop_stack
            .pop()
            .expect("expected loop stack to be balanced");
    }

    /// Returns a map representing the current locals in scope and their associated declaration
    /// location, type and temp index.
    fn get_locals(&self) -> BTreeMap<Symbol, (Loc, Type, Option<TempIndex>)> {
        let mut locals = BTreeMap::new();
        for scope in &self.local_table {
            for (name, entry) in scope {
                if !locals.contains_key(name) {
                    locals.insert(
                        *name,
                        (entry.loc.clone(), entry.type_.clone(), entry.temp_index),
                    );
                }
            }
        }
        locals
    }

    /// Returns true if the struct with the name `struct_name` is originally an empty struct.
    /// During translation, for downwards compatibility we are adding a dummy field to empty
    /// structs, this allows us to distinguish whether it was originally empty.
    fn is_empty_struct(&self, struct_name: &QualifiedSymbol) -> bool {
        self.parent
            .parent
            .lookup_struct_entry_by_name(struct_name)
            .is_empty_struct
    }

    /// Post-processes a specification expression at a position where placeholders were not
    /// resolved before. There is no earlier behavior to keep at such a position, so the result
    /// of a receiver-style call which could not be checked when it was translated is checked
    /// when it is resolved (see `translate_receiver_call`).
    pub fn post_process_spec_exp(&mut self, exp: Exp) -> Exp {
        let saved = std::mem::replace(&mut self.in_spec_exp_post_process, true);
        let exp = self.post_process_body(exp);
        self.in_spec_exp_post_process = saved;
        exp
    }

    /// This function:
    /// 1) Post processes any placeholders which have been generated while translating expressions
    /// with this builder. This rewrites the given result expression and fills in placeholders
    /// with the final expressions.
    /// 2) Instantiates types for all all struct patterns in the block expression
    /// This step is necessary because struct pattern may contain uninstantiated variable types
    pub fn post_process_body(&mut self, result_exp: Exp) -> Exp {
        let subs = self.subs.clone();
        ExpData::rewrite_exp_and_pattern(
            result_exp,
            &mut |e| {
                if self.placeholder_map.is_empty() {
                    // Shortcut case of no placeholders
                    return RewriteResult::Unchanged(e);
                }
                let exp_data: ExpData = e.into();
                if let ExpData::Call(id, Operation::NoOp, args) = exp_data {
                    if let Some(info) = self.placeholder_map.get(&id) {
                        let loc = self.get_node_loc(id);
                        let (result, resolved_type) = match info {
                            ExpPlaceholder::SpecBlockInfo { spec_id, locals } => {
                                let spec = if let Some(block) =
                                    self.spec_block_map.get(spec_id).cloned()
                                {
                                    // Specializes types of locals in the context. For a type correct program,
                                    // these types are concrete (otherwise there have been inference errors).
                                    // To avoid followup errors, we use specialize_with_defaults which allows
                                    // checking the spec block even with incomplete types.
                                    let locals = locals
                                        .iter()
                                        .map(|(s, (l, t, idx))| {
                                            let t = self.subs.specialize_with_defaults(t);
                                            (*s, (l.clone(), t, *idx))
                                        })
                                        .collect();
                                    let mut lambda_info =
                                        self.spec_lambda_map.get(spec_id).cloned();
                                    if let Some((pat, ty)) = &lambda_info {
                                        lambda_info =
                                            Some((pat.clone(), subs.specialize_with_defaults(ty)));
                                    }
                                    self.translate_spec_block(&loc, locals, &block, lambda_info)
                                } else {
                                    self.bug(&loc, "unresolved spec anchor");
                                    Spec::default()
                                };
                                (
                                    RewriteResult::Rewritten(
                                        ExpData::SpecBlock(id, spec).into_exp(),
                                    ),
                                    None,
                                )
                            },
                            ExpPlaceholder::FieldSelectInfo {
                                struct_ty,
                                field_name,
                            } => {
                                // Resolve a field selection into the inferred struct type.
                                let field_name = *field_name;
                                if let Type::Struct(mid, sid, inst) = self
                                    .subs
                                    .specialize_with_defaults(struct_ty)
                                    .skip_reference()
                                {
                                    let qid = mid.qualified(*sid);
                                    let field_ty = self
                                        .get_struct_field_decls(&qid, field_name)
                                        .0
                                        .first()
                                        .map(|(_, ty)| ty.instantiate(inst));
                                    let oper = self.create_select_oper(&loc, &qid, field_name);
                                    (
                                        RewriteResult::RewrittenAndDescend(
                                            ExpData::Call(id, oper, args).into_exp(),
                                        ),
                                        field_ty,
                                    )
                                } else {
                                    (
                                        RewriteResult::Rewritten(self.new_error_exp().into_exp()),
                                        None,
                                    )
                                }
                            },
                            ExpPlaceholder::ReceiverCallInfo {
                                name,
                                generics,
                                arg_types,
                                result_type,
                            } => {
                                // Clone info to avoid borrowing conflicts
                                let (name, generics, arg_types, result_type) = (
                                    *name,
                                    generics.clone(),
                                    arg_types.clone(),
                                    result_type.clone(),
                                );
                                let receiver_arg_ty = self.subs.specialize(
                                    arg_types
                                        .first()
                                        .expect("receiver has at least one argument"),
                                );
                                if let Some(inst) =
                                    self.get_receiver_function(&receiver_arg_ty, name)
                                {
                                    let actual = inst.result_type.clone();
                                    (
                                        self.post_process_receiver_call(
                                            id,
                                            generics,
                                            args,
                                            arg_types,
                                            &result_type,
                                            &receiver_arg_ty,
                                            inst,
                                        ),
                                        Some(actual),
                                    )
                                } else {
                                    // Error reported
                                    (
                                        RewriteResult::Rewritten(self.new_error_exp().into_exp()),
                                        None,
                                    )
                                }
                            },
                        };
                        // Every placeholder that is resolved into a value goes through this.
                        if let Some(actual) = resolved_type {
                            self.check_resolved_placeholder(id, &actual);
                        }
                        result
                    } else {
                        // Reconstruct expression and return for traversal
                        RewriteResult::Unchanged(
                            ExpData::Call(id, Operation::NoOp, args).into_exp(),
                        )
                    }
                } else {
                    RewriteResult::Unchanged(exp_data.into_exp())
                }
            },
            &mut |pat, _entering_scope| match pat {
                Pattern::Struct(sid, std, variant, patterns) => {
                    let mut new_inst = vec![];
                    for ty in &std.inst {
                        // use `specialize_with_defaults` to get type info from constraints
                        let nty: Type = subs.specialize_with_defaults(ty);
                        new_inst.push(nty);
                    }
                    let mut new_std = std.clone();
                    new_std.inst = new_inst;
                    let new_pat =
                        Pattern::Struct(*sid, new_std.clone(), *variant, patterns.clone());
                    Some(new_pat)
                },
                _ => None,
            },
        )
    }

    /// Checks the type of a value a placeholder has been resolved into (the result type of the
    /// function of a receiver-style call, the type of a selected field) against the type
    /// expected for it, as the direct form of the expression is checked when it is translated,
    /// and records the outcome as the type of the expression. A placeholder stands for an
    /// expression whose type was related to its context only by a constraint evaluated later,
    /// under the variance of whatever fixed the type of the receiver or struct. This is done
    /// only at the positions of `post_process_spec_exp`.
    fn check_resolved_placeholder(&mut self, id: NodeId, actual: &Type) {
        if self.in_spec_exp_post_process {
            let loc = self.get_node_loc(id);
            let actual = self.subs.specialize(actual);
            let expected = self.subs.specialize(&self.get_node_type(id));
            let ty = self.check_type(&loc, &actual, &expected, &ErrorMessageContext::General);
            self.update_node_type(id, ty);
        }
    }

    /// Post processes a receiver-style call.
    fn post_process_receiver_call(
        &mut self,
        id: NodeId,
        generics: Option<Vec<Type>>,
        mut args: Vec<Exp>,
        mut arg_types: Vec<Type>,
        result_type: &Type,
        receiver_arg_ty: &Type,
        inst: ReceiverFunctionInstance,
    ) -> RewriteResult {
        let mut receiver_param_type = inst.arg_types.first().expect("argument").clone();
        // Determine whether an automatic borrow needs to be inserted
        // and it's kind.
        let borrow_kind_opt = inst.receiver_needs_borrow(receiver_arg_ty);
        if !inst.type_inst.is_empty() {
            // We need to annotate the instantiation of the function
            // at the node. To obtain it, unification needs to be run
            // again. If unification fails, errors will have been
            // already reported, so we can ignore the result.
            let mut subs = self.subs.clone();
            let mut ok = true;
            if let Some(tys) = generics {
                let _ = subs
                    .unify_vec_maybe_type_args(
                        self,
                        true,
                        Variance::NoVariance,
                        WideningOrder::LeftToRight,
                        None,
                        &inst.type_inst,
                        &tys,
                    )
                    .map_err(|_| ok = false);
            }
            if let Some(ref_kind) = &borrow_kind_opt {
                // Need to wrap reference around argument type
                let ty = &mut arg_types[0];
                *ty = Type::Reference(*ref_kind, Box::new(ty.clone()));
            }
            let _ = subs
                .unify_vec(
                    self,
                    self.type_variance_if_inline(inst.is_inline),
                    WideningOrder::LeftToRight,
                    None,
                    &arg_types,
                    &inst.arg_types,
                )
                .map_err(|_| ok = false);
            let _ = subs
                .unify(
                    self,
                    self.type_variance_if_inline(inst.is_inline),
                    WideningOrder::RightToLeft,
                    result_type,
                    &inst.result_type,
                )
                .map_err(|_| ok = false);
            // `type_inst` is now unified with the actual types,
            // annotate the instance.  Since this post processor
            // is run after type finalization, we need to finalize
            // it to report any un-inferred type errors. However,
            // to avoid follow-up errors, only do if unification
            // succeeded
            if ok {
                receiver_param_type = subs.specialize(&receiver_param_type);
                self.subs = subs;
                self.env()
                    .set_node_instantiation(id, inst.type_inst.clone())
            }
        }
        // Inject borrow operation if required.
        if let Some(ref_kind) = borrow_kind_opt {
            let borrow_id =
                self.new_node_id_with_type_loc(&receiver_param_type, &self.get_node_loc(id));
            let arg = args.remove(0);
            args.insert(
                0,
                ExpData::Call(borrow_id, Operation::Borrow(ref_kind), vec![arg]).into_exp(),
            );
        }
        // Inject freeze operations if needed
        if inst.arg_types.len() == args.len() {
            for (i, expected_type) in inst.arg_types.iter().enumerate() {
                let arg = &args[i];
                let arg_type = self.get_node_type(arg.node_id());
                if expected_type.is_reference() && &arg_type != expected_type {
                    args[i] = self.try_freeze(expected_type, &arg_type, arg.clone());
                }
            }
        } else {
            // Error reported
        }
        // Record that this call originated from receiver-style syntax.
        self.env()
            .set_surface_syntax(id, SurfaceSyntax::ReceiverCall);
        // Construct result
        RewriteResult::RewrittenAndDescend(
            ExpData::Call(
                id,
                Operation::MoveFunction(inst.id.module_id, inst.id.id),
                args,
            )
            .into_exp(),
        )
    }

    /// This checks whether `result_exp` contains mutable borrow of a field from an immutable reference
    /// It needs to be called after `post_process_body`
    pub fn check_mutable_borrow_field(&mut self, result_exp: &ExpData) {
        result_exp.visit_pre_order(&mut |e| {
            if let ExpData::Call(id, Operation::Borrow(ReferenceKind::Mutable), args) = &e {
                debug_assert!(args.len() == 1);
                if let ExpData::Call(
                    _,
                    Operation::Select(_, _, _) | Operation::SelectVariants(_, _, _),
                    ref_targets,
                ) = args[0].as_ref()
                {
                    debug_assert!(ref_targets.len() == 1);
                    if self
                        .env()
                        .get_node_type(ref_targets[0].node_id())
                        .is_immutable_reference()
                    {
                        self.error(
                            &self.get_node_loc(*id),
                            "cannot mutably borrow from an immutable ref",
                        );
                        return false;
                    }
                }
            }
            true
        });
    }

    /// Checks that guards do not modify pattern bindings or the variables being matched.
    /// Must run after `post_process_body` and type finalization so inserted borrows, freezes,
    /// and resolved types are available.
    pub fn check_match_guards(&mut self, params: &[Parameter], result_exp: &ExpData) {
        // Earlier errors can leave types unresolved and make ability checks unreliable.
        if *self.had_errors.borrow() {
            return;
        }
        result_exp.visit_pre_order(&mut |exp| {
            if let ExpData::Match(_, discriminator, arms) = exp {
                if arms.iter().all(|arm| arm.condition.is_none()) {
                    return true;
                }
                let mut matched = GuardVars::new();
                self.collect_matched_vars(params, discriminator, &mut vec![], &mut matched);
                for arm in arms {
                    if let Some(guard) = &arm.condition {
                        let mut vars = matched.clone();
                        for (_, sym) in arm.pattern.vars() {
                            vars.insert(sym, GuardVarKind::PatternVar);
                        }
                        self.check_guard(params, guard, &vars, &mut vec![], GuardUse::Consume);
                    }
                }
            }
            true
        });
    }

    /// Collects the locals and parameters whose storage the match reads while testing its
    /// arms. A guard must not modify these, since later arms would then test a different
    /// value.
    fn collect_matched_vars(
        &self,
        params: &[Parameter],
        exp: &Exp,
        shadowed: &mut Vec<Symbol>,
        vars: &mut GuardVars,
    ) {
        use ExpData::*;
        match exp.as_ref() {
            // The variable itself is matched.
            LocalVar(_, sym) => {
                if !shadowed.contains(sym) {
                    vars.insert(*sym, GuardVarKind::Matched);
                }
            },
            Temporary(_, idx) => {
                vars.insert(params[*idx].0, GuardVarKind::Matched);
            },
            Call(_, oper, args) => match arg_access(oper) {
                // Tuple elements are matched individually; a frozen reference still
                // denotes the same storage.
                ArgAccess::Tuple | ArgAccess::Freeze => {
                    for arg in args {
                        self.collect_matched_vars(params, arg, shadowed, vars);
                    }
                },
                // `&x` matches the storage of `x`. `&mut *r` re-borrows the storage
                // behind `r` only if `r` is a `&mut`; otherwise it borrows a copy.
                ArgAccess::Borrow(kind) => {
                    let target = match args[0].as_ref() {
                        Call(_, Operation::Deref, inner) => {
                            match self.get_node_type(inner[0].node_id()) {
                                Type::Reference(inner_kind, _) if inner_kind == kind => &inner[0],
                                _ => return,
                            }
                        },
                        _ => &args[0],
                    };
                    self.collect_matched_vars(params, target, shadowed, vars);
                },
                // Everything else yields a value, which the match tests as a snapshot.
                // A borrowed selection such as `&mut s.f` is a fresh reference into `s`
                // that reference safety keeps guards from writing through.
                ArgAccess::Deref | ArgAccess::Select | ArgAccess::Read | ArgAccess::ByValue => {},
            },
            // The result of a block, branch, or sequence is what gets matched.
            Block(_, pat, _, body) => {
                let saved = shadowed.len();
                shadowed.extend(pat.vars().into_iter().map(|(_, sym)| sym));
                self.collect_matched_vars(params, body, shadowed, vars);
                shadowed.truncate(saved);
            },
            IfElse(_, _, then_exp, else_exp) => {
                self.collect_matched_vars(params, then_exp, shadowed, vars);
                self.collect_matched_vars(params, else_exp, shadowed, vars);
            },
            Sequence(_, exps) => {
                if let Some(last) = exps.last() {
                    self.collect_matched_vars(params, last, shadowed, vars);
                }
            },
            // Everything else produces a value rather than naming storage.
            Invalid(_) | Value(..) | Invoke(..) | Lambda(..) | Quant(..) | Match(..)
            | Return(..) | Loop(..) | LoopCont(..) | Assign(..) | Mutate(..) | SpecBlock(..) => {},
        }
    }

    /// Checks variable uses in a guard, tracking access kinds and locally shadowed names.
    fn check_guard(
        &mut self,
        params: &[Parameter],
        exp: &Exp,
        vars: &GuardVars,
        shadowed: &mut Vec<Symbol>,
        usage: GuardUse,
    ) {
        use ExpData::*;
        match exp.as_ref() {
            LocalVar(id, sym) => {
                if !shadowed.contains(sym)
                    && let Some(kind) = vars.get(sym)
                {
                    self.check_guard_var_use(*id, *sym, usage, *kind);
                }
            },
            Temporary(id, idx) => {
                let sym = params[*idx].0;
                if let Some(kind) = vars.get(&sym) {
                    self.check_guard_var_use(*id, sym, usage, *kind);
                }
            },
            Assign(_, pat, rhs) => {
                for (var_id, sym) in pat.vars() {
                    if !shadowed.contains(&sym)
                        && let Some(kind) = vars.get(&sym)
                    {
                        self.guard_error(var_id, "assign to", sym, *kind);
                    }
                }
                self.check_guard(params, rhs, vars, shadowed, GuardUse::Consume);
            },
            Mutate(_, lhs, rhs) => {
                self.check_guard(params, lhs, vars, shadowed, GuardUse::Write);
                self.check_guard(params, rhs, vars, shadowed, GuardUse::Consume);
            },
            Call(_, oper, args) => {
                let arg_usage = match arg_access(oper) {
                    ArgAccess::Freeze
                    | ArgAccess::Read
                    | ArgAccess::Borrow(ReferenceKind::Immutable) => GuardUse::Read,
                    ArgAccess::Deref => match usage {
                        // `&mut *r` can write through `r` when `r` is mutable.
                        GuardUse::MutBorrow => GuardUse::Write,
                        // Otherwise a dereference yields a copy.
                        GuardUse::Read | GuardUse::Write | GuardUse::Consume => GuardUse::Read,
                    },
                    // A mutable borrow used only for reading cannot modify its target.
                    ArgAccess::Borrow(ReferenceKind::Mutable) => match usage {
                        GuardUse::Read => GuardUse::Read,
                        GuardUse::Write | GuardUse::MutBorrow | GuardUse::Consume => {
                            GuardUse::MutBorrow
                        },
                    },
                    // Reading a selection copies the selected value. Mutably borrowing
                    // or writing the selection is a write to part of the selected variable.
                    ArgAccess::Select => match usage {
                        GuardUse::Write | GuardUse::MutBorrow => GuardUse::Write,
                        GuardUse::Read | GuardUse::Consume => GuardUse::Read,
                    },
                    ArgAccess::Tuple | ArgAccess::ByValue => GuardUse::Consume,
                };
                for arg in args {
                    // A lambda passed directly to an inline function expands in place.
                    // Check its body as guard code. There is no closure here to check for captures.
                    if let Lambda(_, pat, body, _, _) = arg.as_ref()
                        && let Operation::MoveFunction(module_id, fun_id) = oper
                        && self.is_inline_fun(*module_id, *fun_id)
                    {
                        self.check_guard_lambda_body(params, pat, body, vars, shadowed);
                    } else {
                        self.check_guard(params, arg, vars, shadowed, arg_usage);
                    }
                }
            },
            Invoke(_, target, args) => {
                self.check_guard(params, target, vars, shadowed, GuardUse::Consume);
                // Calls through function values do not insert freezes. Parameter types
                // identify arguments that are only read through immutable references.
                let param_tys = match self.get_node_type(target.node_id()) {
                    Type::Fun(param_ty, _, _) => param_ty.flatten(),
                    _ => vec![],
                };
                for (pos, arg) in args.iter().enumerate() {
                    let arg_usage = if param_tys
                        .get(pos)
                        .is_some_and(|ty| ty.is_immutable_reference())
                    {
                        GuardUse::Read
                    } else {
                        GuardUse::Consume
                    };
                    self.check_guard(params, arg, vars, shadowed, arg_usage);
                }
            },
            Lambda(_, pat, body, _, _) => {
                // Checking captures as by-value uses prevents a closure from moving a protected
                // value or gaining mutable access through a protected reference.
                let bound: Vec<Symbol> = pat.vars().into_iter().map(|(_, sym)| sym).collect();
                let mut captured: BTreeMap<Symbol, NodeId> = BTreeMap::new();
                body.visit_free_local_vars(|var_id, sym| {
                    if !bound.contains(&sym) && !shadowed.contains(&sym) {
                        captured.entry(sym).or_insert(var_id);
                    }
                });
                // Parameters are temporaries, which no binder can shadow.
                body.visit_pre_order(&mut |sub_exp| {
                    if let Temporary(temp_id, idx) = sub_exp {
                        captured.entry(params[*idx].0).or_insert(*temp_id);
                    }
                    true
                });
                let mut body_vars = Cow::Borrowed(vars);
                for (sym, var_id) in captured {
                    if let Some(kind) = vars.get(&sym)
                        && self.check_guard_var_use(var_id, sym, GuardUse::Consume, *kind)
                    {
                        // The capture error also covers uses of this variable in the body.
                        body_vars.to_mut().remove(&sym);
                    }
                }
                // A captured pattern binding remains read-only, including its fields.
                self.check_guard_lambda_body(params, pat, body, &body_vars, shadowed);
            },
            Quant(_, _, ranges, _, cond, body) => {
                let saved = shadowed.len();
                for (pat, range) in ranges {
                    self.check_guard(params, range, vars, shadowed, GuardUse::Consume);
                    shadowed.extend(pat.vars().into_iter().map(|(_, sym)| sym));
                }
                if let Some(cond) = cond {
                    self.check_guard(params, cond, vars, shadowed, GuardUse::Consume);
                }
                self.check_guard(params, body, vars, shadowed, GuardUse::Consume);
                shadowed.truncate(saved);
            },
            Block(_, pat, binding, body) => {
                if let Some(binding) = binding {
                    self.check_guard(params, binding, vars, shadowed, GuardUse::Consume);
                }
                let saved = shadowed.len();
                shadowed.extend(pat.vars().into_iter().map(|(_, sym)| sym));
                self.check_guard(params, body, vars, shadowed, usage.of_result());
                shadowed.truncate(saved);
            },
            IfElse(_, cond, then_exp, else_exp) => {
                self.check_guard(params, cond, vars, shadowed, GuardUse::Consume);
                self.check_guard(params, then_exp, vars, shadowed, usage.of_result());
                self.check_guard(params, else_exp, vars, shadowed, usage.of_result());
            },
            Match(_, discriminator, arms) => {
                self.check_guard(params, discriminator, vars, shadowed, GuardUse::Consume);
                for arm in arms {
                    let saved = shadowed.len();
                    shadowed.extend(arm.pattern.vars().into_iter().map(|(_, sym)| sym));
                    if let Some(cond) = &arm.condition {
                        self.check_guard(params, cond, vars, shadowed, GuardUse::Consume);
                    }
                    self.check_guard(params, &arm.body, vars, shadowed, GuardUse::Consume);
                    shadowed.truncate(saved);
                }
            },
            Sequence(_, exps) => {
                if let Some((last, init)) = exps.split_last() {
                    for sub_exp in init {
                        self.check_guard(params, sub_exp, vars, shadowed, GuardUse::Consume);
                    }
                    self.check_guard(params, last, vars, shadowed, usage.of_result());
                }
            },
            Return(_, value) | Loop(_, value) => {
                self.check_guard(params, value, vars, shadowed, GuardUse::Consume);
            },
            Invalid(_) | Value(..) | LoopCont(..) | SpecBlock(..) => {},
        }
    }

    /// Checks a guard lambda's body with its parameters shadowing outer bindings.
    fn check_guard_lambda_body(
        &mut self,
        params: &[Parameter],
        pat: &Pattern,
        body: &Exp,
        vars: &GuardVars,
        shadowed: &mut Vec<Symbol>,
    ) {
        let saved = shadowed.len();
        shadowed.extend(pat.vars().into_iter().map(|(_, sym)| sym));
        self.check_guard(params, body, vars, shadowed, GuardUse::Consume);
        shadowed.truncate(saved);
    }

    fn is_inline_fun(&self, module_id: ModuleId, fun_id: FunId) -> bool {
        // The function table already contains the current module's declarations,
        // but the global environment does not yet contain the module.
        let qsym = if module_id == self.parent.module_id {
            self.parent.qualified_by_module(fun_id.symbol())
        } else {
            QualifiedSymbol {
                module_name: self.env().get_module(module_id).get_name().clone(),
                symbol: fun_id.symbol(),
            }
        };
        self.parent
            .parent
            .fun_table
            .get(&qsym)
            .is_some_and(|entry| entry.kind == FunctionKind::Inline)
    }

    /// Rejects guard uses that can modify or move a protected variable or expose mutable access.
    /// Returns `true` when it reports an error.
    fn check_guard_var_use(
        &mut self,
        id: NodeId,
        name: Symbol,
        usage: GuardUse,
        kind: GuardVarKind,
    ) -> bool {
        let ty = self.get_node_type(id);
        let action = match usage {
            GuardUse::Read => return false,
            GuardUse::MutBorrow => "mutably borrow",
            GuardUse::Write if ty.is_mutable_reference() => "write through mutable reference",
            // `&mut *r` with `r: &T` mutably borrows a copy of the referenced value.
            GuardUse::Write if ty.is_immutable_reference() => return false,
            GuardUse::Write => "modify",
            GuardUse::Consume if ty.is_mutable_reference() => "pass or copy mutable reference",
            GuardUse::Consume
                if !ty.is_reference()
                    && !self.infer_abilities(&ty).1.has_ability(Ability::Copy) =>
            {
                "move"
            },
            GuardUse::Consume => return false,
        };
        self.guard_error(id, action, name, kind);
        true
    }

    fn guard_error(&mut self, id: NodeId, action: &str, name: Symbol, kind: GuardVarKind) {
        let note = match kind {
            GuardVarKind::PatternVar => "pattern variables are read-only until an arm is selected",
            GuardVarKind::Matched => {
                "the value being matched must not change while guards are evaluated"
            },
        };
        self.error_with_notes(
            &self.get_node_loc(id),
            &format!(
                "cannot {} `{}` inside a match guard",
                action,
                name.display(self.symbol_pool())
            ),
            vec![note.to_string()],
        );
    }

    /// Check whether types of lambda expressions are valid.
    pub fn check_lambda_types(&self, exp: &ExpData) {
        exp.visit_pre_order(&mut |e| {
            if let ExpData::Lambda(id, ..) = e {
                let lambda_type = self.env().get_node_type(*id);
                if let Type::Fun(args, result, _) = lambda_type.clone() {
                    let mut has_error = false;
                    for arg_type in args.flatten() {
                        if arg_type.is_reference_to_a_reference() {
                            has_error = true;
                            break;
                        }
                    }
                    for result_type in result.flatten() {
                        if result_type.is_reference_to_a_reference() {
                            has_error = true;
                            break;
                        }
                    }
                    if has_error {
                        self.error(
                            &self.get_node_loc(*id),
                            &format!(
                                "lambda expression has invalid type `{}` (reference to a reference is disallowed)",
                                lambda_type.display(&self.env().get_type_display_ctx())
                            ),
                        );
                    }
                }
            }
            true
        });
    }

    /// Translates a specification block embedded in an expression context, represented by
    /// a set of locals defined in this context, and returns the model representation of it.
    fn translate_spec_block(
        &mut self,
        loc: &Loc,
        locals: BTreeMap<Symbol, (Loc, Type, Option<TempIndex>)>,
        block: &EA::SpecBlock,
        lambda_info: Option<(Pattern, Type)>,
    ) -> Spec {
        let fun_name = if let Some(name) = &self.fun_name {
            name.clone()
        } else {
            self.bug(loc, "unexpected missing function name");
            return Spec::default();
        };
        // This uses a builder for inlined specification blocks stored in the state.
        let context = SpecBlockContext::FunctionCodeV2(fun_name, locals, lambda_info.clone());
        self.parent.inline_spec_builder = Spec {
            loc: Some(loc.clone()),
            ..Spec::default()
        };
        self.parent.def_ana_code_spec_block(block, context);
        std::mem::take(&mut self.parent.inline_spec_builder)
    }

    /// Translates a match expression.
    fn translate_match(
        &mut self,
        loc: Loc,
        context: &ErrorMessageContext,
        expected_type: &Type,
        discriminator: &EA::Exp,
        arms: &[Spanned<(EA::LValueList, Option<EA::Exp>, EA::Exp)>],
    ) -> ExpData {
        let (discr_ty, discr_exp) = self.translate_exp_free(discriminator);
        // Translate all arms, and compute the joined type of the arms. If
        // any of the arms produces an immutable reference, the joined type
        // will also be immutable.
        let mut joined_type = self.subs.specialize(expected_type);
        let mut translate_arms = vec![];
        for arm in arms {
            // Translate the arms lvalue list into a pattern
            let pattern = self.translate_lvalue_list(
                &arm.value.0,
                &discr_ty,
                // The discriminator is assigned to the pattern, so like in a binding,
                // it is allowed to be widened to the pattern type.
                WideningOrder::RightToLeft,
                false,
                // In match patterns, a single wildcard `_` is allowed for tuples.
                true,
                &ErrorMessageContext::Binding,
            );
            // Declare the variables in the pattern
            self.enter_scope();
            self.define_locals_of_pat(&pattern);
            // Translate the condition, if present.
            let condition = arm.value.1.as_ref().map(|c| {
                self.translate_exp(c, &Type::new_prim(PrimitiveType::Bool))
                    .into_exp()
            });
            // Translate the body.
            let body = self.translate_exp_in_context(&arm.value.2, &joined_type, context);
            let body_ty = self
                .subs
                .specialize(&self.env().get_node_type(body.node_id()));
            self.exit_scope();
            translate_arms.push(MatchArm {
                loc: self.to_loc(&arm.loc),
                pattern,
                condition,
                body: body.into_exp(),
            });
            // Refine the joined type from mutable to immutable if needed.
            joined_type = match (self.subs.specialize(&joined_type), body_ty) {
                (
                    Type::Reference(ReferenceKind::Mutable, _),
                    Type::Reference(ReferenceKind::Immutable, ty),
                ) => Type::Reference(ReferenceKind::Immutable, ty),
                (ty, _) => ty,
            };
        }
        // Now go over the arms again and freeze mutable references as needed.
        if joined_type.is_immutable_reference() {
            for arm in translate_arms.iter_mut() {
                let ty = self.env().get_node_type(arm.body.node_id());
                arm.body = self.try_freeze(&joined_type, &ty, arm.body.clone());
            }
        }
        let id = self.new_node_id_with_type_loc(&joined_type, &loc);
        ExpData::Match(id, discr_exp.into_exp(), translate_arms)
    }

    fn translate_typed_lvalue_list(
        &mut self,
        list: &EA::TypedLValueList,
        expected_type: &Type,
        expected_order: WideningOrder,
        match_locals: bool,
        context: &ErrorMessageContext,
    ) -> Pattern {
        // Shortcut for single element case
        if list.value.len() == 1 {
            return self.translate_typed_lvalue(
                list.value.first().unwrap(),
                expected_type,
                expected_order,
                match_locals,
                context,
            );
        }
        let loc = self.to_loc(&list.loc);
        // Ensure to maximize precision of expected type for elements
        let expected_type = self.subs.specialize(expected_type);
        let elem_expected_types = if let Type::Tuple(tys) = expected_type {
            tys
        } else {
            let vars = self.fresh_type_vars(list.value.len());
            // Just bind the variables
            self.check_type_with_order(
                expected_order,
                &loc,
                &Type::Tuple(vars.clone()),
                &expected_type,
                context,
            );
            vars
        };
        if elem_expected_types.len() != list.value.len() {
            self.error(
                &loc,
                &context.arity_mismatch(false, elem_expected_types.len(), list.value.len()),
            );
            return self.new_error_pat(&loc);
        }
        let mut args = vec![];
        let mut elem_types = vec![];
        for (lv, expected) in list.value.iter().zip(elem_expected_types.iter()) {
            let value =
                self.translate_typed_lvalue(lv, expected, expected_order, match_locals, context);
            elem_types.push(self.get_node_type(value.node_id()));
            args.push(value)
        }
        let ty = Type::Tuple(elem_types);
        let id = self.new_node_id_with_type_loc(&ty, &loc);
        Pattern::Tuple(id, args)
    }

    fn translate_lvalue_list(
        &mut self,
        list: &EA::LValueList,
        expected_type: &Type,
        expected_order: WideningOrder,
        match_locals: bool,
        allow_wildcard_for_tuple: bool,
        context: &ErrorMessageContext,
    ) -> Pattern {
        // Shortcut for single element case
        if list.value.len() == 1 {
            return self.translate_lvalue(
                list.value.first().unwrap(),
                expected_type,
                expected_order,
                match_locals,
                allow_wildcard_for_tuple,
                context,
            );
        }
        let loc = self.to_loc(&list.loc);
        // Ensure to maximize precision of expected type for elements
        let expected_type = self.subs.specialize(expected_type);
        let elem_expected_types = if let Type::Tuple(tys) = expected_type {
            tys
        } else {
            let vars = self.fresh_type_vars(list.value.len());
            // Just bind the variables
            self.check_type_with_order(
                expected_order,
                &loc,
                &Type::Tuple(vars.clone()),
                &expected_type,
                context,
            );
            vars
        };
        if elem_expected_types.len() != list.value.len() {
            self.error(
                &loc,
                &context.arity_mismatch(false, elem_expected_types.len(), list.value.len()),
            );
            return self.new_error_pat(&loc);
        }
        let mut args = vec![];
        let mut elem_types = vec![];
        for (lv, expected) in list.value.iter().zip(elem_expected_types.iter()) {
            let value = self.translate_lvalue(
                lv,
                expected,
                expected_order,
                match_locals,
                allow_wildcard_for_tuple,
                context,
            );
            elem_types.push(self.get_node_type(value.node_id()));
            args.push(value)
        }
        let ty = Type::Tuple(elem_types);
        let id = self.new_node_id_with_type_loc(&ty, &loc);
        Pattern::Tuple(id, args)
    }

    /// Check whether the pattern assigns the same local more than once.
    fn check_duplicate_assign(&mut self, pat: &Pattern) {
        let mut seen = BTreeMap::new();
        for (id, sym) in pat.vars() {
            if seen.insert(sym, id).is_some() {
                self.error(
                    &self.env().get_node_loc(id),
                    &format!(
                        "duplicate assignment to `{}`",
                        sym.display(self.symbol_pool())
                    ),
                )
            }
        }
    }

    fn translate_typed_lvalue(
        &mut self,
        tlv: &EA::TypedLValue,
        expected_type: &Type,
        expected_order: WideningOrder,
        match_locals: bool,
        context: &ErrorMessageContext,
    ) -> Pattern {
        use move_ir_types::sp;
        let sp!(loc, EA::TypedLValue_(lv, opt_ty)) = tlv;
        match opt_ty {
            Some(ty) => {
                let loc = self.to_loc(loc);
                let bound_type = self.translate_type(ty);
                self.check_type_with_order(
                    expected_order,
                    &loc,
                    &bound_type, // is this arg ordering right?
                    expected_type,
                    context,
                );
                self.translate_lvalue(
                    lv,
                    &bound_type,
                    expected_order,
                    match_locals,
                    false,
                    context,
                )
            },
            None => self.translate_lvalue(
                lv,
                expected_type,
                expected_order,
                match_locals,
                false,
                context,
            ),
        }
    }

    fn translate_lvalue(
        &mut self,
        lv: &EA::LValue,
        expected_type: &Type,
        expected_order: WideningOrder,
        match_locals: bool,
        allow_wildcard_for_tuple: bool,
        context: &ErrorMessageContext,
    ) -> Pattern {
        let loc = &self.to_loc(&lv.loc);
        match &lv.value {
            EA::LValue_::Var(maccess, generics) => {
                let mut id = self.new_node_id_with_type_loc(expected_type, loc);
                match maccess.value {
                    EA::ModuleAccess_::Name(n) if n.value.as_str() == "_" => {
                        if !allow_wildcard_for_tuple {
                            self.add_constraint_and_report(
                                loc,
                                &ErrorMessageContext::General,
                                expected_type,
                                Variance::NoVariance,
                                Constraint::NoTuple,
                                None,
                            );
                        }
                        Pattern::Wildcard(id)
                    },
                    EA::ModuleAccess_::Name(n) => {
                        let name = self.symbol_pool().make(&n.value);
                        if match_locals {
                            if let Some(local_ty) = self
                                .lookup_local(name, false)
                                .map(|local| local.type_.clone())
                            {
                                // For a pattern where expected type is mutable reference and the original type is immutable ref
                                // the result type should still be immutable
                                if local_ty.is_immutable_reference()
                                    && expected_type.is_mutable_reference()
                                {
                                    id = self.new_node_id_with_type_loc(&local_ty, loc);
                                }
                                self.check_type_with_order(
                                    expected_order,
                                    loc,
                                    &local_ty,
                                    expected_type,
                                    context,
                                );
                            } else {
                                self.error(
                                    loc,
                                    &format!("undeclared `{}`", name.display(self.symbol_pool())),
                                )
                            }
                        }
                        Pattern::Var(id, name)
                    },
                    _ => {
                        // Translate as a struct pattern with no arguments
                        if let Some(pat) = self.translate_lvalue_unpack(
                            expected_type,
                            expected_order,
                            match_locals,
                            context,
                            loc,
                            maccess,
                            generics,
                            None,
                            &None,
                        ) {
                            pat
                        } else {
                            self.new_error_pat(loc)
                        }
                    },
                }
            },
            EA::LValue_::Unpack(maccess, generics, args, dotdot) => {
                if let Some(pat) = self.translate_lvalue_unpack(
                    expected_type,
                    expected_order,
                    match_locals,
                    context,
                    loc,
                    maccess,
                    generics,
                    Some(args),
                    dotdot,
                ) {
                    pat
                } else {
                    self.new_error_pat(loc)
                }
            },
            EA::LValue_::PositionalUnpack(maccess, generics, args) => {
                let expected_type = &self.subs.specialize(expected_type);
                let Some((struct_id, variant)) = self.translate_constructor_name(
                    expected_type,
                    expected_order,
                    context,
                    loc,
                    maccess,
                    generics,
                ) else {
                    return self.new_error_pat(loc);
                };
                let arity = self
                    .get_struct_arity(struct_id.to_qualified_id(), variant)
                    .expect("arity");
                let dotdot_loc = args
                    .value
                    .iter()
                    .filter_map(|arg| {
                        if let sp!(loc, EA::LValueOrDotDot_::DotDot) = arg {
                            Some(*loc)
                        } else {
                            None
                        }
                    })
                    .next();
                if dotdot_loc.is_none() && args.value.len() != arity
                    || dotdot_loc.is_some() && args.value.len() - 1 > arity
                {
                    self.error(
                        loc,
                        &ErrorMessageContext::PositionalUnpackArgument.arity_mismatch(
                            false,
                            args.value.len(),
                            arity,
                        ),
                    );
                    return self.new_error_pat(loc);
                }
                let mut fields = UniqueMap::new();
                // the index of the field to be processed as in the user provided arguments
                let mut arg_idx = 0;
                // the offset of the field to be processed
                let mut field_offset = 0;
                let mut remaining = arity;
                while remaining > 0 {
                    let sp!(arg_loc, arg) = args.value.get(arg_idx).expect("invalid index");
                    match arg {
                        EA::LValueOrDotDot_::LValue(lval) => {
                            let field_name = Name::new(
                                *arg_loc,
                                move_symbol_pool::Symbol::from(format!("{}", field_offset)),
                            );
                            let field_name = Field(field_name);
                            fields
                                .add(field_name, (field_offset, lval.clone()))
                                .expect("duplicate keys");
                            remaining -= 1;
                            field_offset += 1;
                        },
                        EA::LValueOrDotDot_::DotDot => {
                            let fields_to_expand = if let Some(_dotdot_loc) = dotdot_loc {
                                arity + 1 - args.value.len()
                            } else {
                                0
                            };
                            for _ in 0..fields_to_expand {
                                let field_name = Name::new(
                                    *arg_loc,
                                    move_symbol_pool::Symbol::from(format!("{}", field_offset)),
                                );
                                let field_name = Field(field_name);
                                fields
                                    .add(field_name, (field_offset, EA::wild_card(*arg_loc)))
                                    .expect("duplicate keys");
                                remaining -= 1;
                                field_offset += 1;
                            }
                        },
                    }
                    arg_idx += 1;
                }
                let unpack_ = EA::LValue_::Unpack(maccess.clone(), generics.clone(), fields, None);
                let unpack = Spanned::new(lv.loc, unpack_);
                self.translate_lvalue(
                    &unpack,
                    expected_type,
                    expected_order,
                    match_locals,
                    false,
                    context,
                )
            },
            EA::LValue_::Literal(val) => {
                // Translate literal value pattern (for primitive pattern matching).
                // Strip reference from expected type so `translate_value` sees the
                // base type (e.g. `u64` instead of `&u64`), then assign the pattern
                // node the original (possibly reference) type for AST consistency.
                let inner_expected = expected_type.skip_reference();
                if let Some((value, ty)) = self.translate_value(val, inner_expected, context) {
                    let ty = self.check_type(loc, &ty, inner_expected, context);
                    let pat_ty = if let Type::Reference(kind, _) = expected_type {
                        Type::Reference(*kind, Box::new(ty))
                    } else {
                        ty
                    };
                    let id = self.new_node_id_with_type_loc(&pat_ty, loc);
                    Pattern::LiteralValue(id, value)
                } else {
                    self.new_error_pat(loc)
                }
            },
            EA::LValue_::Range(lo_val, hi_val, inclusive) => {
                // Translate range pattern. Strip reference from expected type.
                let inner_expected = expected_type.skip_reference();
                // Range patterns only allowed on concrete integer types.
                // Reject PrimitiveType::Num (unresolved spec numeric supertype)
                // because get_min_value/get_max_value return None for it,
                // which would silently disable range bound validation.
                if matches!(inner_expected, Type::Primitive(PrimitiveType::Num)) {
                    self.error(loc, "range patterns require a concrete integer type");
                    return self.new_error_pat(loc);
                }
                if !inner_expected.is_number() {
                    self.error(
                        loc,
                        &format!(
                            "range patterns are only allowed on integer types, found `{}`",
                            inner_expected.display(&self.type_display_context())
                        ),
                    );
                    return self.new_error_pat(loc);
                }
                let lo = lo_val
                    .as_ref()
                    .map(|v| self.translate_value(v, inner_expected, context));
                let hi = hi_val
                    .as_ref()
                    .map(|v| self.translate_value(v, inner_expected, context));
                // Check if any bound translation failed.
                if lo.as_ref().is_some_and(|r| r.is_none())
                    || hi.as_ref().is_some_and(|r| r.is_none())
                {
                    return self.new_error_pat(loc);
                }
                let lo_value = lo.and_then(|r| r.map(|(v, _)| v));
                let hi_value = hi.and_then(|r| r.map(|(v, _)| v));
                let pat_ty = if expected_type.is_reference() {
                    expected_type.clone()
                } else {
                    inner_expected.clone()
                };
                let id = self.new_node_id_with_type_loc(&pat_ty, loc);
                Pattern::Range(id, lo_value, hi_value, *inclusive)
            },
        }
    }

    fn translate_lvalue_unpack(
        &mut self,
        expected_type: &Type,
        expected_order: WideningOrder,
        match_locals: bool,
        context: &ErrorMessageContext,
        loc: &Loc,
        maccess: &EA::ModuleAccess,
        generics: &Option<Vec<EA::Type>>,
        fields: Option<&EA::Fields<EA::LValue>>,
        dotdot: &Option<EA::DotDot>,
    ) -> Option<Pattern> {
        // Translate constructor name
        let expected_type = self.subs.specialize(expected_type);
        let (
            QualifiedInstId {
                module_id,
                id,
                inst,
            },
            variant,
        ) = self.translate_constructor_name(
            &expected_type,
            expected_order,
            context,
            loc,
            maccess,
            generics,
        )?;
        let struct_name_loc = self.to_loc(&maccess.loc);
        let struct_name = self
            .parent
            .parent
            .get_struct_name(module_id.qualified(id))
            .clone();
        let ref_expected = expected_type.try_reference_kind();

        // Process argument list
        let mut args = BTreeMap::new();
        let (field_decls, _is_positional) =
            self.get_field_decls_for_pack_unpack(&struct_name, &struct_name_loc, variant)?;
        let field_decls = field_decls.clone();

        if let Some(fields) = fields {
            // Check whether all fields are covered.
            let missing_fields =
                self.check_missing_or_undeclared_fields(struct_name, &field_decls, fields)?;
            if let Some(dotdot) = dotdot {
                for uncovered_field in missing_fields {
                    if let Some(field_data) = field_decls.get(&uncovered_field) {
                        let field_ty = field_data.ty.instantiate(&inst);
                        let expected_field_ty = if let Some(kind) = ref_expected {
                            Type::Reference(kind, Box::new(field_ty.clone()))
                        } else {
                            field_ty.clone()
                        };
                        let lvalue = EA::wild_card(dotdot.loc);
                        let translated = self.translate_lvalue(
                            &lvalue,
                            &expected_field_ty,
                            expected_order,
                            match_locals,
                            false,
                            context,
                        );
                        args.insert(field_data.offset, translated);
                    }
                }
            } else {
                self.report_missing_fields(&missing_fields, loc)
            }
            // Translate fields
            for (_, name, (_, value)) in fields.iter() {
                let field_name = self.symbol_pool().make(name);
                if let Some(field_data) = field_decls.get(&field_name) {
                    let field_ty = field_data.ty.instantiate(&inst);
                    let expected_field_ty = if let Some(kind) = ref_expected {
                        Type::Reference(kind, Box::new(field_ty.clone()))
                    } else {
                        field_ty.clone()
                    };
                    let translated = self.translate_lvalue(
                        value,
                        &expected_field_ty,
                        expected_order,
                        match_locals,
                        false,
                        context,
                    );
                    args.insert(field_data.offset, translated);
                }
            }
        } else {
            let expected_args = if variant.is_some() {
                field_decls.len()
            } else {
                // For structs need to account for the dummy field added by v1 compiler
                field_decls
                    .iter()
                    .filter(|d| d.0 != &self.parent.dummy_field_name())
                    .count()
            };
            if expected_args != 0 {
                self.error(
                    loc,
                    &format!("no arguments provided for pack, expected {}", expected_args),
                )
            }
        }

        let mut args = args
            .into_iter()
            .sorted_by_key(|(i, _)| *i)
            .map(|(_, value)| value)
            .collect_vec();
        if variant.is_none() && args.is_empty() {
            // The v1 move compiler inserts a dummy field with the value of false
            // for structs with no fields. We simulate this here for now.
            let id = self.new_node_id_with_type_loc(&Type::new_prim(PrimitiveType::Bool), loc);
            args.push(Pattern::Wildcard(id))
        }

        let struct_id = module_id.qualified_inst(id, inst);
        let node_ty = if let Some(kind) = ref_expected {
            Type::Reference(kind, Box::new(struct_id.to_type()))
        } else {
            struct_id.to_type()
        };
        let node_id = self.new_node_id_with_type_loc(&node_ty, loc);
        Some(Pattern::Struct(node_id, struct_id, variant, args))
    }

    /// Translates a constructor name based on the given module access and
    /// optional generic type arguments, using the expected_type for name
    /// resolution.
    fn translate_constructor_name(
        &mut self,
        expected_type: &Type,
        expected_order: WideningOrder,
        context: &ErrorMessageContext,
        loc: &Loc,
        maccess: &EA::ModuleAccess,
        generics: &Option<Vec<EA::Type>>,
    ) -> Option<(QualifiedInstId<StructId>, Option<Symbol>)> {
        let expected_type = self.subs.specialize(expected_type).drop_reference();

        let (struct_name, variant, struct_entry) =
            self.resolve_struct_access(&expected_type, maccess, true)?;

        // Resolve type instantiation.
        let name_loc = self.to_loc(&maccess.loc);
        let instantiation = self.make_instantiation_or_report(
            &name_loc,
            true,
            struct_name.symbol,
            &struct_entry.type_params,
            generics,
        )?;

        // Verify type derived from reference with expected type.
        let struct_id = struct_entry
            .module_id
            .qualified_inst(struct_entry.struct_id, instantiation);
        let ty = struct_id.to_type();
        let ty = self.check_type_with_order(expected_order, loc, &ty, &expected_type, context);
        // Convert the unified type back to struct id
        let mut struct_id = struct_id;
        if let Type::Struct(_, _, types) = ty {
            struct_id.inst = types;
        }

        Some((struct_id, variant))
    }

    fn resolve_struct_access(
        &mut self,
        expected_type: &Type,
        maccess: &EA::ModuleAccess,
        report_error: bool,
    ) -> Option<(QualifiedSymbol, Option<Symbol>, StructEntry)> {
        // Determine whether expected type is known to have variants (at this
        // point during inference). If so, they are used for name resolution.
        let variant_struct_info = if let Type::Struct(mid, sid, _) = expected_type {
            let entry = self.parent.parent.lookup_struct_entry(mid.qualified(*sid));
            if let StructLayout::Variants(variants) = &entry.layout {
                Some((
                    entry,
                    variants.iter().map(|v| v.name).collect::<BTreeSet<_>>(),
                ))
            } else {
                None
            }
        } else {
            None
        };

        // Resolve reference to struct.
        let struct_name_loc = self.to_loc(&maccess.loc);
        let (struct_name, variant, struct_entry) = match (&maccess.value, variant_struct_info) {
            (EA::ModuleAccess_::Name(name), Some((struct_entry, _variants))) => {
                // Simple name and we could infer from expected type that it is a struct with
                // variants.
                let variant = self.symbol_pool().make(name.value.as_str());
                let struct_name = self
                    .parent
                    .parent
                    .get_struct_name(struct_entry.module_id.qualified(struct_entry.struct_id));
                (struct_name.clone(), Some(variant), struct_entry.clone())
            },
            _ => {
                let (struct_name, variant) =
                    self.parent.module_access_to_qualified_with_variant(maccess);
                let struct_name_loc = self.to_loc(&maccess.loc);
                let struct_entry = if report_error {
                    self.get_struct_report_undeclared(&struct_name, &struct_name_loc)?
                } else {
                    self.parent.parent.struct_table.get(&struct_name).cloned()?
                };

                (struct_name, variant, struct_entry)
            },
        };
        if let Some(variant) = variant.filter(|_| report_error) {
            if !self.check_variant_declared(&struct_name, &struct_entry, &struct_name_loc, variant)
            {
                return None;
            }
        }
        Some((struct_name, variant, struct_entry))
    }

    fn new_error_pat(&mut self, loc: &Loc) -> Pattern {
        let fresh_var = self.fresh_type_var();
        let id = self.new_node_id_with_type_loc(&fresh_var, loc);
        Pattern::Error(id)
    }

    pub fn translate_value_free(
        &mut self,
        v: &EA::Value,
        context: &ErrorMessageContext,
    ) -> Option<(Value, Type)> {
        let tvar = self.fresh_type_var();
        self.translate_value(v, &tvar, context)
    }

    pub fn translate_value(
        &mut self,
        v: &EA::Value,
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> Option<(Value, Type)> {
        let loc = self.to_loc(&v.loc);
        match &v.value {
            EA::Value_::Address(addr) => {
                // TODO: revisit resolution of symbolic addresses now that we support them in
                // the model AST. For now, this just always resolves to a numeric address.
                let account_addr = self.parent.parent.resolve_address(&loc, addr).into_inner();
                let value = Value::Address(Address::Numerical(account_addr));
                let ty = self.check_type(
                    &loc,
                    &Type::new_prim(PrimitiveType::Address),
                    expected_type,
                    context,
                );
                Some((value, ty))
            },
            EA::Value_::U8(x) => self.translate_number(
                &loc,
                BigInt::from_u8(*x).unwrap(),
                Some(PrimitiveType::U8),
                expected_type,
                context,
            ),
            EA::Value_::U16(x) => self.translate_number(
                &loc,
                BigInt::from_u16(*x).unwrap(),
                Some(PrimitiveType::U16),
                expected_type,
                context,
            ),
            EA::Value_::U32(x) => self.translate_number(
                &loc,
                BigInt::from_u32(*x).unwrap(),
                Some(PrimitiveType::U32),
                expected_type,
                context,
            ),
            EA::Value_::U64(x) => self.translate_number(
                &loc,
                BigInt::from_u64(*x).unwrap(),
                Some(PrimitiveType::U64),
                expected_type,
                context,
            ),
            EA::Value_::U128(x) => self.translate_number(
                &loc,
                BigInt::from_u128(*x).unwrap(),
                Some(PrimitiveType::U128),
                expected_type,
                context,
            ),
            EA::Value_::U256(x) => self.translate_number(
                &loc,
                BigInt::from(*x),
                Some(PrimitiveType::U256),
                expected_type,
                context,
            ),
            EA::Value_::I8(x) => self.translate_number(
                &loc,
                BigInt::from_i8(*x).unwrap(),
                Some(PrimitiveType::I8),
                expected_type,
                context,
            ),
            EA::Value_::I16(x) => self.translate_number(
                &loc,
                BigInt::from_i16(*x).unwrap(),
                Some(PrimitiveType::I16),
                expected_type,
                context,
            ),
            EA::Value_::I32(x) => self.translate_number(
                &loc,
                BigInt::from_i32(*x).unwrap(),
                Some(PrimitiveType::I32),
                expected_type,
                context,
            ),
            EA::Value_::I64(x) => self.translate_number(
                &loc,
                BigInt::from_i64(*x).unwrap(),
                Some(PrimitiveType::I64),
                expected_type,
                context,
            ),
            EA::Value_::I128(x) => self.translate_number(
                &loc,
                BigInt::from_i128(*x).unwrap(),
                Some(PrimitiveType::I128),
                expected_type,
                context,
            ),
            EA::Value_::I256(x) => self.translate_number(
                &loc,
                BigInt::from(*x),
                Some(PrimitiveType::I256),
                expected_type,
                context,
            ),
            EA::Value_::InferredNegNum(x) => {
                self.translate_number(&loc, BigInt::from(*x), None, expected_type, context)
            },
            EA::Value_::InferredNum(x) => {
                self.translate_number(&loc, BigInt::from(*x), None, expected_type, context)
            },
            EA::Value_::Bool(x) => Some((Value::Bool(*x), Type::new_prim(PrimitiveType::Bool))),
            EA::Value_::Bytearray(x) => {
                let ty = Type::Vector(Box::new(Type::new_prim(PrimitiveType::U8)));
                Some((Value::ByteArray(x.clone()), ty))
            },
        }
    }

    /// Translate a number.
    fn translate_number(
        &mut self,
        loc: &Loc,
        value: BigInt,
        requested_type: Option<PrimitiveType>,
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> Option<(Value, Type)> {
        // First determine the type of the number.
        let mut possible_types = if let Some(requested) = requested_type {
            // The type of the constant is explicit (e.g. `0u64`)
            vec![requested]
        } else if expected_type.is_number() {
            // The type of the constant is implicit (e.g. `0`) but the expected type
            // determines it
            match expected_type {
                Type::Primitive(x) => vec![*x],
                _ => unreachable!("not primitive"),
            }
        } else if self.is_spec_mode() {
            // In specification mode, use I256 or U256. Record the location so
            // the prover can distinguish this default from an explicit suffix.
            let mut defaulted = self
                .env()
                .get_extension::<crate::model::SpecDefaultedNumLocs>()
                .map(|x| (*x).clone())
                .unwrap_or_default();
            defaulted.0.insert(loc.clone());
            self.env().set_extension(defaulted);
            if value < BigInt::zero() {
                vec![PrimitiveType::I256]
            } else {
                vec![PrimitiveType::U256]
            }
        } else {
            // Infer the possible types from the value
            PrimitiveType::possible_int_types(value.clone())
        };
        let ty = if possible_types.len() == 1 {
            let actual_type = possible_types.pop().unwrap();
            self.check_range(loc, actual_type, value.clone());
            Type::Primitive(actual_type)
        } else {
            // Multiple possible types, need to be expressed by a constraint. Note the range
            // check is not needed in this case since the possible types are derived from the
            // value
            self.fresh_type_var_constr(
                loc.clone(),
                WideningOrder::RightToLeft, // since we use the type on the lhs below
                Constraint::SomeNumber(possible_types.into_iter().collect()),
            )
        };
        let ty = self.check_type(loc, &ty, expected_type, context);

        if ty.is_signed_int()
            && !self
                .env()
                .language_version()
                .is_at_least(LanguageVersion::V2_3)
        {
            self.error(
                loc,
                "signed integer types are not supported in language versions prior to 2.3",
            );
            None
        } else {
            Some((Value::Number(value), ty))
        }
    }

    /// Check whether value fits into primitive type, report error if not.
    fn check_range(&mut self, loc: &Loc, ty: PrimitiveType, value: BigInt) {
        let max = ty.get_max_value().unwrap_or(value.clone());
        let min = ty.get_min_value().unwrap_or(value.clone());
        if value < min || value > max {
            let tcx = self.type_display_context();
            self.error(
                loc,
                &format!(
                    "constant does not fit into `{}`",
                    Type::new_prim(ty).display(&tcx),
                ),
            );
        }
    }

    fn translate_fun_call(
        &mut self,
        expected_type: &Type,
        loc: &Loc,
        kind: CallKind,
        maccess: &Spanned<EA::ModuleAccess_>,
        generics: &Option<Vec<EA::Type>>,
        args: &[&EA::Exp],
        context: &ErrorMessageContext,
    ) -> ExpData {
        debug_assert!(matches!(kind, CallKind::Regular | CallKind::Receiver));

        // Handle some special cases.
        if let Some(value) = self.translate_fun_call_special_cases(
            expected_type,
            loc,
            kind,
            maccess,
            generics,
            args,
            context,
        ) {
            return value;
        }

        // Treat this as a call to a global function.
        let (no_variant, maccess) = self.parent.check_no_variant_and_convert_maccess(maccess);
        if !no_variant {
            return self.new_error_exp();
        }
        let (module_name, name, _) = self.parent.module_access_to_parts(&maccess);

        // Process `old(E)` scoping
        let is_old =
            self.is_spec_mode() && module_name.is_none() && name == self.parent.parent.old_symbol();
        if is_old {
            match self.old_status {
                OldExpStatus::NotSupported => {
                    self.error(loc, "`old(..)` expression not allowed in this context");
                },
                OldExpStatus::InsideOld => {
                    self.error(loc, "`old(..old(..)..)` not allowed");
                },
                OldExpStatus::OutsideOld => {
                    self.old_status = OldExpStatus::InsideOld;
                },
            }
        }

        let result = self.translate_call(
            loc,
            &self.to_loc(&maccess.loc),
            kind,
            &module_name,
            name,
            generics,
            args,
            expected_type,
            context,
        );

        if is_old && self.old_status == OldExpStatus::InsideOld {
            self.old_status = OldExpStatus::OutsideOld;
        }
        result
    }

    /// Checks whether the given name can be resolved to a struct or struct variant
    fn can_resolve_to_struct(&mut self, expected_type: &Type, maccess: &EA::ModuleAccess) -> bool {
        (maccess.value.is_valid_struct_constant_or_schema_name()
            || ModuleBuilder::is_variant(maccess))
            && self
                .resolve_struct_access(expected_type, maccess, false)
                .is_some()
    }

    fn translate_fun_call_special_cases(
        &mut self,
        expected_type: &Type,
        loc: &Loc,
        kind: CallKind,
        maccess: &Spanned<EA::ModuleAccess_>,
        generics: &Option<Vec<EA::Type>>,
        args: &[&EA::Exp],
        context: &ErrorMessageContext,
    ) -> Option<ExpData> {
        // The below things must happen in the given order. Some are omitted depending
        // on `ExpTranslatorMode`.

        if kind == CallKind::Receiver {
            // No special cases currently for receiver notation
            return None;
        }

        // handles call of struct/variant with positional fields
        let expected_type = &self.subs.specialize(expected_type);
        if self.can_resolve_to_struct(expected_type, maccess) {
            // translates StructName(e0, e1, ...) to pack<StructName> { 0: e0, 1: e1, ... }
            let fields: EA::Fields<_> =
                EA::Fields::maybe_from_iter(args.iter().enumerate().map(|(i, &arg)| {
                    let field_name = move_symbol_pool::Symbol::from(i.to_string());
                    let loc = arg.loc;
                    let field = PA::Field(Spanned::new(loc, field_name));
                    (field, (i, arg.clone()))
                }))
                .expect("duplicate keys");
            return self
                .translate_pack(
                    loc,
                    maccess,
                    generics,
                    Some(&fields),
                    expected_type,
                    context,
                    true,
                )
                .or_else(|| Some(self.new_error_exp()));
        }

        // Check for builtin specification functions.
        if self.is_spec_mode() {
            if let EA::ModuleAccess_::Name(n) = &maccess.value {
                if n.value.as_str() == "update_field" {
                    return Some(self.translate_update_field(expected_type, loc, generics, args));
                }
            }
        }
        if let EA::ModuleAccess_::Name(n) = &maccess.value {
            let sym = self.symbol_pool().make(&n.value);
            let is_inline = self.fun_is_inline;

            // Check whether this is an Invoke on a function value.
            if let Some(entry) = self.lookup_local(sym, false) {
                // Add constraint on expected function type of local.
                let sym_ty = entry.type_.clone();
                // Check whether this is the parameter of an inline function. Depending on this,
                // variance will be set.
                let is_inline_fun_param = is_inline && entry.temp_index.is_some();
                let (arg_types, args) = self.translate_exp_list(args);
                self.add_constraint_and_report(
                    loc,
                    context,
                    &sym_ty,
                    self.type_variance_if_inline(is_inline_fun_param),
                    Constraint::SomeFunctionValue(Type::tuple(arg_types), expected_type.clone()),
                    None,
                );

                let local_id = self.new_node_id_with_type_loc(&sym_ty, &self.to_loc(&n.loc));
                let local_var = ExpData::LocalVar(local_id, sym);
                let id = self.new_node_id_with_type_loc(expected_type, loc);
                return Some(ExpData::Invoke(id, local_var.into_exp(), args));
            }

            if self.is_spec_mode() {
                // Check whether this is invoking a function pointer which has been inlined.
                if let Some((remapped_sym, preset_args)) = self.fun_ptrs_table.get(&sym).cloned() {
                    // look-up the function
                    let spec_fun_sym = QualifiedSymbol {
                        module_name: self.parent.module_name.clone(),
                        symbol: remapped_sym,
                    };
                    let fun_entry = match self.parent.parent.fun_table.get(&spec_fun_sym) {
                        None => {
                            self.error(
                                loc,
                                &format!(
                                    "Unable to find function from lifted \
                                    lambda: {} (for parameter {})",
                                    remapped_sym.display(self.symbol_pool()),
                                    sym.display(self.symbol_pool())
                                ),
                            );
                            return Some(self.new_error_exp());
                        },
                        Some(entry) => entry.clone(),
                    };

                    // the preset arguments always appears in front
                    let mut full_arg_types = vec![];
                    let mut full_arg_exprs = vec![];
                    for arg_sym in preset_args {
                        let entry = self
                            .lookup_local(arg_sym, false)
                            .expect("preset argument should be a valid local variable");

                        let arg_type = entry.type_.clone();
                        let arg_temp_index = entry
                            .temp_index
                            .expect("preset argument should be a valid local temporary variable");

                        let arg_id = self.new_node_id_with_type_loc(&arg_type, loc);
                        let arg_exp = ExpData::Temporary(arg_id, arg_temp_index).into_exp();
                        full_arg_exprs.push(arg_exp);
                        full_arg_types.push(arg_type);
                    }

                    // lambda variables appears in the back
                    let (mut arg_types, mut args) = self.translate_exp_list(args);
                    full_arg_types.append(&mut arg_types);
                    full_arg_exprs.append(&mut args);

                    // type checking
                    let return_type_error =
                        self.check_type(loc, &fun_entry.result_type, expected_type, context)
                            == Type::Error;

                    if full_arg_types.len() != fun_entry.params.len() {
                        self.error(
                            loc,
                            &format!(
                                "Parameter number mismatch on calling a spec function from lifted lambda: {},",
                                remapped_sym.display(self.symbol_pool())
                            ),
                        );
                        return Some(self.new_error_exp());
                    }
                    let param_type_error = full_arg_types
                        .iter()
                        .zip(fun_entry.params.iter().map(|p| &p.1))
                        .any(|(actual_ty, expected_ty)| {
                            self.check_type(
                                loc,
                                expected_ty,
                                actual_ty,
                                &ErrorMessageContext::Argument,
                            ) == Type::Error
                        });
                    if return_type_error || param_type_error {
                        return Some(self.new_error_exp());
                    }

                    // construct the call
                    let call_exp_id = self.new_node_id_with_type_loc(expected_type, loc);
                    return Some(ExpData::Call(
                        call_exp_id,
                        Operation::MoveFunction(fun_entry.module_id, fun_entry.fun_id),
                        full_arg_exprs,
                    ));
                }
            }
        }
        None
    }

    /// Translates an expression without any known type expectation. This creates a fresh type
    /// variable and passes this in as expected type, then returns a pair of this type and the
    /// translated expression.
    pub fn translate_exp_free(&mut self, exp: &EA::Exp) -> (Type, ExpData) {
        let tvar = self.fresh_type_var();
        let exp_out = self.translate_exp(exp, &tvar);
        let tsub = self.subs.specialize(&tvar);
        (tsub, exp_out)
    }

    /// Translates a sequence expression.
    pub fn translate_seq(
        &mut self,
        loc: &Loc,
        seq: &EA::Sequence,
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        let items = seq.iter().collect_vec();
        let seq_exp = self.translate_seq_recursively(loc, &items, expected_type, context);
        if seq_exp.is_directly_borrowable() {
            // Avoid unwrapping a borrowable item, in case context is a `Borrow`.
            let node_id = self.new_node_id_with_type_loc(expected_type, loc);
            ExpData::Sequence(node_id, vec![seq_exp.into_exp()])
        } else {
            seq_exp
        }
    }

    fn new_unit_exp(&mut self, loc: &Loc) -> ExpData {
        let node_id = self.new_node_id_with_type_loc(&Type::unit(), loc);
        ExpData::Sequence(node_id, vec![])
    }

    fn translate_seq_recursively(
        &mut self,
        loc: &Loc,
        items: &[&EA::SequenceItem],
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        if items.is_empty() {
            self.require_impl_language(loc);
            self.check_type(loc, &Type::unit(), expected_type, context);
            self.new_unit_exp(loc)
        } else {
            use EA::SequenceItem_::*;
            let item = items[0];
            match &item.value {
                Bind(lvlist, _) | Declare(lvlist, _) => {
                    // Determine type and binding for this declaration
                    let (ty, order, binding) = match &item.value {
                        Bind(_, exp) => {
                            let (ty, exp) = self.translate_exp_free(exp);
                            // expression type is widened to pattern type
                            (ty, WideningOrder::RightToLeft, Some(exp.into_exp()))
                        },
                        Declare(_, Some(ty)) => {
                            // pattern type is widened to declared type
                            (self.translate_type(ty), WideningOrder::LeftToRight, None)
                        },
                        Declare(_, None) => {
                            (self.fresh_type_var(), WideningOrder::LeftToRight, None)
                        },
                        _ => unreachable!(),
                    };
                    // Translate the lhs lvalue list into a pattern
                    let pat = self.translate_lvalue_list(
                        lvlist,
                        &ty,
                        order,
                        false, /*match_locals*/
                        false, /*allow_wildcard_for_tuple*/
                        if binding.is_some() {
                            &ErrorMessageContext::Binding
                        } else {
                            // this is like `let x: T;` and better goes along with the annotation context
                            &ErrorMessageContext::TypeAnnotation
                        },
                    );
                    // Declare the variables in the pattern
                    self.enter_scope();
                    self.define_locals_of_pat(&pat);
                    // Translate the rest of the sequence, if there is any
                    let rest = if items.len() == 1 {
                        // If the bind item has no successor, assume an empty block.
                        self.require_impl_language(loc);
                        self.check_type(loc, expected_type, &Type::unit(), context);
                        self.new_unit_exp(loc)
                    } else {
                        self.translate_seq_recursively(loc, &items[1..], expected_type, context)
                    };
                    // Return result
                    self.exit_scope();
                    self.new_bind_exp(loc, pat, binding, rest.into_exp())
                },
                Seq(_) if items.len() > 1 => {
                    self.translate_seq_items(loc, items, expected_type, context)
                },
                Seq(exp) => self.translate_exp_in_context(exp, expected_type, context),
            }
        }
    }

    fn translate_seq_items(
        &mut self,
        loc: &Loc,
        items: &[&EA::SequenceItem],
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        // This is an actual impl language sequence `s;rest`.
        self.require_impl_language(loc);
        let mut exps = vec![];
        let mut k = 0;
        while k < items.len() - 1 {
            use EA::SequenceItem_::*;
            if let Seq(exp) = &items[k].value {
                // There is an item after this one, so the value can be dropped. The default
                // type of the expression is `()`.
                let exp_loc = self.to_loc(&exp.loc);
                let var = self.fresh_type_var_idx();
                let item_type = Type::Var(var);
                let exp = self.translate_exp(exp, &item_type);
                let item_type = self.subs.specialize(&item_type);
                if self.subs.is_free_var_without_constraints(&item_type) {
                    // If this is a totally unbound item, assign default unit type.
                    self.add_constraint(
                        &exp_loc,
                        &Type::Var(var),
                        self.type_variance(),
                        WideningOrder::LeftToRight,
                        Constraint::WithDefault(Type::unit()),
                        Some(ConstraintContext::inferred()),
                    )
                    .expect("success on fresh var");
                }
                if let ExpData::Sequence(_, mut es) = exp {
                    exps.append(&mut es);
                } else {
                    exps.push(exp.into_exp());
                }
            } else {
                break;
            }
            k += 1;
        }
        let rest = self.translate_seq_recursively(loc, &items[k..], expected_type, context);
        exps.push(rest.into_exp());
        let id = self.new_node_id_with_type_loc(expected_type, loc);
        ExpData::Sequence(id, exps)
    }

    /// Create binding expression.
    fn new_bind_exp(
        &mut self,
        loc: &Loc,
        pat: Pattern,
        binding: Option<Exp>,
        body: Exp,
    ) -> ExpData {
        // The type of the result is the type of the body
        let ty = self.get_node_type(body.node_id());
        let id = self.new_node_id_with_type_loc(&ty, loc);
        ExpData::Block(id, pat, binding, body)
    }

    /// Translates a name. Reports an error if the name is not found.
    fn translate_name(
        &mut self,
        loc: &Loc,
        maccess: &EA::ModuleAccess,
        type_args: &Option<Vec<EA::Type>>,
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        let expected_type = &self.subs.specialize(expected_type);
        // Try to resolve as argument-less construction of struct variant
        if self.can_resolve_to_struct(expected_type, maccess) {
            return self
                .translate_pack(loc, maccess, type_args, None, expected_type, context, false)
                .unwrap_or_else(|| self.new_error_exp());
        }

        let global_var_sym = match &maccess.value {
            EA::ModuleAccess_::ModuleAccess(..) => self.parent.module_access_to_qualified(maccess),
            EA::ModuleAccess_::Name(name) => {
                // First try to resolve simple name as local.
                let sym = self.symbol_pool().make(name.value.as_str());
                if let Some(exp) = self.resolve_local(
                    loc,
                    sym,
                    self.old_status == OldExpStatus::InsideOld,
                    expected_type,
                    context,
                ) {
                    if type_args.as_ref().is_some_and(|args| !args.is_empty()) {
                        self.error(
                            loc,
                            &format!(
                                "type arguments cannot be provided for local variable `{}`",
                                name.value.as_str()
                            ),
                        );
                    }
                    return exp;
                }

                // If not found, try to resolve as builtin constant.
                let builtin_sym = self.parent.parent.builtin_qualified_symbol(&name.value);
                if let Some(entry) = self.parent.parent.const_table.get(&builtin_sym).cloned() {
                    if self.is_visible(entry.visibility) {
                        return self.translate_constant(
                            loc,
                            entry,
                            expected_type,
                            context,
                            &builtin_sym,
                        );
                    }
                }
                // If not found, treat as global var in this module.
                self.parent.qualified_by_module(sym)
            },
        };
        if let Some(entry) = self.parent.parent.const_table.get(&global_var_sym).cloned() {
            return self.translate_constant(loc, entry, expected_type, context, &global_var_sym);
        }

        if let Some(entry) = self.parent.parent.spec_var_table.get(&global_var_sym) {
            let empty = vec![];
            let type_args = type_args.as_ref().unwrap_or(&empty);
            if entry.type_params.len() != type_args.len() {
                self.error(
                    loc,
                    &format!(
                        "generic count mismatch (expected {} but found {})",
                        entry.type_params.len(),
                        type_args.len()
                    ),
                );
                return self.new_error_exp();
            }
            let ty = entry.type_.clone();
            let module_id = entry.module_id;
            let instantiation = self.translate_types(type_args.as_slice());
            let ty = ty.instantiate(&instantiation);
            let ty = self.check_type(loc, &ty, expected_type, context);

            // Create expression global<GhostMem>(@0).v which backs up the ghost variable.
            let ghost_mem_id = StructId::new(
                self.parent
                    .parent
                    .env
                    .ghost_memory_name(global_var_sym.symbol),
            );
            let ghost_mem_ty = Type::Struct(module_id, ghost_mem_id, instantiation.clone());
            let zero_addr = ExpData::Value(
                self.new_node_id_with_type_loc(&Type::Primitive(PrimitiveType::Address), loc),
                Value::Address(Address::Numerical(AccountAddress::ZERO)),
            );
            let global_id = self.new_node_id_with_type_loc(&ghost_mem_ty, loc);
            self.set_node_instantiation(global_id, vec![ghost_mem_ty]);
            let global_access = ExpData::Call(global_id, Operation::Global(None), vec![
                zero_addr.into_exp()
            ]);
            let select_id = self.new_node_id_with_type_loc(&ty, loc);
            self.set_node_instantiation(select_id, instantiation);
            return ExpData::Call(
                select_id,
                Operation::Select(
                    module_id,
                    ghost_mem_id,
                    FieldId::new(self.symbol_pool().make("v")),
                ),
                vec![global_access.into_exp()],
            );
        }

        if let Some(entry) = self.parent.parent.fun_table.get(&global_var_sym) {
            if entry.kind == FunctionKind::Inline && !self.in_behavior_pred_target {
                self.error(loc, "inline function cannot be used as a function value");
                return self.new_error_exp();
            }
            let module_id = entry.module_id;
            let fun_id = entry.fun_id;
            let result_type = entry.result_type.clone();
            let type_params = entry.type_params.clone();
            let param_types = entry
                .params
                .iter()
                .map(|param| param.get_type())
                .collect_vec();
            let Some(instantiation) = self.make_instantiation_or_report(
                loc,
                false,
                global_var_sym.symbol,
                &type_params,
                type_args,
            ) else {
                return self.new_error_exp();
            };
            let instantiated_param_types = param_types
                .iter()
                .map(|t| t.instantiate(&instantiation))
                .collect::<Vec<_>>();
            let instantiated_result_type = result_type.instantiate(&instantiation);
            let fun_type = self.fresh_type_var_constr(
                loc.clone(),
                WideningOrder::LeftToRight,
                Constraint::SomeFunctionValue(
                    Type::tuple(instantiated_param_types.clone()),
                    instantiated_result_type.clone(),
                ),
            );
            let fun_type = self.check_type(loc, &fun_type, expected_type, context);

            let id = self.env().new_node(loc.clone(), fun_type.clone());
            self.env().set_node_instantiation(id, instantiation.clone());

            // Special-case handling for functions that are bytecode instructions in the
            // `std::vector` module. The Move VM cannot dispatch a closure to a function that
            // has been lowered to a bytecode primitive, so for runtime contexts we wrap the
            // reference in a lambda the file-format generator can compile. Spec contexts are
            // exempt: the prover's behavioural predicates work directly off the function's
            // declared semantics, and the Boogie backend already emits a procedure for native
            // vector intrinsics.
            if !self.is_spec_mode()
                && global_var_sym.module_name.addr() == &self.env().get_stdlib_address()
                && global_var_sym.module_name.name() == self.symbol_pool().make(VECTOR_MODULE)
            {
                let function_name = global_var_sym
                    .symbol
                    .display(self.symbol_pool())
                    .to_string();
                if VECTOR_FUNCS_WITH_BYTECODE_INSTRS.contains(&function_name.as_str()) {
                    return self.translate_special_function_name(
                        module_id,
                        fun_id,
                        loc,
                        id,
                        instantiated_param_types,
                        instantiated_result_type,
                        instantiation,
                    );
                }
            }

            return ExpData::Call(
                id,
                Operation::Closure(module_id, fun_id, ClosureMask::empty()),
                vec![],
            );
        }

        // If a qualified name is not explicitly specified, do not print it out
        let qualified_display = if let EA::ModuleAccess_::ModuleAccess(..) = maccess.value {
            global_var_sym.display(self.env())
        } else {
            global_var_sym.display_simple(self.env())
        };
        self.error(loc, &format!("undeclared `{}`", qualified_display));

        self.new_error_exp()
    }

    /// Translates a special function name, such as `std::vector::empty`, for which
    /// there is no corresponding function definition in the module, and so a closure
    /// cannot directly refer to it.
    /// Instead, we wrap such names in a lambda. Eg., say there is a special function
    /// `fun foo(x: T1, y: T2)`, then then expression `foo` --> `|p__0, p__1| foo(p__0, p__1)`.
    fn translate_special_function_name(
        &mut self,
        module_id: ModuleId,
        fun_id: FunId,
        loc: &Loc,
        id: NodeId,
        instantiated_param_types: Vec<Type>,
        instantiated_result_type: Type,
        instantiation: Vec<Type>,
    ) -> ExpData {
        let (params, args): (Vec<_>, Vec<_>) = instantiated_param_types
            .iter()
            .enumerate()
            .map(|(i, param_ty)| {
                let symbol = self.symbol_pool().make(format!("p__{}", i).as_str());
                let param_id = self.new_node_id_with_type_loc(param_ty, loc);
                let arg_id = self.new_node_id_with_type_loc(param_ty, loc);
                (
                    Pattern::Var(param_id, symbol),
                    ExpData::LocalVar(arg_id, symbol).into_exp(),
                )
            })
            .unzip();
        let pattern = if params.len() == 1 {
            // to mimic what happens when translating a lambda
            params[0].clone()
        } else {
            let pattern_id =
                self.new_node_id_with_type_loc(&Type::Tuple(instantiated_param_types), loc);
            Pattern::Tuple(pattern_id, params)
        };
        let body_id = self.new_node_id_with_type_loc(&instantiated_result_type, loc);
        self.set_node_instantiation(body_id, instantiation);
        let body =
            ExpData::Call(body_id, Operation::MoveFunction(module_id, fun_id), args).into_exp();
        ExpData::Lambda(id, pattern, body, LambdaCaptureKind::Default, None)
    }

    /// Translates a constant reference. Same-module/spec accesses emit the value
    /// directly; cross-module impl access emits a `const$NAME` accessor call.
    /// Rejects two cases here (the rest go through `function_checker`): private
    /// cross-module access, and pre-V2.4 cross-module access — in both cases the
    /// accessor isn't injected.
    fn translate_constant(
        &mut self,
        loc: &Loc,
        entry: ConstEntry,
        expected_type: &Type,
        context: &ErrorMessageContext,
        sym: &QualifiedSymbol,
    ) -> ExpData {
        let is_cross_module = sym.module_name != self.parent.module_name
            && sym.module_name != ModuleName::builtin_module(self.env());
        if self.mode != ExpTranslationMode::Spec && is_cross_module {
            // Private const: reject. Also covers pre-V2.4 since non-private const
            // syntax is gated to V2.4+.
            if entry.move_visibility == Visibility::Private {
                self.error(
                    loc,
                    &format!(
                        "constant `{}` cannot be used here because it is private to the module `{}`",
                        sym.display_full(self.env()),
                        sym.module_name.display_full(self.env()),
                    ),
                );
                return self.new_error_exp();
            }
            // Defensive: non-private cross-module ref pre-V2.4 — the accessor
            // wasn't injected, so a `Call(const$NAME)` would not resolve.
            let lang_version = self.parent.parent.env.language_version();
            if !lang_version.language_version_for_public_const() {
                self.error(
                    loc,
                    &format!(
                        "constant `{}` cannot be used here due to visibility constraints",
                        sym.display_full(self.env()),
                    ),
                );
                return self.new_error_exp();
            }
            // A const initializer cannot contain a function call; catch the
            // cross-module case here for a targeted message instead of the
            // generic "Invalid call or operation in constant" from constant
            // folding. (`constant_use_context` also fires for function bodies,
            // so match on `Constant` specifically.)
            if matches!(self.constant_use_context, Some(UserId::Constant(_))) {
                self.error(
                    loc,
                    &format!(
                        "cross-module constant `{}` cannot be used in another constant's initializer",
                        sym.display_full(self.env()),
                    ),
                );
                return self.new_error_exp();
            }
        }
        // Track usage here: same-module constants are replaced by values during translation
        // and would be invisible to a post-pass.
        if let Some(user_id) = &self.constant_use_context {
            self.track_constant_usage(loc, sym, user_id.clone());
        }
        let ConstEntry { ty, value, .. } = entry;
        let ty = self.check_type(loc, &ty, expected_type, context);
        let id = self.new_node_id_with_type_loc(&ty, loc);
        if self.mode != ExpTranslationMode::Spec && is_cross_module {
            // Cross-module in impl mode: call the `const$NAME` accessor.
            let module_id = self
                .env()
                .find_module(&sym.module_name)
                .expect("defining module must exist when cross-module access is permitted")
                .get_id();
            let accessor_name = format!(
                "{}{}{}",
                move_core_types::language_storage::CONST,
                move_core_types::language_storage::DOLLAR_SIGN_DELIMITER,
                self.env().symbol_pool().string(sym.symbol)
            );
            let accessor_sym = self.env().symbol_pool().make(&accessor_name);
            let fun_id = crate::model::FunId::new(accessor_sym);
            ExpData::Call(id, Operation::MoveFunction(module_id, fun_id), vec![])
        } else {
            // Same-module or spec mode: inline the value as before.
            ExpData::Value(id, value)
        }
    }

    fn track_constant_usage(&mut self, loc: &Loc, const_sym: &QualifiedSymbol, user_id: UserId) {
        if let Some(const_entry) = self.parent.parent.const_table.get_mut(const_sym) {
            const_entry.users.insert(user_id);
        } else {
            self.parent.parent.env.diag(
                Severity::Bug,
                loc,
                &format!(
                    "constant `{}` not found in const_table while tracking usage",
                    const_sym.display(self.parent.parent.env)
                ),
            );
        }
    }

    fn resolve_local(
        &mut self,
        loc: &Loc,
        sym: Symbol,
        in_old: bool,
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> Option<ExpData> {
        if let Some(entry) = self.lookup_local(sym, in_old) {
            // Make copies of some fields to avoid borrowing issues.
            let oper_opt = entry.operation.clone();
            let index_opt = entry.temp_index;
            let ty = entry.type_.clone();
            let converted_ty = self.check_type(loc, &ty, expected_type, context);
            let id = self.new_node_id_with_type_loc(&converted_ty, loc);
            let ret = if let Some(oper) = oper_opt {
                ExpData::Call(id, oper, vec![]).into_exp()
            } else if let Some(index) = index_opt {
                ExpData::Temporary(id, index).into_exp()
            } else {
                ExpData::LocalVar(id, sym).into_exp()
            };
            let ret = if self.insert_freeze {
                self.try_freeze(expected_type, &ty, ret)
            } else {
                ret
            };
            Some(ret.into())
        } else {
            None
        }
    }

    fn call_to_borrow_global_for_index_op(
        &mut self,
        loc: &Loc,
        resource_ty_exp: &EA::Exp,
        addr_exp: &EA::Exp,
        mutable: bool,
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        fn convert_name_to_type(
            loc: &move_ir_types::location::Loc,
            exp_: EA::Exp_,
        ) -> Option<EA::Type> {
            if let EA::Exp_::Name(m, type_opt) = exp_ {
                Some(EA::Type::new(
                    *loc,
                    EA::Type_::Apply(m, type_opt.unwrap_or(vec![])),
                ))
            } else {
                None
            }
        }
        let type_opt = convert_name_to_type(&resource_ty_exp.loc, resource_ty_exp.clone().value);
        if let Some(ty) = type_opt {
            let name = if mutable {
                self.symbol_pool().make(BORROW_GLOBAL_MUT)
            } else {
                self.symbol_pool().make(BORROW_GLOBAL)
            };
            let result = self.translate_call(
                loc,
                &self.to_loc(&resource_ty_exp.loc),
                CallKind::Regular,
                &Some(self.parent.parent.builtin_module()),
                name,
                &Some(vec![ty]),
                &[addr_exp],
                expected_type,
                context,
            );
            // translate_call may wrap the result in a Freeze node when the
            // expected type is an immutable reference. Set the surface syntax
            // on the inner node so it is attached to the actual operation.
            let target_id = if let ExpData::Call(_, Operation::Freeze(_), args) = &result {
                args[0].node_id()
            } else {
                result.node_id()
            };
            self.env()
                .set_surface_syntax(target_id, SurfaceSyntax::IndexNotation);
            result
        } else {
            self.new_error_exp()
        }
    }

    //TODO: make a Lazy const for mid and fid of vector functions
    fn get_vector_borrow(&self, mutable: bool) -> (Option<ModuleId>, Option<FunId>) {
        let target_str = if mutable {
            "vector::borrow_mut"
        } else {
            "vector::borrow"
        };
        for m in self.env().get_modules() {
            if m.is_std_vector() {
                let mid = m.get_id();
                for f in m.get_functions() {
                    if f.get_full_name_str() == target_str {
                        let fid = f.get_id();
                        return (Some(mid), Some(fid));
                    }
                }
            }
        }
        (None, None)
    }

    fn call_to_vector_borrow_for_index_op(
        &mut self,
        loc: &Loc,
        vec_exp: &EA::Exp,
        idx_exp: &EA::Exp,
        mutable: bool,
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        let inner_ty = if let Type::Reference(_, in_ty) = &expected_type {
            in_ty.as_ref().clone()
        } else {
            expected_type.clone()
        };
        let (ty, _) = self.translate_exp_free(vec_exp);
        let ref_vec_exp_e = if ty.is_reference() {
            vec_exp.clone()
        } else {
            sp(
                vec_exp.loc,
                EA::Exp_::Borrow(mutable, Box::new(vec_exp.clone())),
            )
        };
        let vec_exp_e = self.translate_exp_in_context(
            &ref_vec_exp_e,
            &Type::Reference(
                ReferenceKind::from_is_mut(mutable),
                Box::new(Type::Vector(Box::new(inner_ty.clone()))),
            ),
            context,
        );
        let idx_exp_e =
            self.translate_exp_in_context(idx_exp, &Type::Primitive(PrimitiveType::U64), context);
        if *self.had_errors.borrow() {
            return self.new_error_exp();
        }
        let instantiated_inner = self.subs.specialize(&inner_ty);
        let node_id = self.env().new_node(
            loc.clone(),
            Type::Reference(
                ReferenceKind::from_is_mut(mutable),
                Box::new(instantiated_inner.clone()),
            ),
        );
        self.set_node_instantiation(node_id, vec![inner_ty.clone()]);
        if let (Some(mid), Some(fid)) = self.get_vector_borrow(mutable) {
            self.env()
                .set_surface_syntax(node_id, SurfaceSyntax::IndexNotation);
            let call = ExpData::Call(node_id, Operation::MoveFunction(mid, fid), vec![
                vec_exp_e.into_exp(),
                idx_exp_e.clone().into_exp(),
            ]);
            return call;
        } else {
            // To use index notation in vector module
            let borrow_fun_name = if mutable { BORROW_MUT } else { BORROW };
            if let Some(borrow_symbol) = self
                .parent
                .parent
                .builtin_receiver_functions
                .get(&BuiltinReceiverType::Vector)
                .and_then(|fns| fns.get(&self.env().symbol_pool.make(borrow_fun_name)))
            {
                if let Some(borrow_fun_entry) = self.parent.parent.fun_table.get(borrow_symbol) {
                    let mid = borrow_fun_entry.module_id;
                    let fid = borrow_fun_entry.fun_id;
                    self.env()
                        .set_surface_syntax(node_id, SurfaceSyntax::IndexNotation);
                    return ExpData::Call(node_id, Operation::MoveFunction(mid, fid), vec![
                        vec_exp_e.into_exp(),
                        idx_exp_e.clone().into_exp(),
                    ]);
                }
            }
        }
        self.error(loc, "cannot find vector module");
        self.new_error_exp()
    }

    /// Try to translate a resource or vector Index expression
    fn try_resource_or_vector_index(
        &mut self,
        loc: &Loc,
        target: &EA::Exp,
        index: &EA::Exp,
        context: &ErrorMessageContext,
        ty: &Type,
        mutable: bool,
    ) -> Option<ExpData> {
        let mut call = None;
        if let EA::Exp_::Name(m, _) = &target.value {
            let global_var_sym = match &m.value {
                EA::ModuleAccess_::ModuleAccess(..) => self.parent.module_access_to_qualified(m),
                EA::ModuleAccess_::Name(name) => {
                    let sym = self.symbol_pool().make(name.value.as_str());
                    self.parent.qualified_by_module(sym)
                },
            };
            if self
                .parent
                .parent
                .struct_table
                .contains_key(&global_var_sym)
            {
                if self
                    .parent
                    .parent
                    .struct_table
                    .get(&global_var_sym)
                    .is_some_and(|entry| entry.abilities.has_ability(Ability::Key))
                {
                    call = Some(self.call_to_borrow_global_for_index_op(
                        loc, target, index, mutable, ty, context,
                    ));
                } else {
                    self.error(loc, "resource indexing can only applied to a resource type (a struct type which has key ability)");
                    call = Some(self.new_error_exp());
                }
            } else if self
                .parent
                .parent
                .spec_schema_table
                .contains_key(&global_var_sym)
            {
                self.error(loc, "indexing can only be applied to a vector or a resource type (a struct type which has key ability)");
                call = Some(self.new_error_exp());
            }
        }
        if !self.is_spec_mode() {
            // Translate to vector indexing in impl mode if the target is not a resource or a spec schema
            // spec mode is handled in `translate_index`
            if call.is_none() {
                call =
                    Some(self.call_to_vector_borrow_for_index_op(
                        loc, target, index, mutable, ty, context,
                    ));
            }
        }
        call
    }

    /// Translate an Index expression.
    fn translate_index(
        &mut self,
        loc: &Loc,
        target: &EA::Exp,
        index: &EA::Exp,
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        let index_call_opt = self.try_resource_or_vector_index(
            loc,
            target,
            index,
            context,
            &Type::Reference(ReferenceKind::Immutable, Box::new(expected_type.clone())),
            false,
        );
        if let Some(call) = index_call_opt {
            if !self.is_spec_mode() {
                // if v[i] is on right hand side, need deref to get the value
                let deref_id = self.new_node_id_with_type_loc(expected_type, loc);
                return ExpData::Call(deref_id, Operation::Deref, vec![call.into_exp()]);
            }
            return call;
        }
        // We must concretize the type of index to decide whether this is a slice
        // or not. This is not compatible with full type inference, so we may
        // try to actually represent slicing explicitly in the syntax to fix this.
        // Alternatively, we could leave it to the backend to figure (after full
        // type inference) whether this is slice or index.
        let elem_ty = self.fresh_type_var();
        let vector_ty = Type::Vector(Box::new(elem_ty.clone()));
        let vector_exp = self.translate_exp(target, &vector_ty);
        let (index_ty, ie) = self.translate_exp_free(index);
        let index_ty = self.subs.specialize(&index_ty);
        let (result_t, oper) = if let Type::Primitive(PrimitiveType::Range) = &index_ty {
            (vector_ty, Operation::Slice)
        } else {
            // If this is not (known to be) a range, assume its an index.
            self.check_type(
                loc,
                &index_ty,
                &Type::new_prim(PrimitiveType::Num),
                &ErrorMessageContext::General,
            );
            (elem_ty, Operation::Index)
        };
        let result_t = self.check_type(loc, &result_t, expected_type, context);
        let id = self.new_node_id_with_type_loc(&result_t, loc);
        ExpData::Call(id, oper, vec![vector_exp.into_exp(), ie.into_exp()])
    }

    /// Translate a Dotted expression.
    fn translate_dotted(
        &mut self,
        dotted: &EA::ExpDotted,
        expected_type: &Type,
        index_mutate: bool, // type of reference for type checking of index expression
        context: &ErrorMessageContext,
    ) -> ExpData {
        match &dotted.value {
            EA::ExpDotted_::Exp(e) => {
                if let EA::Exp_::Index(target, index) = &e.value {
                    if let Some(call) = self.try_resource_or_vector_index(
                        &self.to_loc(&e.loc),
                        target,
                        index,
                        context,
                        &Type::Reference(
                            ReferenceKind::from_is_mut(index_mutate),
                            Box::new(expected_type.clone()),
                        ),
                        index_mutate,
                    ) {
                        return call;
                    }
                }
                self.translate_exp_in_context(e, expected_type, context)
            },
            EA::ExpDotted_::Dot(e, n) => {
                let loc = self.to_loc(&dotted.loc);
                let field_name = self.symbol_pool().make(n.value.as_str());

                // Check for variant-qualified field access: expr.Variant.field
                // where `e` is `Dot(base, Variant)` and `Variant` is an enum variant name.
                if let EA::ExpDotted_::Dot(base, variant_n) = &e.value {
                    let variant_sym = self.symbol_pool().make(variant_n.value.as_str());
                    // Translate base with unconstrained type to discover its type
                    let base_ty = self.fresh_type_var();
                    let base_exp = self.translate_dotted(
                        base.as_ref(),
                        &base_ty,
                        index_mutate,
                        &ErrorMessageContext::General,
                    );
                    let base_ty_spec = self.subs.specialize(&base_ty);
                    let base_struct_ty = base_ty_spec.skip_reference();
                    if let Type::Struct(mid, sid, inst) = base_struct_ty.clone() {
                        let qid = mid.qualified_inst(sid, inst);
                        if self
                            .parent
                            .parent
                            .is_variant_name(&qid.to_qualified_id(), variant_sym)
                        {
                            // Name is a variant — look up the field in this variant
                            if let Some((fid, field_ty)) = self
                                .parent
                                .parent
                                .lookup_variant_field_decl(&qid, variant_sym, field_name)
                            {
                                let result_ty =
                                    self.check_type(&loc, &field_ty, expected_type, context);
                                let id = self.new_node_id_with_type_loc(&result_ty, &loc);
                                self.set_node_instantiation(id, vec![base_ty_spec]);
                                return ExpData::Call(
                                    id,
                                    Operation::SelectVariants(mid, sid, vec![fid]),
                                    vec![base_exp.into_exp()],
                                );
                            }
                            // Variant exists but field doesn't
                            self.error(
                                &loc,
                                &format!(
                                    "field `{}` not found in variant `{}` of `{}`",
                                    field_name.display(self.symbol_pool()),
                                    variant_sym.display(self.symbol_pool()),
                                    base_ty_spec.display(&self.type_display_context()),
                                ),
                            );
                            return self.new_error_exp();
                        }
                        // Not a variant name — fall through to normal field access
                    }
                    // Base type not resolved or not an enum with this variant —
                    // fall through to normal processing (re-translates inner expression
                    // with proper field constraints).
                }

                // Normal field access
                let constraint = Constraint::SomeStruct(
                    [(field_name, expected_type.clone())].into_iter().collect(),
                );
                let ty =
                    self.fresh_type_var_constr(loc.clone(), WideningOrder::RightToLeft, constraint);
                let exp = self.translate_dotted(
                    e.as_ref(),
                    &ty,
                    index_mutate,
                    &ErrorMessageContext::General,
                );
                let id = self.new_node_id_with_type_loc(expected_type, &loc);
                self.set_node_instantiation(id, vec![ty.clone()]);
                let oper = if let Type::Struct(mid, sid, _) = self.subs.specialize(&ty) {
                    // Struct known at this point
                    self.create_select_oper(&loc, &mid.qualified(sid), field_name)
                } else {
                    // Create a placeholder for later resolution.
                    self.placeholder_map
                        .insert(id, ExpPlaceholder::FieldSelectInfo {
                            struct_ty: ty,
                            field_name,
                        });
                    Operation::NoOp
                };
                ExpData::Call(id, oper, vec![exp.into_exp()])
            },
        }
    }

    /// Creates a select operation for the given field name, the kind depending on whether
    /// variant fields or struct fields are selected.
    fn create_select_oper(
        &mut self,
        loc: &Loc,
        id: &QualifiedId<StructId>,
        field_name: Symbol,
    ) -> Operation {
        let struct_name = self.parent.parent.get_struct_name(*id);
        // Ghost fields on an otherwise-empty struct are still selectable in
        // spec expressions; only reject empty-struct access when the target
        // is not a declared ghost field.
        if self.is_empty_struct(struct_name)
            && self.lookup_ghost_field_decl(id, field_name).is_none()
        {
            self.error(
                loc,
                &format!(
                    "empty struct `{}` cannot access the field `{}`",
                    struct_name.display(self.env()),
                    field_name.display(self.symbol_pool())
                ),
            );
        }
        let (decls, is_variant) = self.parent.parent.lookup_struct_field_decl(id, field_name);
        if decls.is_empty() && self.lookup_ghost_field_decl(id, field_name).is_some() {
            // Selection of a ghost field in a specification expression.
            return Operation::Select(id.module_id, id.id, FieldId::new(field_name));
        }
        let field_ids = decls
            .into_iter()
            .map(|(variant, _)| {
                if let Some(v) = variant {
                    // Selects a field variant, the id is qualified by the variant name.
                    let pool = self.symbol_pool();
                    FieldId::new(pool.make(&FieldId::make_variant_field_id_str(
                        pool.string(v).as_str(),
                        pool.string(field_name).as_str(),
                    )))
                } else {
                    FieldId::new(field_name)
                }
            })
            .collect_vec();
        if is_variant {
            Operation::SelectVariants(id.module_id, id.id, field_ids)
        } else {
            assert!(field_ids.len() == 1);
            Operation::Select(id.module_id, id.id, field_ids[0])
        }
    }

    /// Translate the builtin function `update_field<generics>(args)`. The first arg must
    /// be a field name, the second the expression to assign the field.
    fn translate_update_field(
        &mut self,
        expected_type: &Type,
        loc: &Loc,
        generics: &Option<Vec<EA::Type>>,
        args: &[&EA::Exp],
    ) -> ExpData {
        if generics.is_some() {
            self.error(loc, "`update_field` cannot have type parameters");
            return self.new_error_exp();
        }
        if args.len() != 3 {
            self.error(loc, "`update_field` requires 3 arguments");
            return self.new_error_exp();
        }
        if let EA::Exp_::Name(
            Spanned {
                value: EA::ModuleAccess_::Name(name),
                ..
            },
            None,
        ) = &args[1].value
        {
            let struct_exp = self.translate_exp(args[0], expected_type);
            let expected_type = &self.subs.specialize(expected_type);
            if let Type::Struct(mid, sid, inst) = self.subs.specialize(expected_type) {
                let field_name = self.symbol_pool().make(name.value.as_str());
                let qid = mid.qualified(sid);
                let (field_decls, _) = self
                    .parent
                    .parent
                    .lookup_struct_field_decl(&qid, field_name);
                let (variant, expected_field_type, is_ghost_field) =
                    if let Some((variant, ty)) = field_decls.into_iter().next() {
                        (variant, ty.instantiate(&inst), false)
                    } else if let Some(ty) = self.lookup_ghost_field_decl(&qid, field_name) {
                        // Ghost fields participate in `update_field(s, f, v)` in
                        // spec expressions — variant-agnostic.
                        (None, ty.instantiate(&inst), true)
                    } else {
                        (None, Type::Error, false) // this error is reported via type unification
                    };
                let constraint = Constraint::SomeStruct(
                    [(field_name, expected_field_type.clone())]
                        .into_iter()
                        .collect(),
                );
                self.add_constraint(
                    loc,
                    expected_type,
                    self.type_variance(),
                    WideningOrder::RightToLeft,
                    constraint,
                    None,
                )
                .unwrap_or_else(|err| {
                    self.report_unification_error(loc, err, &ErrorMessageContext::General)
                });

                // Translate the new value with the field type as the expected type.
                let value_exp = self.translate_exp(args[2], &expected_field_type);
                // Mirror the rejection applied to direct `update s.g = rhs`:
                // bitwise operators lower to bitvector-typed Boogie while
                // ghost integer fields are modeled as unbounded int, so the
                // emitted `$Update` application would be ill-typed.
                if is_ghost_field {
                    let value_check = value_exp.clone().into_exp();
                    if super::module_builder::exp_contains_bitwise_op(&value_check) {
                        self.error(
                            loc,
                            "bitvector expressions (|, &, ^, int2bv) cannot appear in a \
                             ghost field update expression (ghost integer fields are \
                             modeled as mathematical integers)",
                        );
                        return self.new_error_exp();
                    }
                }
                let id = self.new_node_id_with_type_loc(expected_type, loc);
                self.set_node_instantiation(id, vec![expected_type.clone()]);
                // For enum types, use variant-qualified FieldId (like Select does)
                let field_id = if let Some(v) = variant {
                    let pool = self.symbol_pool();
                    FieldId::new(pool.make(&FieldId::make_variant_field_id_str(
                        pool.string(v).as_str(),
                        pool.string(field_name).as_str(),
                    )))
                } else {
                    FieldId::new(field_name)
                };
                ExpData::Call(id, Operation::UpdateField(mid, sid, field_id), vec![
                    struct_exp.into_exp(),
                    value_exp.into_exp(),
                ])
            } else {
                if !matches!(expected_type, Type::Error) {
                    // Not a follow-up of an already reported type error: the
                    // context does not (yet) determine the struct type, e.g.
                    // for an unannotated lambda parameter. Report instead of
                    // producing a silent error expression.
                    self.error(
                        loc,
                        &format!(
                            "cannot determine the struct type of `update_field` from \
                             the context (found `{}`); add a type annotation, e.g. \
                             on an enclosing lambda parameter",
                            expected_type.display(&self.type_display_context())
                        ),
                    );
                }
                self.new_error_exp()
            }
        } else {
            self.error(
                loc,
                "second argument of `update_field` must be a field name",
            );
            self.new_error_exp()
        }
    }

    fn translate_test(
        &mut self,
        loc: &Loc,
        exp: &EA::Exp,
        tys: &[EA::Type],
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        let (exp_ty, exp) = self.translate_exp_free(exp);
        let exp_ty = self.subs.specialize(&exp_ty);
        let mut variants = vec![];
        let mut struct_id = None;
        for ty in tys {
            let ty_loc = self.to_loc(&ty.loc);
            if let EA::Type_::Apply(maccess, generics) = &ty.value {
                // If no type params were given, pass `None` to `translate_constructor_name` to trigger inference;
                // an empty vec means "explicitly no type params".
                // If any were given, pass them through to avoid inferring.
                let generics = (!generics.is_empty()).then_some(generics.clone());
                if let Some((inferred_struct_id, variant)) = self.translate_constructor_name(
                    &exp_ty,
                    WideningOrder::LeftToRight,
                    context,
                    &ty_loc,
                    maccess,
                    &generics,
                ) {
                    if let Some(variant) = variant {
                        // Any time in the loop is the same if type unification succeeds, so
                        // we can take the first
                        struct_id.get_or_insert(inferred_struct_id);
                        variants.push(variant);
                    } else {
                        self.error(
                            &ty_loc,
                            &format!("expected variant of enum type but found type `{}`", ty,),
                        )
                    }
                } else {
                    // Error reported by call to `translate_constructor_name`
                }
            }
        }
        self.check_type(
            loc,
            &Type::new_prim(PrimitiveType::Bool),
            expected_type,
            context,
        );
        if let Some(QualifiedInstId {
            module_id,
            id,
            inst,
        }) = struct_id
        {
            let node_id = self.new_node_id_with_type_loc(expected_type, loc);
            if !inst.is_empty() {
                self.set_node_instantiation(node_id, inst)
            }
            ExpData::Call(
                node_id,
                Operation::TestVariants(module_id, id, variants),
                vec![exp.into_exp()],
            )
        } else {
            // Error report
            self.new_error_exp()
        }
    }

    /// Translates a call, performing overload resolution. Reports an error if the function cannot be found.
    /// This is used to resolve both calls to user functions and builtin operators.
    fn translate_call(
        &mut self,
        loc: &Loc,
        name_loc: &Loc,
        kind: CallKind,
        module: &Option<ModuleName>,
        name: Symbol,
        generics: &Option<Vec<EA::Type>>,
        args: &[&EA::Exp],
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        // Translate arguments: arg_types is needed to do candidate matching.
        let (mut arg_types, mut translated_args) = self.translate_exp_list(args);
        // Special handling of receiver call functions
        if kind == CallKind::Receiver {
            debug_assert!(
                module.is_none(),
                "unexpected qualified name in receiver call"
            );
            debug_assert!(
                !args.is_empty(),
                "receiver call needs to have at least one parameter"
            );
            let receiver_call_opt = self.get_receiver_function(&arg_types[0], name);
            if let Some(receiver_call) = receiver_call_opt {
                if let EA::Exp_::ExpDotted(dotted) = &args[0].value {
                    // we need a special case for the receiver call S[x].f.fun(&mut...)
                    // when the first argument is a dotted expression with index notation:
                    // S[x].y because the reference type is by default set immutable ref
                    if receiver_call.arg_types[0].is_mutable_reference() {
                        let first_arg = self.translate_dotted(
                            dotted,
                            &arg_types[0],
                            true,
                            &ErrorMessageContext::General,
                        );
                        translated_args[0] = first_arg.into_exp();
                    }
                } else if let EA::Exp_::Index(target, index) = &args[0].value {
                    // special case for the receiver call S[x].fun(&...), S[x].fun(&mut...)
                    // so that it behaves the same as (&S[x]).fun(&...), (&mut S[x]).fun(&mut...)
                    if receiver_call.arg_types[0].is_reference() {
                        let index_mutate = receiver_call.arg_types[0].is_mutable_reference();
                        if let Some(first_arg) = self.try_resource_or_vector_index(
                            loc,
                            target,
                            index,
                            &ErrorMessageContext::General,
                            &Type::Reference(
                                ReferenceKind::from_is_mut(index_mutate),
                                Box::new(arg_types[0].clone()),
                            ),
                            index_mutate,
                        ) {
                            translated_args[0] = first_arg.into_exp();
                            arg_types[0] = Type::Reference(
                                ReferenceKind::from_is_mut(index_mutate),
                                Box::new(arg_types[0].clone()),
                            );
                        }
                    }
                }
            }
            return self.translate_receiver_call(
                loc,
                name,
                generics,
                arg_types,
                translated_args,
                expected_type,
                context,
            );
        }
        // Lookup candidates.
        let cand_modules = if let Some(m) = module {
            vec![m.clone()]
        } else {
            // For an unqualified name, resolve it both in this and in the builtin pseudo module.
            vec![
                self.parent.module_name.clone(),
                self.parent.parent.builtin_module(),
            ]
        };
        let mut cands: Vec<AnyFunEntry> = vec![];
        for module_name in cand_modules {
            let full_name = QualifiedSymbol {
                module_name,
                symbol: name,
            };
            // Add spec and builtin functions, filtering for visibility depending on compilation
            // mode
            if let Some(list) = self.parent.parent.spec_fun_table.get(&full_name) {
                cands.extend(list.iter().filter_map(|x| {
                    if self.is_visible(x.visibility) {
                        Some(x.clone().into())
                    } else {
                        None
                    }
                }))
            }
            // Add user function.
            if let Some(entry) = self.parent.parent.fun_table.get(&full_name) {
                cands.push(entry.clone().into())
            }
        }
        if cands.is_empty() {
            let display = self.display_call_target(module, name);
            self.error(loc, &format!("no function named `{}` found", display));
            return self.new_error_exp();
        }

        // Partition candidates in those which matched and which have been outruled.
        let mut outruled = vec![];
        let mut matching = vec![];
        for cand in &cands {
            let (type_params, params, _) = cand.get_signature();
            if params.len() != translated_args.len() {
                outruled.push((
                    cand,
                    None,
                    (
                        ErrorMessageContext::Argument.arity_mismatch(
                            false,
                            translated_args.len(),
                            params.len(),
                        ),
                        vec![],
                        vec![],
                    ),
                ));
                continue;
            }
            // Clone the current substitution, as we are going to modify it for checking validness
            // of this candidate.
            let mut saved_subs = self.subs.clone();

            // Process type instantiation
            let instantiation =
                match self.make_instantiation(name_loc, false, name, generics, type_params) {
                    Err(err) => {
                        outruled.push((
                            cand,
                            err.specific_loc(),
                            err.message_with_hints_and_labels(
                                self,
                                &ErrorMessageContext::TypeArgument,
                            ),
                        ));
                        // Restore substitution and continue with next cand
                        self.subs = saved_subs;
                        continue;
                    },
                    Ok(inst) => inst,
                };
            // If there are any additional type constraints for a builtin function, impose them on
            // the type parameter instantiation.
            if let AnyFunEntry::SpecOrBuiltin(sbf) = cand {
                if let Err(err) =
                    self.add_constraints(name_loc, &instantiation, &sbf.type_param_constraints)
                {
                    outruled.push((
                        cand,
                        err.specific_loc(),
                        err.message_with_hints_and_labels(self, &ErrorMessageContext::General),
                    ));
                    // Restore substitution and continue with next cand
                    self.subs = saved_subs;
                    continue;
                }
            }

            // Remember whether this function has variance in function arguments
            let is_inline =
                matches!(cand, AnyFunEntry::UserFun(f) if f.kind == FunctionKind::Inline);
            let variance = self.type_variance_if_inline(is_inline);

            if cand.is_equality() && self.mode == ExpTranslationMode::Impl {
                if let Err(diag) = self.unify_function_equality_operands(
                    variance,
                    &arg_types[0],
                    &arg_types[1],
                    &params[0].1.instantiate(&instantiation),
                ) {
                    outruled.push((cand, None, diag));
                    // Restore substitution and continue with next cand
                    self.subs = saved_subs;
                    continue;
                }
            }
            // Process arguments
            let mut success = true;
            for (i, arg_ty) in arg_types.iter().enumerate() {
                let instantiated = params[i].1.instantiate(&instantiation);
                let result =
                    self.unify_types(variance, WideningOrder::LeftToRight, arg_ty, &instantiated);
                if let Err(err) = result {
                    let arg_loc = if i < translated_args.len() {
                        Some(
                            self.parent
                                .parent
                                .env
                                .get_node_loc(translated_args[i].node_id()),
                        )
                    } else {
                        None
                    };
                    let context = if matches!(
                        cand.get_operation(),
                        Operation::MoveFunction(..) | Operation::SpecFunction(..)
                    ) {
                        &ErrorMessageContext::Argument
                    } else {
                        &ErrorMessageContext::OperatorArgument
                    };
                    outruled.push((
                        cand,
                        err.specific_loc().or(arg_loc),
                        err.message_with_hints_and_labels(self, context),
                    ));
                    success = false;
                    break;
                }
            }
            // Restore saved substitution and save candidate if valid
            mem::swap(&mut self.subs, &mut saved_subs);
            if success {
                matching.push((cand, saved_subs, instantiation))
            }
        }
        self.prioritize_overloads(&mut matching);
        // Deliver results, reporting errors if there are no or ambiguous matches.
        let args_have_errors = arg_types.iter().any(|t| t == &Type::Error);
        match matching.len() {
            0 => {
                // Only report error if args had no errors.
                if !args_have_errors {
                    self.reduce_outruled(&mut outruled);
                    if outruled.len() == 1 {
                        // If there is only one outruled candidate, directly report the mismatch
                        let (_, alt_loc, (msg, hints, labels)) = outruled.pop().unwrap();
                        self.error_with_notes_and_labels(
                            &alt_loc.unwrap_or_else(|| loc.clone()),
                            &msg,
                            hints,
                            labels,
                        )
                    } else {
                        // Otherwise, if there have been overloads, report those.
                        let display = self.display_call_target(module, name);
                        let notes = outruled
                            .iter()
                            .map(|(cand, _, (msg, _, _))| {
                                format!(
                                    "outruled candidate `{}` ({})",
                                    self.display_call_cand(module, name, cand),
                                    msg
                                )
                            })
                            .collect_vec();
                        self.error_with_notes(
                            loc,
                            &format!("no matching declaration of `{}`", display),
                            notes,
                        );
                    }
                }
                self.new_error_exp()
            },
            1 => {
                let (cand, subs, instantiation) = matching.remove(0);
                let (_, _, result_type) = cand.get_signature();
                let result_type = result_type.instantiate(&instantiation);

                // Commit the candidate substitution to this expression translator.
                self.subs = subs;

                // Check result type against expected type.
                let ty = self.check_type(loc, &result_type, expected_type, context);
                // When the expected type of this call is an immutable reference while the actual return type is mutable
                // the type of the call should be mutable,
                // otherwise, the type info in the bytecode will be incorrect.
                // the freeze operation below will make sure the expression after freeze is immutable
                let id = if result_type.is_mutable_reference() && ty.is_immutable_reference() {
                    if let Type::Reference(_, inner_ty) = ty {
                        self.new_node_id_with_type_loc(
                            &Type::Reference(ReferenceKind::Mutable, inner_ty),
                            loc,
                        )
                    } else {
                        self.new_node_id_with_type_loc(&ty, loc)
                    }
                } else {
                    self.new_node_id_with_type_loc(&ty, loc)
                };
                self.set_node_instantiation(id, instantiation.clone());

                // Map implementation operations to specification ops if compiling function as spec
                // function.
                let oper = match cand.get_operation() {
                    Operation::BorrowGlobal(_) if self.mode != ExpTranslationMode::Impl => {
                        Operation::Global(None)
                    },
                    other => other,
                };

                if let Operation::SpecFunction(module_id, spec_fun_id, _) = oper {
                    // Record the usage of spec function in specs, used later
                    // in spec translator.
                    self.parent
                        .parent
                        .add_used_spec_fun(module_id.qualified(spec_fun_id));
                    self.called_spec_funs.insert((module_id, spec_fun_id));
                }

                let translated_args = self.add_conversions(cand, &instantiation, translated_args);
                let specialized_expected_type = self.subs.specialize(expected_type);

                let call_exp = ExpData::Call(id, oper, translated_args).into_exp();
                // Insert freeze for the return value
                let call_exp = if let (Type::Tuple(ref result_tys), Type::Tuple(expected_tys)) =
                    (result_type.clone(), specialized_expected_type.clone())
                {
                    self.freeze_tuple_exp(&expected_tys, result_tys, call_exp, loc)
                } else {
                    self.try_freeze(&specialized_expected_type, &result_type, call_exp)
                };
                call_exp.into()
            },
            _ => {
                // Only report error if args had no errors.
                if !args_have_errors {
                    let display = self.display_call_target(module, name);
                    let notes = matching
                        .iter()
                        .map(|(cand, _, _)| {
                            format!(
                                "matching candidate `{}`",
                                self.display_call_cand(module, name, cand)
                            )
                        })
                        .collect_vec();
                    self.env().error_with_notes(
                        loc,
                        &format!("ambiguous application of `{}`", display),
                        notes,
                    );
                }
                self.new_error_exp()
            },
        }
    }

    /// Function values are compared at identical types: `==` and `!=` do not widen abilities,
    /// unlike other positions. An operand whose type is still open, such as a lambda without
    /// declared abilities, is fixed to the other operand's type. Mutable references are compared
    /// frozen. Binds the type parameter to the common type, and returns the diagnostic when the
    /// operand types cannot be made identical.
    fn unify_function_equality_operands(
        &mut self,
        variance: Variance,
        lhs_ty: &Type,
        rhs_ty: &Type,
        param_ty: &Type,
    ) -> Result<(), (String, Vec<String>, Vec<(Loc, String)>)> {
        if !lhs_ty.skip_reference().is_function() && !rhs_ty.skip_reference().is_function() {
            return Ok(());
        }
        let freeze = |ty: &Type| match ty {
            Type::Reference(ReferenceKind::Mutable, inner) => {
                Type::Reference(ReferenceKind::Immutable, inner.clone())
            },
            _ => ty.clone(),
        };
        let saved_subs = self.subs.clone();
        let Ok(common_ty) = self.unify_types(
            Variance::NoVariance,
            WideningOrder::LeftToRight,
            &freeze(lhs_ty),
            &freeze(rhs_ty),
        ) else {
            self.subs = saved_subs;
            let display_ctx = self.type_display_context();
            return Err((
                format!(
                    "cannot compare `{}` with `{}`",
                    self.subs.specialize(lhs_ty).display(&display_ctx),
                    self.subs.specialize(rhs_ty).display(&display_ctx)
                ),
                vec![
                    "function values are compared at identical types, including abilities"
                        .to_string(),
                ],
                vec![],
            ));
        };
        // If the parameter cannot take the common type, as for a reference and the `(T, T)`
        // overload, the per-operand unification reports it.
        if self
            .unify_types(variance, WideningOrder::LeftToRight, &common_ty, param_ty)
            .is_err()
        {
            self.subs = saved_subs;
        }
        Ok(())
    }

    /// Adds conversions to the given arguments for the given resolved function entry. Currently
    /// the only supported conversion is from `&mut T` to `&T` and we treat with it in an ad-hoc
    /// manor.
    fn add_conversions(
        &self,
        entry: &AnyFunEntry,
        instantiation: &[Type],
        args: Vec<Exp>,
    ) -> Vec<Exp> {
        let params = entry.get_signature().1;
        params
            .iter()
            .map(|Parameter(_, ty, _)| ty.instantiate(instantiation))
            .zip(args)
            .map(|(param_ty, exp)| {
                let exp_ty = self.env().get_node_type(exp.node_id());
                self.try_freeze(&param_ty, &exp_ty, exp)
            })
            .collect_vec()
    }

    /// Inserts the freeze operation when `expected_ty` is immutable ref and ty is mutable ref
    fn try_freeze(&self, expected_ty: &Type, ty: &Type, exp: Exp) -> Exp {
        if expected_ty.is_immutable_reference() && ty.is_mutable_reference() {
            let exp_id = exp.node_id();
            let new_id =
                self.new_node_id_with_type_loc(expected_ty, &self.env().get_node_loc(exp_id));
            ExpData::Call(new_id, Operation::Freeze(false), vec![exp]).into_exp()
        } else {
            exp
        }
    }

    /// Inserts the freeze operation when `exp` is a tuple expression
    fn freeze_tuple_exp(
        &self,
        lhs_tys: &Vec<Type>,
        rhs_tys: &Vec<Type>,
        exp: Exp,
        loc: &Loc,
    ) -> Exp {
        if lhs_tys.len() != rhs_tys.len() || lhs_tys.eq(rhs_tys) {
            return exp;
        }
        let need_freeze = lhs_tys
            .iter()
            .zip(rhs_tys.iter())
            .any(|(lh_ty, rh_ty)| lh_ty.is_immutable_reference() && rh_ty.is_mutable_reference());
        if let (true, ExpData::Call(_, Operation::Tuple, rhs_vec)) = (need_freeze, exp.as_ref()) {
            let new_rhs = lhs_tys
                .iter()
                .zip(rhs_tys.iter())
                .zip(rhs_vec)
                .map(|((lh_ty, rh_ty), rh)| self.try_freeze(lh_ty, rh_ty, rh.clone()))
                .collect_vec();
            let new_type = Type::Tuple(lhs_tys.clone());
            let new_id_tuple = self.new_node_id_with_type_loc(&new_type, loc);
            ExpData::Call(new_id_tuple, Operation::Tuple, new_rhs).into_exp()
        } else {
            exp
        }
    }

    /// Prioritize the list of overloads. This is currently special cased for the
    /// equality which has one version with references and one without. The one with
    /// references, if it matches, is preferred as it allows for widening of `&mut` to `&`
    /// parameters. Otherwise the one without reference.
    fn prioritize_overloads(&self, overloads: &mut Vec<(&AnyFunEntry, Substitution, Vec<Type>)>) {
        while let Some(idx) = overloads.iter().position(|o| o.0.is_equality_on_non_ref()) {
            if overloads.len() > 1 {
                overloads.remove(idx);
            } else {
                break;
            }
        }
    }

    /// Reduce the list of outruled candidates. This is currently specialized for equality,
    /// and removes the equality on references,
    fn reduce_outruled(
        &self,
        outruled: &mut Vec<(
            &AnyFunEntry,
            Option<Loc>,
            (String, Vec<String>, Vec<(Loc, String)>),
        )>,
    ) {
        while let Some(idx) = outruled.iter().position(|o| o.0.is_equality_on_ref()) {
            if outruled.len() > 1 {
                outruled.remove(idx);
            } else {
                break;
            }
        }
    }

    /// Translates a receiver style function call.
    fn translate_receiver_call(
        &mut self,
        loc: &Loc,
        name: Symbol,
        generics: &Option<Vec<EA::Type>>,
        arg_types: Vec<Type>,
        args: Vec<Exp>,
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        let generics = generics
            .as_ref()
            .map(|tys| self.translate_types_with_loc(tys));
        let receiver_type = arg_types.first().expect("at least one argument");
        // In a specification, the result type of the resolved function is given a variable of
        // its own, so that it can be checked against the expected type exactly as the function
        // call form checks it. In code, the constraint relates the two with the same (shallow)
        // variance the call form uses.
        let result_type = if self.is_spec_mode() {
            self.fresh_type_var()
        } else {
            expected_type.clone()
        };
        self.add_constraint_and_report(
            loc,
            &ErrorMessageContext::ReceiverArgument,
            receiver_type,
            // We do not know the actual variance until the call is resolved, the resolver
            // may change this one.
            self.type_variance(),
            Constraint::SomeReceiverFunction(
                name,
                generics.clone(),
                args.iter()
                    .map(|e| self.env().get_node_loc(e.node_id()))
                    .collect(),
                arg_types.clone(),
                result_type.clone(),
            ),
            None,
        );
        let node_type = if !self.is_spec_mode() {
            expected_type.clone()
        } else if self.subs.specialize(&result_type) != result_type {
            // The type of the receiver is known, so the function has been resolved: check its
            // result type as for the function call form.
            self.check_type(loc, &result_type, expected_type, context)
        } else {
            // The function is resolved only once the type of the receiver is inferred. Until
            // then its result stands for the expected type, which the constraint relates to
            // the result type of the function when it is evaluated, as before.
            self.check_type(
                loc,
                &result_type,
                expected_type,
                &ErrorMessageContext::General,
            );
            expected_type.clone()
        };
        let id = self.new_node_id_with_type_loc(&node_type, loc);
        self.placeholder_map
            .insert(id, ExpPlaceholder::ReceiverCallInfo {
                name,
                generics: generics.map(|g| g.1.clone()),
                arg_types,
                result_type,
            });
        ExpData::Call(id, Operation::NoOp, args)
    }

    /// Translate a list of expressions and deliver them together with their types.
    fn translate_exp_list(&mut self, exps: &[&EA::Exp]) -> (Vec<Type>, Vec<Exp>) {
        exps.iter()
            .map(|e| {
                let (t, e) = self.translate_exp_free(e);
                (t, e.into_exp())
            })
            .unzip()
    }

    /// Creates a type instantiation using optionally provided type arguments.
    /// This imposes the ability constraints implied by the given type parameters.
    fn make_instantiation(
        &mut self,
        loc: &Loc,
        is_struct: bool,
        item: Symbol,
        generics: &Option<Vec<EA::Type>>,
        type_params: &[TypeParameter],
    ) -> Result<Vec<Type>, TypeUnificationError> {
        if let Some(ty_args) = generics {
            // User as provided generic type arguments
            if type_params.len() != ty_args.len() {
                return Err(TypeUnificationError::ArityMismatch(
                    true,
                    ty_args.len(),
                    type_params.len(),
                ));
            }
            let ty_args = ty_args
                .iter()
                .zip(type_params.iter())
                .map(|(ty, param)| self.translate_type_for_param(ty, is_struct, item, param))
                .collect();
            Ok(ty_args)
        } else {
            // Create fresh variables from type parameters
            let mut args = vec![];
            for param in type_params.iter() {
                let var = self.fresh_type_var();
                self.add_type_param_constraints(loc, &var, is_struct, item, param)?;
                args.push(var)
            }
            Ok(args)
        }
    }

    /// Creates a type instantiation and reports errors.
    fn make_instantiation_or_report(
        &mut self,
        loc: &Loc,
        is_struct: bool,
        item: Symbol,
        type_params: &[TypeParameter],
        generics: &Option<Vec<EA::Type>>,
    ) -> Option<Vec<Type>> {
        match self.make_instantiation(loc, is_struct, item, generics, type_params) {
            Err(err) => {
                self.report_unification_error(loc, err, &ErrorMessageContext::TypeArgument);
                None
            },
            Ok(inst) => Some(inst),
        }
    }

    /// Adds a single constraint and reports error if the constraint is not satisfied.
    pub fn add_constraint_and_report(
        &mut self,
        loc: &Loc,
        error_context: &ErrorMessageContext,
        ty: &Type,
        variance: Variance,
        c: Constraint,
        ctx_opt: Option<ConstraintContext>,
    ) {
        self.add_constraint(loc, ty, variance, WideningOrder::LeftToRight, c, ctx_opt)
            .unwrap_or_else(|e| self.report_unification_error(loc, e, error_context))
    }

    /// Add a single constraint
    fn add_constraint(
        &mut self,
        loc: &Loc,
        ty: &Type,
        variance: Variance,
        order: WideningOrder,
        c: Constraint,
        ctx_opt: Option<ConstraintContext>,
    ) -> Result<(), TypeUnificationError> {
        // We need to pass `self` as an implementer of the UnificationContext trait. Need to move `subs` out
        // of `self to avoid borrowing conflict.
        let mut subs = mem::take(&mut self.subs);
        let ty = subs.specialize(ty);
        let result = subs.eval_constraint(self, loc, &ty, variance, order, c, ctx_opt);
        self.subs = subs;
        result
    }

    /// Adds the constraints organized by parameter index the provided types.
    fn add_constraints(
        &mut self,
        loc: &Loc,
        args: &[Type],
        constraints: &BTreeMap<usize, Constraint>,
    ) -> Result<(), TypeUnificationError> {
        for (idx, ctr) in constraints {
            let ty = &args[*idx];
            self.add_constraint(
                loc,
                ty,
                self.type_variance(),
                WideningOrder::LeftToRight,
                ctr.to_owned(),
                None,
            )?;
        }
        Ok(())
    }

    /// Adds a type parameter implied constraints to the type.
    fn add_type_param_constraints(
        &mut self,
        loc: &Loc,
        ty: &Type,
        is_struct: bool,
        item: Symbol,
        param: &TypeParameter,
    ) -> Result<(), TypeUnificationError> {
        if self.mode != ExpTranslationMode::Spec {
            // TODO: currently, we only add constraints if not in spec mode, because otherwise
            //   this would be a breaking change. See also #12656.
            let ctx = if self.subs.is_free_var(ty) {
                ConstraintContext::inferred()
            } else {
                ConstraintContext::default()
            };
            for ctr in Constraint::for_type_parameter(param) {
                self.add_constraint(
                    loc,
                    ty,
                    Variance::NoVariance,
                    WideningOrder::LeftToRight,
                    ctr,
                    Some(ctx.clone().for_type_param(is_struct, item, param.clone())),
                )?
            }
        }
        Ok(())
    }

    fn translate_pack(
        &mut self,
        loc: &Loc,
        maccess: &EA::ModuleAccess,
        generics: &Option<Vec<EA::Type>>,
        fields: Option<&EA::Fields<EA::Exp>>,
        expected_type: &Type,
        context: &ErrorMessageContext,
        expected_positional_constructor: bool,
    ) -> Option<ExpData> {
        // Resolve reference to struct
        // Translate constructor name
        let expected_type = self.subs.specialize(expected_type);
        let (struct_inst_id, variant) = self.translate_constructor_name(
            &expected_type,
            WideningOrder::LeftToRight,
            context,
            loc,
            maccess,
            generics,
        )?;
        let struct_name = self
            .parent
            .parent
            .get_struct_name(struct_inst_id.to_qualified_id())
            .clone();

        // Process argument list.
        // given pack<S>{ f_p(1): e_1, ... }, where p is a permutation of the fields
        // compute:
        //     - the struct id of S
        //     - (x_1, e_1), (x_2, e_2), ...
        //     - arg_1, arg_2, ...
        // such that the transformed code
        //     { let x_1 = e_1; let x_2 = e_2; ...; pack(arg1, arg2, ...) }
        // is equivalent.
        let mut bindings = BTreeMap::new();
        let mut args = BTreeMap::new();
        let struct_name_loc = self.to_loc(&maccess.loc);
        let (field_decls, is_positional_constructor) =
            self.get_field_decls_for_pack_unpack(&struct_name, &struct_name_loc, variant)?;
        let field_decls = field_decls.clone();
        if fields.is_some() && is_positional_constructor != expected_positional_constructor {
            let struct_name_display = struct_name.display(self.env());
            let variant_name_display = variant
                .map(|v| format!("::{}", v.display(self.symbol_pool())))
                .unwrap_or_default();
            self.error(
                loc,
                &format!(
                    "expected {} for {} `{}`",
                    if is_positional_constructor {
                        format!(
                            "positional constructor `{}{}(..)`",
                            struct_name_display, variant_name_display
                        )
                    } else {
                        format!(
                            "struct constructor `{}{} {{ .. }}`",
                            struct_name_display, variant_name_display
                        )
                    },
                    if variant.is_some() {
                        "struct variant"
                    } else {
                        "struct"
                    },
                    struct_name_display
                ),
            );
            return None;
        }
        if let Some(fields) = fields {
            let missing_fields =
                self.check_missing_or_undeclared_fields(struct_name, &field_decls, fields)?;
            self.report_missing_fields(&missing_fields, loc);
            let in_order_fields = self.in_order_fields(&field_decls, fields);
            for (_, name, (exp_idx, field_exp)) in fields.iter() {
                let (def_idx, field_name, translated_field_exp) =
                    self.translate_exp_field(&field_decls, name, &struct_inst_id.inst, field_exp);
                if in_order_fields.contains(&def_idx) {
                    args.insert(def_idx, translated_field_exp);
                } else {
                    // starts with $ for internal generated vars
                    let var_name = self
                        .symbol_pool()
                        .make(&format!("${}", field_name.display(self.symbol_pool())));
                    // the x_i to be used in the let bindings
                    let var = Pattern::Var(translated_field_exp.node_id(), var_name);
                    // the x_i to be used in the pack exp
                    let arg = ExpData::LocalVar(translated_field_exp.node_id(), var_name);
                    args.insert(def_idx, arg);
                    bindings.insert(*exp_idx, (var, translated_field_exp));
                }
            }
        } else {
            let expected_args = if variant.is_some() {
                field_decls.len()
            } else {
                // For structs need to account for the dummy field added by v1 compiler
                field_decls
                    .iter()
                    .filter(|d| d.0 != &self.parent.dummy_field_name())
                    .count()
            };
            if expected_args != 0 {
                self.error(
                    loc,
                    &format!("no arguments provided for pack, expected {}", expected_args),
                )
            }
        }
        let bindings = bindings
            .into_iter()
            .sorted_by_key(|(i, _)| *i)
            .map(|(_, value)| value)
            .collect_vec();
        let args = args
            .into_iter()
            .sorted_by_key(|(i, _)| *i)
            .map(|(_, value)| value)
            .collect_vec();

        let struct_ty = struct_inst_id.to_type();
        let struct_ty = self.check_type(loc, &struct_ty, &expected_type, context);
        let mut field_args = args.into_iter().map(|e| e.into_exp()).collect_vec();
        if variant.is_none() && field_args.is_empty() {
            // The move compiler inserts a dummy field with the value of false
            // for structs with no fields. This is also what we find in the
            // Model metadata (i.e. a field `dummy_field`). We simulate this here
            // for now, though it would be better to remove it everywhere as it
            // can be confusing to users. However, its currently hard to do this,
            // because a user could also have defined the `dummy_field`.
            let id = self.new_node_id_with_type_loc(&BOOL_TYPE, loc);
            field_args.push(ExpData::Value(id, Value::Bool(false)).into_exp());
        }
        let id = self.new_node_id_with_type_loc(&struct_ty, loc);
        self.set_node_instantiation(id, struct_inst_id.inst);
        let body = ExpData::Call(
            id,
            Operation::Pack(struct_inst_id.module_id, struct_inst_id.id, variant),
            field_args,
        );
        // Fold the bindings and the body into result exp
        Some(bindings.into_iter().rev().fold(body, |acc, (x, e)| {
            self.new_bind_exp(loc, x, Some(e.into_exp()), acc.into_exp())
        }))
    }

    fn get_struct_with_diag(
        &mut self,
        struct_name: &QualifiedSymbol,
        struct_name_loc: &Loc,
        msg: &str,
    ) -> Option<StructEntry> {
        if let Some(entry) = self.parent.parent.struct_table.get(struct_name) {
            Some(entry.clone())
        } else {
            self.error(struct_name_loc, msg);
            None
        }
    }

    fn get_struct_report_undeclared(
        &mut self,
        struct_name: &QualifiedSymbol,
        struct_name_loc: &Loc,
    ) -> Option<StructEntry> {
        self.get_struct_with_diag(
            struct_name,
            struct_name_loc,
            &format!("undeclared struct `{}`", struct_name.display(self.env())),
        )
    }

    fn check_variant_declared(
        &mut self,
        struct_name: &QualifiedSymbol,
        struct_entry: &StructEntry,
        loc: &Loc,
        variant: Symbol,
    ) -> bool {
        match &struct_entry.layout {
            StructLayout::Variants(variants) => {
                if variants.iter().any(|v| v.name == variant) {
                    return true;
                }
                self.error(
                    loc,
                    &format!(
                        "variant `{}` not declared in `{}`",
                        variant.display(self.symbol_pool()),
                        struct_name.display(self.env())
                    ),
                )
            },
            StructLayout::Singleton(..) | StructLayout::None => self.error(
                loc,
                &format!(
                    "struct `{}` has no variants",
                    struct_name.display(self.env())
                ),
            ),
        }
        false
    }

    fn get_field_decls_for_pack_unpack(
        &mut self,
        struct_name: &QualifiedSymbol,
        struct_name_loc: &Loc,
        variant: Option<Symbol>,
    ) -> Option<(&BTreeMap<Symbol, FieldData>, bool)> {
        let struct_entry = self.lookup_struct_entry(struct_name);
        match (&struct_entry.layout, variant) {
            (StructLayout::Singleton(fields, is_positional), None) => {
                Some((fields, *is_positional))
            },
            (StructLayout::Variants(variants), Some(name)) => {
                if let Some(variant) = variants.iter().find(|v| v.name == name) {
                    Some((&variant.fields, variant.is_positional))
                } else {
                    self.error(
                        struct_name_loc,
                        &format!(
                            "enum `{}` has no variant named `{}`",
                            struct_name.display(self.env()),
                            name.display(self.symbol_pool())
                        ),
                    );
                    None
                }
            },
            (StructLayout::Singleton(..), Some(_)) => {
                self.error(
                    struct_name_loc,
                    &format!(
                        "struct `{}` does not have variants",
                        struct_name.display(self.env())
                    ),
                );
                None
            },
            (StructLayout::Variants(..), None) => {
                self.error(
                    struct_name_loc,
                    &format!(
                        "enum `{}` must be used with one of its variants",
                        struct_name.display(self.env())
                    ),
                );
                None
            },
            (StructLayout::None, _) => {
                self.error(
                    struct_name_loc,
                    &format!(
                        "native struct `{}` has no fields",
                        struct_name.display(self.env())
                    ),
                );
                None
            },
        }
    }

    fn get_struct_arity(
        &self,
        struct_id: QualifiedId<StructId>,
        variant: Option<Symbol>,
    ) -> Option<usize> {
        let struct_entry = self.parent.parent.lookup_struct_entry(struct_id);
        match (&struct_entry.layout, variant) {
            (StructLayout::Singleton(fields, _), None) => Some(
                if struct_entry.is_empty_struct {
                    0
                } else {
                    fields.len()
                },
            ),
            (StructLayout::Variants(variants), Some(name)) => variants
                .iter()
                .find(|v| v.name == name)
                .map(|v| v.fields.len()),
            _ => None,
        }
    }

    /// Checks for undeclared fields and return the set of missing fields
    fn check_missing_or_undeclared_fields<T>(
        &mut self,
        struct_name: QualifiedSymbol,
        field_decls: &BTreeMap<Symbol, FieldData>,
        fields: &EA::Fields<T>,
    ) -> Option<BTreeSet<Symbol>> {
        let mut succeed = true;
        let mut fields_not_covered: BTreeSet<Symbol> = BTreeSet::new();
        // Exclude from the covered fields the dummy_field added by legacy compiler
        fields_not_covered.extend(field_decls.keys().filter(|s| {
            if self.is_empty_struct(&struct_name) {
                *s != &self.parent.dummy_field_name()
            } else {
                true
            }
        }));
        for (name_loc, name, (_, _)) in fields.iter() {
            let field_name = self.symbol_pool().make(name);
            if !self.is_empty_struct(&struct_name) && field_decls.contains_key(&field_name) {
                fields_not_covered.remove(&field_name);
            } else {
                self.error(
                    &self.to_loc(&name_loc),
                    &format!(
                        "field `{}` not declared in `{}`",
                        field_name.display(self.symbol_pool()),
                        struct_name.display(self.env())
                    ),
                );
                succeed = false;
            }
        }
        if succeed {
            Some(fields_not_covered)
        } else {
            None
        }
    }

    fn report_missing_fields(&mut self, fields_not_covered: &BTreeSet<Symbol>, loc: &Loc) {
        if !fields_not_covered.is_empty() {
            self.error(
                loc,
                &format!(
                    "missing field{} {}",
                    if fields_not_covered.len() == 1 {
                        ""
                    } else {
                        "s"
                    },
                    fields_not_covered
                        .iter()
                        .map(|n| format!("`{}`", n.display(self.symbol_pool())))
                        .join(", ")
                ),
            );
        }
    }

    // return the indices of fields that can be left in place during transforming pack exprs
    fn in_order_fields<T>(
        &mut self,
        field_decls: &BTreeMap<Symbol, FieldData>,
        fields: &EA::Fields<T>,
    ) -> BTreeSet<usize> {
        // def_indices in evaluation order
        let def_indices = fields
            .iter()
            .map(|(_, name, (exp_idx, _))| {
                let field_name = self.symbol_pool().make(name);
                let field_data = field_decls.get(&field_name).unwrap();
                (*exp_idx, field_data.offset)
            })
            .sorted_by_key(|(exp_idx, _)| *exp_idx)
            .map(|(_, def_idx)| def_idx)
            .collect_vec();
        // longest in order tail of permutation
        let mut in_order_fields = BTreeSet::new();
        for i in def_indices.into_iter().rev() {
            if let Some(min) = in_order_fields.iter().next() {
                if i < *min {
                    in_order_fields.insert(i);
                } else {
                    break;
                }
            } else {
                in_order_fields.insert(i);
            }
        }
        in_order_fields
    }

    // return:
    //     - def_idx of the field
    //     - field name symbol
    //     - translated field exp
    fn translate_exp_field(
        &mut self,
        field_decls: &BTreeMap<Symbol, FieldData>,
        field_name: &move_symbol_pool::Symbol,
        instantiation: &[Type],
        field_exp: &EA::Exp,
    ) -> (usize, Symbol, ExpData) {
        let field_name = self.symbol_pool().make(field_name);
        let field_data = field_decls.get(&field_name).unwrap();
        let field_ty = field_data.ty.instantiate(instantiation);
        let translated_field_exp = self.translate_exp(field_exp, &field_ty);
        (field_data.offset, field_name, translated_field_exp)
    }

    fn translate_lambda(
        &mut self,
        loc: &Loc,
        args: &EA::TypedLValueList,
        body: &EA::Exp,
        expected_type: &Type,
        context: &ErrorMessageContext,
        capture_kind: LambdaCaptureKind,
        spec_opt: Option<&EA::Exp>,
    ) -> ExpData {
        // Translate the argument list
        let arg_type = self.fresh_type_var();
        let pat = self.translate_typed_lvalue_list(
            args,
            &arg_type,
            WideningOrder::LeftToRight,
            false, /*match_locals*/
            &ErrorMessageContext::General,
        );

        // Declare the variables in the pattern
        self.enter_scope();
        self.define_locals_of_pat(&pat);

        // Create a fresh type variable for the body and check expected type before analyzing
        // body. This aids type inference for the lambda parameters.
        let result_ty = self.fresh_type_var();

        // Create a function value type constraint. Note we do not know the abilities
        // of the lambda, so can't build a full function type here.
        self.add_constraint_and_report(
            loc,
            context,
            expected_type,
            self.type_variance(),
            Constraint::SomeFunctionValue(arg_type.clone(), result_ty.clone()),
            None,
        );
        // Translate body
        self.push_lambda_result_type(&result_ty);
        let rbody = self.translate_exp(body, &result_ty);
        self.pop_lambda_result_type();
        let id = self.new_node_id_with_type_loc(expected_type, loc);
        let spec_ty = self.fresh_type_var();
        if let Some(spec) = spec_opt {
            if let EA::Exp_::Spec(id, ..) = spec.value {
                self.spec_lambda_map
                    .entry(id)
                    .or_insert_with(|| (pat.clone(), result_ty));
            }
        }
        let spec_block_opt = spec_opt.map(|spec| self.translate_exp(spec, &spec_ty).into_exp());
        self.exit_scope();

        ExpData::Lambda(id, pat, rbody.into_exp(), capture_kind, spec_block_opt)
    }

    fn translate_quant(
        &mut self,
        loc: &Loc,
        kind: PA::QuantKind,
        ranges: &EA::LValueWithRangeList,
        triggers: &[Vec<EA::Exp>],
        weight: Option<u32>,
        condition: &Option<Box<EA::Exp>>,
        body: &EA::Exp,
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        let rkind = match kind.value {
            PA::QuantKind_::Forall => QuantKind::Forall,
            PA::QuantKind_::Exists => QuantKind::Exists,
            PA::QuantKind_::Choose => QuantKind::Choose,
            PA::QuantKind_::ChooseMin => QuantKind::ChooseMin,
        };

        // Enter the quantifier variables into a new local scope and collect their declarations.
        self.enter_scope();
        let mut rranges = vec![];
        for range in &ranges.value {
            // The quantified variable and its domain expression.
            let (bind, domain_exp) = &range.value;
            let loc = self.to_loc(&bind.loc);
            let (exp_ty, rdomain_exp) = self.translate_exp_free(domain_exp);
            let elem_ty = self.fresh_type_var();
            let exp_ty = self.subs.specialize(&exp_ty);
            let is_state_domain = matches!(&exp_ty, Type::StateDomain);
            match &exp_ty {
                Type::Vector(..) => {
                    self.check_type(
                        &loc,
                        &exp_ty,
                        &Type::Vector(Box::new(elem_ty.clone())),
                        &ErrorMessageContext::General,
                    );
                },
                Type::TypeDomain(..) => {
                    self.check_type(
                        &loc,
                        &exp_ty,
                        &Type::TypeDomain(Box::new(elem_ty.clone())),
                        &ErrorMessageContext::General,
                    );
                },
                Type::Primitive(PrimitiveType::Range) => {
                    self.check_type(
                        &loc,
                        &elem_ty,
                        &Type::Primitive(PrimitiveType::Num),
                        &ErrorMessageContext::General,
                    );
                },
                Type::StateDomain => {
                    // State domain: variable is a state label, not a normal local.
                    // Unify elem_ty with StateDomain so the pattern has a concrete type.
                    self.check_type(
                        &loc,
                        &elem_ty,
                        &Type::StateDomain,
                        &ErrorMessageContext::General,
                    );
                },
                _ => {
                    self.error(&loc, "quantified variables must range over a vector, a type domain, a number range, or a state domain");
                    return self.new_error_exp();
                },
            }
            let rpat = self.translate_lvalue(
                bind,
                &elem_ty,
                WideningOrder::LeftToRight,
                false, /*match_locals*/
                false, /*allow_wildcard_for_tuple*/
                &ErrorMessageContext::Binding,
            );
            if !is_state_domain {
                // State domain variables are not added to the local scope;
                // they are resolved as state labels in |~ expressions.
                self.define_locals_of_pat(&rpat);
            }
            rranges.push((rpat, rdomain_exp.into_exp()));
        }
        let rtriggers: Vec<Vec<Exp>> = triggers
            .iter()
            .map(|trigger| {
                trigger
                    .iter()
                    .map(|e| self.translate_exp_free(e).1.into_exp())
                    .collect()
            })
            .collect();
        let rbody = self.translate_exp(body, &BOOL_TYPE);
        let rcondition = condition
            .as_ref()
            .map(|cond| self.translate_exp(cond, &BOOL_TYPE).into_exp());
        // Validate that state-domain quantified variables are used as state labels in the body.
        self.validate_state_domain_usage(&rranges, &rbody);
        let triggers_exps = rtriggers.iter().flatten().map(|e: &Exp| e.as_ref());
        self.reject_rebound_state_labels(
            &rranges,
            std::iter::once(&rbody)
                .chain(rcondition.as_ref().map(|c| c.as_ref()))
                .chain(triggers_exps),
        );
        self.exit_scope();
        let quant_ty = if rkind.is_choice() {
            self.env().get_node_type(rranges[0].0.node_id())
        } else {
            BOOL_TYPE.clone()
        };
        self.check_type(loc, &quant_ty, expected_type, context);
        let id = self.new_node_id_with_type_loc(&quant_ty, loc);
        if let Some(w) = weight {
            self.env().set_quant_weight(id, w);
        }
        ExpData::Quant(id, rkind, rranges, rtriggers, rcondition, rbody.into_exp())
    }

    /// Rejects a state-domain quantifier nested anywhere in `exps` (the body, the `where`
    /// condition and the triggers of a quantifier over `rranges`) that binds a state name this
    /// quantifier binds. A state label is one per name in a spec block, so the nested binder
    /// would bind this quantifier's state as well.
    fn reject_rebound_state_labels<'e>(
        &self,
        rranges: &[(Pattern, Exp)],
        exps: impl Iterator<Item = &'e ExpData>,
    ) {
        let bound: Vec<Symbol> = rranges
            .iter()
            .filter(|(_, range)| {
                matches!(self.env().get_node_type(range.node_id()), Type::StateDomain)
            })
            .filter_map(|(pat, _)| match pat {
                Pattern::Var(_, sym) => Some(*sym),
                _ => None,
            })
            .collect();
        if bound.is_empty() {
            return;
        }
        for exp in exps {
            exp.visit_pre_order(&mut |e| {
                if let ExpData::Quant(_, _, ranges, ..) = e {
                    for (pat, range) in ranges {
                        let Pattern::Var(id, sym) = pat else {
                            continue;
                        };
                        if matches!(self.env().get_node_type(range.node_id()), Type::StateDomain)
                            && bound.contains(sym)
                        {
                            self.error(
                                &self.env().get_node_loc(*id),
                                &format!(
                                    "state label `{}` is already bound by an enclosing \
                                     quantifier; use a different name",
                                    self.symbol_pool().string(*sym)
                                ),
                            );
                        }
                    }
                }
                true
            });
        }
    }

    /// Validates that each state-domain quantifier variable is used as a state label
    /// (`|~`) somewhere in the body of the quantifier.
    fn validate_state_domain_usage(&self, rranges: &[(Pattern, Exp)], body: &ExpData) {
        use std::collections::BTreeSet;
        // Collect symbol names of state-domain quantifier variables
        let mut state_domain_vars: Vec<(Symbol, Loc)> = Vec::new();
        for (pat, range) in rranges.iter() {
            let range_ty = self.env().get_node_type(range.node_id());
            if matches!(range_ty, Type::StateDomain) {
                if let Pattern::Var(id, sym) = pat {
                    let loc = self.env().get_node_loc(*id);
                    state_domain_vars.push((*sym, loc));
                }
            }
        }
        if state_domain_vars.is_empty() {
            return;
        }
        // Collect all MemoryLabel values used in the body
        let mut used_labels = BTreeSet::new();
        body.visit_pre_order(&mut |e| {
            if let ExpData::Call(_, op, _) = e {
                for label in op.memory_labels() {
                    used_labels.insert(label);
                }
            }
            true
        });
        // Map labels back to symbol names
        let mut used_label_names = BTreeSet::new();
        for label in &used_labels {
            if let Some(name) = self.env().get_memory_label_name(*label) {
                used_label_names.insert(name);
            }
        }
        // Check that each state-domain variable is used as a state label
        for (sym, loc) in &state_domain_vars {
            if !used_label_names.contains(sym) {
                self.error(
                    loc,
                    &format!(
                        "unused quantified state label `{}`; \
                         state domain variables must be used as state labels (`|~`) in the body",
                        self.symbol_pool().string(*sym)
                    ),
                );
            }
        }
    }

    /// Translates a behavior predicate expression (requires_of, aborts_of, ensures_of, result_of).
    fn translate_behavior_predicate(
        &mut self,
        loc: &Loc,
        kind: PA::BehaviorKind,
        target: &EA::Exp,
        args: &[EA::Exp],
        expected_type: &Type,
        context: &ErrorMessageContext,
    ) -> ExpData {
        // Model has a `WriteOf` variant too, but it's internal to spec
        // inference and never produced by the parser.
        let model_kind = match kind {
            PA::BehaviorKind::RequiresOf => BehaviorKind::RequiresOf,
            PA::BehaviorKind::AbortsOf => BehaviorKind::AbortsOf,
            PA::BehaviorKind::EnsuresOf => BehaviorKind::EnsuresOf,
            PA::BehaviorKind::ResultOf => BehaviorKind::ResultOf,
            PA::BehaviorKind::UnchangedOf => BehaviorKind::UnchangedOf,
            PA::BehaviorKind::FoldsOf => BehaviorKind::FoldsOf,
        };

        // Translate the target expression and validate it has function type
        let fun_type_var = self.fresh_type_var();
        let previous = std::mem::replace(&mut self.in_behavior_pred_target, true);
        let fun_exp_data = self.translate_exp(target, &fun_type_var);
        self.in_behavior_pred_target = previous;
        let fun_exp = fun_exp_data.into_exp();

        // Extract function arg/result types. The type may be a concrete Type::Fun
        // or a constrained type variable (SomeFunctionValue constraint from function
        // name resolution).
        let Some((arg_ty, result_ty)) = self.subs.get_fun_type(&fun_type_var) else {
            let fun_type = self.subs.specialize(&fun_type_var);
            // Suppress follow-up error when the target already produced an error
            // (e.g. undeclared name leaves the type as an unresolved variable)
            if !fun_type.is_error() && !matches!(fun_type, Type::Var(..)) {
                self.error(
                    loc,
                    &format!(
                        "behavior predicate target must have function type, found `{}`",
                        fun_type.display(&self.type_display_context())
                    ),
                );
            }
            return self.new_error_exp();
        };

        let translated_args =
            self.translate_and_check_behavior_args(loc, args, &arg_ty, &result_ty, &model_kind);

        // Determine the result type based on the behavior kind
        let fun_type = Type::Fun(
            Box::new(arg_ty.clone()),
            Box::new(result_ty),
            AbilitySet::EMPTY,
        );
        let Some(computed_result_ty) =
            self.compute_behavior_result_type(loc, &model_kind, &fun_type)
        else {
            return self.new_error_exp();
        };
        let result_ty = self.check_type(loc, &computed_result_ty, expected_type, context);
        let id = self.new_node_id_with_type_loc(&result_ty, loc);

        // Reject BPs over `std::vector` bytecode-instruction natives (and
        // `singleton` / `contains`): these functions have direct spec-language
        // equivalents (e.g. `len(v)`, `v[i]`, `concat(v, vec(e))`,
        // `contains(v, e)`) which the user should write instead.  Allowing
        // BPs here would create two equivalent ways to spell the same fact
        // and would carry no information that is not already expressible.
        if let Some((fun_name, _inst)) =
            crate::well_known::match_special_vector_bp_target(self.env(), &fun_exp)
        {
            self.error(
                loc,
                &format!(
                    "behavioral predicates are not supported on `std::vector::{}` — \
                     use the spec language directly (e.g. write `len(v)` instead of \
                     `result_of<vector::length>(v)`, `v[i]` instead of \
                     `result_of<vector::borrow>(v, i)`, `!in_range(v, i)` instead of \
                     `aborts_of<vector::borrow>(v, i)`)",
                    fun_name
                ),
            );
            return self.new_error_exp();
        }

        let mut all_args = vec![fun_exp];
        all_args.extend(translated_args);

        ExpData::Call(
            id,
            Operation::Behavior(model_kind, MemoryRange::default()),
            all_args,
        )
    }

    /// Translates a single state label to a MemoryLabel (GlobalId), reusing existing labels
    /// if the same name was already used. Uses the parent `ModuleBuilder`'s shared
    /// `spec_block_state_labels` map so that the same label name across different conditions
    /// in the same spec block resolves to the same MemoryLabel.
    fn translate_state_label(&mut self, label: &PA::Label) -> MemoryLabel {
        let sym = self.symbol_pool().make(label.value().as_str());
        // Check the spec-block-level shared map first
        if let Some(&id) = self.parent.spec_block_state_labels.get(&sym) {
            // Also cache in the local map for intra-condition dedup
            self.state_label_map.insert(sym, id);
            id
        } else if let Some(&id) = self.state_label_map.get(&sym) {
            self.parent.spec_block_state_labels.insert(sym, id);
            id
        } else {
            let id = MemoryLabel::new(self.env().new_global_id().as_usize());
            self.state_label_map.insert(sym, id);
            self.parent.spec_block_state_labels.insert(sym, id);
            self.env().set_memory_label_name(id, sym);
            id
        }
    }

    /// Propagates state labels from a `StateLabeled` wrapper down to leaf operations
    /// that access memory: `Behavior`, `SpecFunction`, `Global`, `Exists`.
    fn propagate_state_labels(&self, exp: Exp, range: &MemoryRange) -> Exp {
        use ExpData::*;
        use Operation::*;
        struct LabelPropagator<'a> {
            range: &'a MemoryRange,
            inside_old: bool,
        }
        impl ExpRewriterFunctions for LabelPropagator<'_> {
            fn rewrite_exp(&mut self, exp: Exp) -> Exp {
                // Intercept Behavior nodes *before* descent so we don't propagate
                // outer labels into nested behavioral predicate arguments (which
                // belong to a different state context).
                if let Call(id, Behavior(kind, existing_range), args) = exp.as_ref() {
                    // If the Behavior already has any explicit label, a prior
                    // (inner) StateLabeled propagation set it — treat as a
                    // barrier and don't merge with the outer range.  Only
                    // label-free Behaviors inherit the enclosing range.
                    let merged = if existing_range.pre.is_some() || existing_range.post.is_some() {
                        existing_range.clone()
                    } else {
                        MemoryRange {
                            pre: self.range.pre,
                            post: self.range.post,
                        }
                    };
                    let rewritten_args: Vec<Exp> =
                        args.iter().map(|a| self.rewrite_exp(a.clone())).collect();
                    Call(*id, Behavior(*kind, merged), rewritten_args).into_exp()
                } else if let Call(
                    id,
                    op @ (SpecPublish(existing_range)
                    | SpecRemove(existing_range)
                    | SpecUpdate(existing_range)),
                    args,
                ) = exp.as_ref()
                {
                    // Mutation builtins are two-state, handled like Behavior:
                    // barrier if already labeled, inherit if label-free.
                    let merged = if existing_range.pre.is_some() || existing_range.post.is_some() {
                        existing_range.clone()
                    } else {
                        MemoryRange {
                            pre: self.range.pre,
                            post: self.range.post,
                        }
                    };
                    let new_op = match op {
                        SpecPublish(_) => SpecPublish(merged),
                        SpecRemove(_) => SpecRemove(merged),
                        SpecUpdate(_) => SpecUpdate(merged),
                        _ => unreachable!(),
                    };
                    let rewritten_args: Vec<Exp> =
                        args.iter().map(|a| self.rewrite_exp(a.clone())).collect();
                    Call(*id, new_op, rewritten_args).into_exp()
                } else if let Call(id, Old, args) = exp.as_ref() {
                    // Handle Old before descent so inside_old is set when children are visited.
                    // If this were in rewrite_call, children would be rewritten first and
                    // Global(None) would get the post label instead of the pre label.
                    let prev = self.inside_old;
                    self.inside_old = true;
                    let new_arg = self.rewrite_exp(args[0].clone());
                    self.inside_old = prev;
                    Call(*id, Old, vec![new_arg]).into_exp()
                } else {
                    self.rewrite_exp_descent(exp)
                }
            }

            fn rewrite_call(&mut self, id: NodeId, oper: &Operation, args: &[Exp]) -> Option<Exp> {
                match oper {
                    SpecFunction(mid, fid, existing_range) => {
                        // Barrier: same logic as Behavior above.
                        let merged =
                            if existing_range.pre.is_some() || existing_range.post.is_some() {
                                existing_range.clone()
                            } else {
                                MemoryRange {
                                    pre: self.range.pre,
                                    post: self.range.post,
                                }
                            };
                        if merged != *existing_range {
                            Some(
                                Call(id, SpecFunction(*mid, *fid, merged), args.to_vec())
                                    .into_exp(),
                            )
                        } else {
                            None
                        }
                    },
                    Global(None) => {
                        let label = if self.inside_old {
                            self.range.pre
                        } else {
                            // Use post label if available, otherwise fall back to pre label.
                            // This handles intermediate state labels (e.g., `@at_op_12`)
                            // where only a pre label is set but it should apply to all
                            // memory references, not just those inside old().
                            self.range.post.or(self.range.pre)
                        };
                        label.map(|l| Call(id, Global(Some(l)), args.to_vec()).into_exp())
                    },
                    Exists(None) => {
                        let label = if self.inside_old {
                            self.range.pre
                        } else {
                            self.range.post.or(self.range.pre)
                        };
                        label.map(|l| Call(id, Exists(Some(l)), args.to_vec()).into_exp())
                    },
                    _ => None,
                }
            }
        }
        let mut propagator = LabelPropagator {
            range,
            inside_old: false,
        };
        let result = propagator.rewrite_exp(exp);
        // Check that two-state operations are not used with single-state `S |~`
        // (where pre == post). Two-state operations include mutation builtins,
        // ensures_of/result_of behavior predicates, and two-state spec functions.
        let env = self.env();
        result.visit_pre_order(&mut |e| {
            let (id, range, desc) = match e {
                ExpData::Call(id, SpecPublish(r) | SpecRemove(r) | SpecUpdate(r), _) => {
                    (*id, r, "mutation builtins (publish/remove/update)")
                },
                ExpData::Call(
                    id,
                    Behavior(
                        BehaviorKind::EnsuresOf
                        | BehaviorKind::ResultOf
                        | BehaviorKind::UnchangedOf
                        | BehaviorKind::FoldsOf,
                        r,
                    ),
                    _,
                ) => (*id, r, "ensures_of/result_of/unchanged_of/folds_of"),
                ExpData::Call(id, SpecFunction(mid, fid, r), _) => {
                    let is_two_state = env.get_module_opt(*mid).is_some_and(|m| {
                        m.get_spec_funs()
                            .any(|(sid, decl)| *sid == *fid && decl.uses_old)
                    });
                    if is_two_state {
                        (*id, r, "two-state spec functions")
                    } else {
                        return true;
                    }
                },
                _ => return true,
            };
            if range.pre.is_some() && range.post.is_some() && range.pre == range.post {
                self.error(
                    &env.get_node_loc(id),
                    &format!(
                        "{} require two-state range notation; \
                         use `..S |~` (post-only), `S.. |~` (pre-only), \
                         or `A..S |~` (full range) instead of `S |~`",
                        desc
                    ),
                );
            }
            true
        });
        result
    }

    /// Minimum-form expected argument types: input types (references
    /// stripped), and for `EnsuresOf` a slot per return value.
    fn compute_behavior_arg_types(
        &self,
        arg_ty: &Type,
        result_ty: &Type,
        kind: &BehaviorKind,
    ) -> Vec<Type> {
        let mut types: Vec<Type> = arg_ty
            .clone()
            .flatten()
            .into_iter()
            .map(|ty| ty.skip_reference().clone())
            .collect();
        if matches!(kind, BehaviorKind::EnsuresOf) {
            types.extend(result_ty.clone().flatten());
        }
        types
    }

    /// Canonical form for `EnsuresOf`: minimum form plus an explicit
    /// post-state slot for each `&mut` parameter. `ResultOf`'s `&mut`
    /// post-state slots are appended later by `wrap_mut_ref_bp_inputs` in
    /// the model-rewrite pass; at parse time `result_of` accepts only the
    /// minimum form so the user-facing signature matches `f`'s arity.
    fn compute_behavior_arg_types_canonical(
        &self,
        arg_ty: &Type,
        result_ty: &Type,
        kind: &BehaviorKind,
    ) -> Vec<Type> {
        let mut types = self.compute_behavior_arg_types(arg_ty, result_ty, kind);
        if matches!(kind, BehaviorKind::EnsuresOf) {
            for ty in arg_ty.clone().flatten() {
                if ty.is_mutable_reference() {
                    types.push(ty.skip_reference().clone());
                }
            }
        }
        types
    }

    /// Result type for a behavior predicate. `ResultOf` returns the
    /// function's return type and is rejected for void callees; others
    /// return `bool`. Returns `None` on rejection.
    fn compute_behavior_result_type(
        &mut self,
        loc: &Loc,
        kind: &BehaviorKind,
        fun_type: &Type,
    ) -> Option<Type> {
        if *kind != BehaviorKind::ResultOf {
            return Some(BOOL_TYPE);
        }

        let Type::Fun(_, result, _abilities) = fun_type else {
            return Some(Type::Error);
        };

        if result.clone().flatten().is_empty() {
            self.error(
                loc,
                "`result_of` cannot be used with functions that have no return value; \
                 use `ensures_of` to constrain the post-state of `&mut` arguments instead",
            );
            return None;
        }

        Some((**result).clone())
    }

    /// Translates and type-checks behavior predicate arguments against the
    /// expected types computed by `compute_behavior_arg_types`.
    fn translate_and_check_behavior_args(
        &mut self,
        loc: &Loc,
        args: &[EA::Exp],
        arg_ty: &Type,
        result_ty: &Type,
        kind: &BehaviorKind,
    ) -> Vec<Exp> {
        if matches!(kind, BehaviorKind::FoldsOf) {
            // `folds_of` has its own argument layout, unrelated to the
            // target's parameter list.
            return self.translate_and_check_folds_of_args(loc, args, arg_ty);
        }
        let minimum = self.compute_behavior_arg_types(arg_ty, result_ty, kind);
        let canonical = self.compute_behavior_arg_types_canonical(arg_ty, result_ty, kind);
        let expected_types: &[Type] =
            if args.len() == canonical.len() && canonical.len() != minimum.len() {
                &canonical
            } else {
                &minimum
            };

        if args.len() != expected_types.len() {
            let msg = if minimum.len() == canonical.len() {
                format!(
                    "expected {} argument(s) for {} but {} were provided",
                    minimum.len(),
                    kind,
                    args.len()
                )
            } else {
                format!(
                    "expected {} argument(s) for {} (or {} for the canonical form including post-state slots) but {} were provided",
                    minimum.len(),
                    kind,
                    canonical.len(),
                    args.len()
                )
            };
            self.error(loc, &msg);
            let prev = std::mem::replace(&mut self.in_behavior_pred_arg, true);
            let translated = args
                .iter()
                .map(|arg| self.translate_exp_free(arg).1.into_exp())
                .collect();
            self.in_behavior_pred_arg = prev;
            return translated;
        }

        let prev = std::mem::replace(&mut self.in_behavior_pred_arg, true);
        let translated = args
            .iter()
            .zip(expected_types.iter())
            .map(|(arg, expected_ty)| self.translate_exp(arg, expected_ty).into_exp())
            .collect();
        self.in_behavior_pred_arg = prev;
        translated
    }

    /// Translates and type-checks the arguments of a `folds_of<f>(..)`
    /// predicate. Two surface forms exist, dispatched on whether the first
    /// argument is a literal lambda:
    /// - element form `folds_of<f>(v, i)`: `f` must be unary and `v` a
    ///   vector of `f`'s (reference-stripped) parameter type;
    /// - general form `folds_of<f>(g, i)`: `g` is a literal index lambda
    ///   `|j: u64| ..` producing `f`'s (reference-stripped) argument tuple
    ///   for iteration `j`.
    /// In both forms `i` is the `u64` iteration count.
    fn translate_and_check_folds_of_args(
        &mut self,
        loc: &Loc,
        args: &[EA::Exp],
        arg_ty: &Type,
    ) -> Vec<Exp> {
        // Error recovery: translate the arguments without type expectation,
        // as in the generic arity-error path above.
        let translate_free = |this: &mut Self, args: &[EA::Exp]| -> Vec<Exp> {
            let prev = std::mem::replace(&mut this.in_behavior_pred_arg, true);
            let translated = args
                .iter()
                .map(|arg| this.translate_exp_free(arg).1.into_exp())
                .collect();
            this.in_behavior_pred_arg = prev;
            translated
        };
        if args.len() != 2 {
            self.error(
                loc,
                &format!(
                    "expected 2 argument(s) for folds_of but {} were provided",
                    args.len()
                ),
            );
            return translate_free(self, args);
        }
        let param_tys: Vec<Type> = arg_ty
            .clone()
            .flatten()
            .into_iter()
            .map(|ty| ty.skip_reference().clone())
            .collect();
        let u64_ty = Type::new_prim(PrimitiveType::U64);
        let first_ty = if let EA::Exp_::Lambda(sp!(_, lambda_params), ..) = &args[0].value {
            // General form: literal index lambda `|j: u64| <argument tuple>`.
            if lambda_params.len() != 1 {
                self.error(
                    &self.to_loc(&args[0].loc),
                    &format!(
                        "the index function of `folds_of` must take exactly one \
                         `u64` index parameter, but this lambda takes {}",
                        lambda_params.len()
                    ),
                );
                return translate_free(self, args);
            }
            Type::Fun(
                Box::new(u64_ty.clone()),
                Box::new(Type::tuple(param_tys)),
                AbilitySet::EMPTY,
            )
        } else {
            // Element form: a vector of the unary target's element type.
            match param_tys.as_slice() {
                [elem_ty] => Type::Vector(Box::new(elem_ty.clone())),
                _ => {
                    self.error(
                        loc,
                        &format!(
                            "the element form `folds_of<f>(v, i)` requires `f` to \
                             take exactly one parameter, but it takes {}; use the \
                             general form `folds_of<f>(|j| (..), i)` with a literal \
                             index lambda instead",
                            param_tys.len()
                        ),
                    );
                    return translate_free(self, args);
                },
            }
        };
        let expected_types = [first_ty, u64_ty];
        let prev = std::mem::replace(&mut self.in_behavior_pred_arg, true);
        let translated = args
            .iter()
            .zip(expected_types.iter())
            .map(|(arg, expected_ty)| self.translate_exp(arg, expected_ty).into_exp())
            .collect();
        self.in_behavior_pred_arg = prev;
        translated
    }

    /// Unify types with order `LeftToRight` and shallow variance
    pub fn check_type(
        &mut self,
        loc: &Loc,
        ty: &Type,
        expected: &Type,
        context: &ErrorMessageContext,
    ) -> Type {
        self.check_type_with_order(WideningOrder::LeftToRight, loc, ty, expected, context)
    }

    /// Unify types with order `Join` and shallow variance, and specified error message override
    pub fn join_type(
        &mut self,
        loc: &Loc,
        ty1: &Type,
        ty2: &Type,
        context: &ErrorMessageContext,
    ) -> Type {
        self.check_type_with_order(WideningOrder::Join, loc, ty1, ty2, context)
    }

    /// Unify types with shallow variance, and specified error message override
    fn check_type_with_order(
        &mut self,
        order: WideningOrder,
        loc: &Loc,
        ty1: &Type,
        ty2: &Type,
        context: &ErrorMessageContext,
    ) -> Type {
        let variance = self.type_variance().shallow();
        self.unify_types(variance, order, ty1, ty2)
            .unwrap_or_else(|err| {
                self.report_unification_error(loc, err, context);
                Type::Error
            })
    }

    /// Unify types with specified variance and order
    fn unify_types(
        &mut self,
        variance: Variance,
        order: WideningOrder,
        ty1: &Type,
        ty2: &Type,
    ) -> Result<Type, TypeUnificationError> {
        // Need to move `subs` out of `self` to avoid borrowing conflict
        let mut subs = mem::take(&mut self.subs);
        let res = subs.unify(self, variance, order, ty1, ty2);
        self.subs = subs;
        res
    }

    /// Reports a unification error.
    fn report_unification_error(
        &mut self,
        loc: &Loc,
        err: TypeUnificationError,
        context: &ErrorMessageContext,
    ) {
        let loc = err.specific_loc().unwrap_or_else(|| loc.clone());
        let (msg, hints, labels) = err.message_with_hints_and_labels(self, context);
        self.error_with_notes_and_labels(&loc, &msg, hints, labels)
    }

    fn translate_macro_call(
        &mut self,
        maccess: &EA::ModuleAccess,
        type_args: &Option<Vec<EA::Type>>,
        args: &Spanned<Vec<EA::Exp>>,
        expected_type: &Type,
        _context: &ErrorMessageContext,
    ) -> ExpData {
        let loc = &self.to_loc(&maccess.loc);
        if type_args.is_some() {
            self.error(loc, "macro invocation cannot have type arguments");
            self.new_error_exp()
        } else if let EA::ModuleAccess_::Name(name) = &maccess.value {
            let expansion = self.expand_macro(maccess.loc, name.value.as_str(), args);
            self.translate_exp(&expansion, expected_type)
        } else {
            let qsym = self.parent.module_access_to_qualified(maccess);
            if self.parent.parent.fun_table.contains_key(&qsym) {
                self.error(
                    loc,
                    &format!(
                        "`{}` is a function and not a macro",
                        qsym.display_simple(self.env())
                    ),
                );
            } else {
                self.error(loc, "macro invocation must use simple name");
            }
            self.new_error_exp()
        }
    }

    /// Translates an abort expression.
    fn translate_abort(
        &mut self,
        context: &ErrorMessageContext,
        exp: &EA::Exp,
    ) -> Option<(AbortKind, Vec<Exp>)> {
        let loc = self.to_loc(&exp.loc);
        let (ty, exp) = self.translate_exp_free(exp);

        match ty {
            Type::Primitive(PrimitiveType::U64) => {
                // Handle the `abort(u64)` case.
                Some((AbortKind::Code, vec![exp.into_exp()]))
            },

            Type::Vector(elem_ty) => {
                // Handle the `abort(vector<u8>)` case, which represents aborting with a message.
                // When the element type is unknown, it is required to be `u8`.
                self.check_type(&loc, &elem_ty, &Type::Primitive(PrimitiveType::U8), context);

                self.check_language_version(&loc, "abort(vector<u8>)", LanguageVersion::V2_4)?;

                // Use the default unspecified abort code when aborting with a message.
                let code = ExpData::Value(
                    self.new_node_id_with_type_loc(&Type::Primitive(PrimitiveType::U64), &loc),
                    Value::Number(UNSPECIFIED_ABORT_CODE.into()),
                );

                Some((AbortKind::Message, vec![code.into_exp(), exp.into_exp()]))
            },

            Type::Var(_) => {
                // If the type is unknown at this point, we default to `u64` in order to preserve
                // backwards compatibility with earlier language versions.
                self.check_type(&loc, &ty, &Type::Primitive(PrimitiveType::U64), context);
                Some((AbortKind::Code, vec![exp.into_exp()]))
            },

            _ => {
                self.error(
                    &loc,
                    &format!(
                        "invalid argument to `abort`: unsupported type `{}`",
                        ty.display(&self.type_display_context())
                    ),
                );
                None
            },
        }
    }
}

// =================================================================================================
// Match guard checking

/// Variables a match guard must not modify, with the reason they are read-only.
type GuardVars = BTreeMap<Symbol, GuardVarKind>;

/// Why a variable is read-only inside a guard. Selects the error note.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GuardVarKind {
    /// Bound by the arm's pattern.
    PatternVar,
    /// Its storage is part of the value being matched.
    Matched,
}

/// How the value of a sub-expression is used inside a guard.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GuardUse {
    /// Dereferenced, frozen, immutably borrowed, compared, or a part of it copied.
    Read,
    /// Target of a write, or a part of it mutably borrowed.
    Write,
    /// Mutably borrowed as a whole.
    MutBorrow,
    /// Passed on, stored, or otherwise consumed.
    Consume,
}

impl GuardUse {
    /// Access to a block, branch, or sequence result applies to a temporary. Borrowing or
    /// writing that temporary consumes the result expression without borrowing its source.
    fn of_result(self) -> GuardUse {
        match self {
            GuardUse::Write | GuardUse::MutBorrow => GuardUse::Consume,
            GuardUse::Read | GuardUse::Consume => self,
        }
    }
}

/// How an operation relates its result to the storage of its arguments. This is the one
/// place that classifies operations for the guard check; an operation added to `Operation`
/// must be placed here.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ArgAccess {
    /// The result holds the arguments themselves.
    Tuple,
    /// The result is the argument's storage, seen through an immutable reference.
    Freeze,
    /// The result is a reference to the argument's storage.
    Borrow(ReferenceKind),
    /// The result is a copy of the referenced value.
    Deref,
    /// The result is a copy of part of the argument; borrowing the selection borrows that part.
    Select,
    /// The arguments are only read: variant tests and comparisons.
    Read,
    /// The arguments are taken by value.
    ByValue,
}

fn arg_access(oper: &Operation) -> ArgAccess {
    match oper {
        Operation::Tuple => ArgAccess::Tuple,
        Operation::Freeze(_) => ArgAccess::Freeze,
        Operation::Borrow(kind) => ArgAccess::Borrow(*kind),
        Operation::Deref => ArgAccess::Deref,
        Operation::Select(..) | Operation::SelectVariants(..) => ArgAccess::Select,
        // Comparisons read through references; for values they need a copy, which the
        // ability checker reports if the type has none.
        Operation::TestVariants(..) | Operation::Eq | Operation::Neq => ArgAccess::Read,
        // Calls receive references only when written explicitly, or through the freeze
        // inserted for `&T` parameters. Constructors, operators, and storage builtins take
        // values.
        Operation::MoveFunction(..)
        | Operation::Pack(..)
        | Operation::Closure(..)
        | Operation::Vector
        | Operation::Add
        | Operation::Sub
        | Operation::Mul
        | Operation::Mod
        | Operation::Div
        | Operation::BitOr
        | Operation::BitAnd
        | Operation::Xor
        | Operation::Shl
        | Operation::Shr
        | Operation::And
        | Operation::Or
        | Operation::Lt
        | Operation::Gt
        | Operation::Le
        | Operation::Ge
        | Operation::Copy
        | Operation::Move
        | Operation::Not
        | Operation::Cast
        | Operation::Negate
        | Operation::Exists(_)
        | Operation::BorrowGlobal(_)
        | Operation::MoveTo
        | Operation::MoveFrom
        | Operation::Abort(_) => ArgAccess::ByValue,
        // Specification-only and compiler-internal operations do not occur in guards of
        // implementation code (`NoOp` placeholders are resolved before the check runs).
        Operation::SpecFunction(..)
        | Operation::UpdateField(..)
        | Operation::Behavior(..)
        | Operation::Result(_)
        | Operation::Index
        | Operation::Slice
        | Operation::Range
        | Operation::Implies
        | Operation::Iff
        | Operation::Identical
        | Operation::Len
        | Operation::TypeValue
        | Operation::TypeDomain
        | Operation::ResourceDomain
        | Operation::StateDomain
        | Operation::Global(_)
        | Operation::CanModify
        | Operation::Old
        | Operation::SaveStateAnchor(_)
        | Operation::WithStateAnchor(_)
        | Operation::FoldsCaptureAnchor(_)
        | Operation::InlineCallSummary
        | Operation::Trace(_)
        | Operation::SpecPublish(_)
        | Operation::SpecRemove(_)
        | Operation::SpecUpdate(_)
        | Operation::EmptyVec
        | Operation::SingleVec
        | Operation::UpdateVec
        | Operation::ConcatVec
        | Operation::ReverseVec
        | Operation::IndexOfVec
        | Operation::ContainsVec
        | Operation::InRangeRange
        | Operation::InRangeVec
        | Operation::RangeVec
        | Operation::MaxU8
        | Operation::MaxU16
        | Operation::MaxU32
        | Operation::MaxU64
        | Operation::MaxU128
        | Operation::MaxU256
        | Operation::Bv2Int
        | Operation::Int2Bv
        | Operation::AbortFlag
        | Operation::AbortCode
        | Operation::WellFormed
        | Operation::BoxValue
        | Operation::UnboxValue
        | Operation::EmptyEventStore
        | Operation::ExtendEventStore
        | Operation::EventStoreIncludes
        | Operation::EventStoreIncludedIn
        | Operation::NoOp => ArgAccess::ByValue,
    }
}
