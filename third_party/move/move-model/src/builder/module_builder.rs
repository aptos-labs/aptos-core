// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    ast::{
        AccessSpecifier, Address, Attribute, AttributeValue, BehaviorKind, Condition,
        ConditionKind, Exp, ExpData, FrameSpec, FriendDecl, FunParamAccessOf, LemmaDecl, LemmaId,
        MemoryLabel, MemoryRange, ModuleName, Operation, Pattern, Proof, PropertyBag,
        PropertyValue, QualifiedSymbol, Spec, SpecBlockInfo, SpecBlockTarget, SpecFunDecl,
        SpecVarDecl, TempIndex, UseDecl, Value,
    },
    builder::{
        exp_builder::{ExpTranslator, OldExpStatus},
        model_builder::{
            ConstEntry, EntryVisibility, FunEntry, LocalVarEntry, ModelBuilder,
            SpecOrBuiltinFunEntry, StructLayout, StructVariant,
        },
    },
    constant_folder::ConstantFolder,
    exp_rewriter::{BinderRenamer, ExpRewriter, ExpRewriterFunctions, RewriteTarget},
    intrinsics::process_intrinsic_declaration,
    metadata::lang_feature_versions::LANGUAGE_VERSION_FOR_PUBLIC_STRUCT,
    model::{
        self, EqIgnoringLoc, FieldData, FieldId, FunId, FunctionData, FunctionKind, FunctionLoc,
        Loc, ModuleId, MoveIrLoc, NamedConstantData, NamedConstantId, NodeId, Parameter, SchemaId,
        SpecFunId, SpecVarId, StructData, StructId, TypeParameter, TypeParameterKind, UserId,
    },
    pragmas::{
        is_pragma_valid_for_block, is_property_valid_for_condition, valid_pragmas_for_block,
        CONDITION_DEACTIVATED_PROP, CONDITION_EXPORT_PROP, CONDITION_INJECTED_PROP,
        INLINE_KEEP_ENTRY_STATE_ABORTS_PRAGMA, INTRINSIC_PRAGMA, SPLIT_VCS_BY_ASSERT_PRAGMA,
        WEIGHT_PROP,
    },
    symbol::{Symbol, SymbolPool},
    ty::{
        Constraint, ConstraintContext, ErrorMessageContext, PrimitiveType, Type, Variance,
        BOOL_TYPE,
    },
    well_known::{self},
    LanguageVersion,
};
use codespan_reporting::diagnostic::Severity;
use itertools::Itertools;
use legacy_move_compiler::{
    expansion::ast as EA,
    parser::ast as PA,
    shared::{unique_map::UniqueMap, Identifier, Name},
};
use move_binary_format::file_format::Visibility;
use move_core_types::ability::{Ability, AbilitySet};
use move_ir_types::location::{sp, Spanned};
use regex::Regex;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    default::Default,
    fmt,
};

#[derive(Debug)]
pub(crate) struct ModuleBuilder<'env, 'translator> {
    pub parent: &'translator mut ModelBuilder<'env>,
    /// Id of the currently build module.
    pub module_id: ModuleId,
    /// Name of the currently build module.
    pub module_name: ModuleName,
    /// Translated use declarations.
    pub use_decls: Vec<UseDecl>,
    /// Translated friend declarations.
    pub friend_decls: Vec<FriendDecl>,
    /// Location of a friend/package visibility modifier in the current module
    pub friend_visibility_loc: Option<move_ir_types::location::Loc>,
    /// Location of a package visibility modifier in the current module
    pub package_fun_loc: Option<move_ir_types::location::Loc>,
    /// Set of functions with package visibility in the current module
    pub package_funs: BTreeSet<FunId>,
    /// Set of structs with package visibility in the current module
    pub package_structs: BTreeSet<StructId>,
    /// Translated specification functions.
    pub spec_funs: Vec<SpecFunDecl>,
    /// During the definition analysis, the index into `spec_funs` we are currently
    /// handling
    pub spec_fun_index: usize,
    /// Translated specification variables.
    pub spec_vars: Vec<SpecVarDecl>,
    /// Translated function specifications.
    pub fun_specs: BTreeMap<Symbol, Spec>,
    /// A transient container for an spec inlined in code.
    pub inline_spec_builder: Spec,
    /// Translated function definitions, if we are compiling Move code
    pub fun_defs: BTreeMap<Symbol, Exp>,
    /// Translated access specifiers, if we are compiling Move code
    pub fun_access_specifiers: BTreeMap<Symbol, Vec<AccessSpecifier>>,
    /// Access specifiers for function-typed parameters (from `modifies_of`/`reads_of`)
    pub fun_param_access_of: BTreeMap<Symbol, Vec<FunParamAccessOf>>,
    /// Access specifiers for function-typed struct fields (from `modifies_of`/`reads_of` in struct spec)
    pub struct_field_access_of: BTreeMap<Symbol, Vec<FunParamAccessOf>>,
    /// Translated struct specifications.
    pub struct_specs: BTreeMap<Symbol, Spec>,
    /// Translated module spec
    pub module_spec: Spec,
    /// Spec block infos.
    pub spec_block_infos: Vec<SpecBlockInfo>,
    /// Let bindings for the current spec block, characterized by a boolean indicating whether
    /// post state is active and the node id of the original expression of the let.
    pub spec_block_lets: BTreeMap<Symbol, (bool, NodeId)>,
    /// Shared state label map for the current spec block. Ensures that the same label name
    /// (e.g. `S`) used in different conditions within the same spec block maps to the same
    /// MemoryLabel (GlobalId).
    pub spec_block_state_labels: BTreeMap<Symbol, MemoryLabel>,
    /// Translated lemma declarations.
    pub lemmas: Vec<LemmaDecl>,
    /// Map from lemma name to index in `lemmas` vec (used for resolution during proof analysis).
    pub lemma_name_to_idx: BTreeMap<Symbol, usize>,
}

/// A value which we pass in to spec block analyzers, describing the resolved target of the spec
/// block.
#[derive(Debug)]
pub enum SpecBlockContext {
    Module,
    Struct(QualifiedSymbol),
    Function(QualifiedSymbol),
    FunctionCodeV2(
        QualifiedSymbol,                                  // function name
        BTreeMap<Symbol, (Loc, Type, Option<TempIndex>)>, // local variables
        Option<(Pattern, Type)>,                          // for lambda
    ),
    Schema(QualifiedSymbol),
}

impl SpecBlockContext {
    pub fn allow_old(&self) -> bool {
        use SpecBlockContext::*;
        !matches!(self, FunctionCodeV2(_, _, None))
    }

    pub fn name(&self) -> Option<&QualifiedSymbol> {
        use SpecBlockContext::*;
        match self {
            Struct(name, ..) | FunctionCodeV2(name, ..) | Schema(name, ..) => Some(name),
            _ => None,
        }
    }
}

impl fmt::Display for SpecBlockContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use SpecBlockContext::*;
        match self {
            Module => write!(f, "module context")?,
            Struct(..) => write!(f, "struct context")?,
            Function(..) => write!(f, "function context")?,
            FunctionCodeV2(..) => write!(f, "code context")?,
            Schema(..) => write!(f, "schema context")?,
        }
        Ok(())
    }
}

/// # Entry Points

impl<'env, 'translator> ModuleBuilder<'env, 'translator> {
    pub fn new(
        parent: &'translator mut ModelBuilder<'env>,
        module_id: ModuleId,
        module_name: ModuleName,
    ) -> Self {
        Self {
            parent,
            module_id,
            module_name,
            use_decls: vec![],
            friend_visibility_loc: None,
            package_fun_loc: None,
            package_funs: BTreeSet::new(),
            package_structs: BTreeSet::new(),
            friend_decls: vec![],
            spec_funs: vec![],
            inline_spec_builder: Spec::default(),
            spec_fun_index: 0,
            spec_vars: vec![],
            fun_specs: BTreeMap::new(),
            fun_defs: BTreeMap::new(),
            fun_access_specifiers: BTreeMap::new(),
            fun_param_access_of: BTreeMap::new(),
            struct_field_access_of: BTreeMap::new(),
            struct_specs: BTreeMap::new(),
            module_spec: Spec::default(),
            spec_block_infos: Default::default(),
            spec_block_lets: BTreeMap::new(),
            spec_block_state_labels: BTreeMap::new(),
            lemmas: Vec::new(),
            lemma_name_to_idx: BTreeMap::new(),
        }
    }

    /// Translates the given module definition from the Move compiler's expansion phase,
    /// optionally combined with a compiled module (bytecode) and a source map, and enters it into
    /// this global environment. Any type check or others errors encountered will be collected
    /// in the environment for later processing. Dependencies of this module are guaranteed to
    /// have been analyzed and being already part of the environment.
    ///
    /// If no `BytecodeModule` is provided, the Move function definitions will be translated
    /// as well.
    ///
    /// Translation happens in three phases:
    ///
    /// 1. In the *declaration analysis*, we collect all information about structs, functions,
    ///    spec functions, spec vars, and schemas in a module. We do not yet analyze function
    ///    bodies, conditions, and invariants, which we can only analyze after we know all
    ///    global declarations (declaration of globals is order independent, and they can have
    ///    cyclic references).
    /// 2. In the *definition analysis*, we visit the definitions we have skipped in step (1),
    ///    specifically analyzing and type checking expressions and schema inclusions.
    /// 3. In the *population phase*, we populate the global environment with the information
    ///    from this module.
    pub fn translate(&mut self, loc: Loc, module_def: EA::ModuleDefinition) {
        self.decl_ana(&module_def);
        self.def_ana(&module_def);
        self.synthesize_validity_slots();
        self.collect_spec_block_infos(&module_def);
        let attrs = self.translate_attributes(&module_def.attributes);
        self.populate_and_finalize_env(loc, attrs);
    }
}

impl ModuleBuilder<'_, '_> {
    /// Shortcut for accessing the symbol pool.
    pub fn symbol_pool(&self) -> &SymbolPool {
        self.parent.env.symbol_pool()
    }

    /// Qualifies the given symbol by the current module.
    pub fn qualified_by_module(&self, sym: Symbol) -> QualifiedSymbol {
        QualifiedSymbol {
            module_name: self.module_name.clone(),
            symbol: sym,
        }
    }

    /// Qualifies the given name by the current module.
    fn qualified_by_module_from_name(&self, name: &Name) -> QualifiedSymbol {
        let sym = self.symbol_pool().make(&name.value);
        self.qualified_by_module(sym)
    }

    /// Converts a ModuleAccess into its parts, an optional ModuleName and base name.
    pub fn module_access_to_parts(
        &self,
        access: &EA::ModuleAccess,
    ) -> (Option<ModuleName>, Symbol, Option<Symbol>) {
        let pool = self.symbol_pool();
        match &access.value {
            EA::ModuleAccess_::Name(n) => (None, pool.make(n.value.as_str()), None),
            EA::ModuleAccess_::ModuleAccess(m, n, v) => {
                let loc = self.parent.to_loc(&m.loc);
                let addr_bytes = self.parent.resolve_address(&loc, &m.value.address);
                let module_name = ModuleName::from_address_bytes_and_name(
                    addr_bytes,
                    pool.make(m.value.module.0.value.as_str()),
                );
                (
                    Some(module_name),
                    pool.make(n.value.as_str()),
                    v.map(|v| pool.make(v.value.as_str())),
                )
            },
        }
    }

    /// Converts a ModuleAccess into a qualified symbol which can be used for lookup of
    /// types or functions. If the access has a struct variant, an error is produced.
    pub fn module_access_to_qualified(&self, access: &EA::ModuleAccess) -> QualifiedSymbol {
        let (_, access) = self.check_no_variant_and_convert_maccess(access);
        let (qsym, _) = self.module_access_to_qualified_with_variant(&access);
        qsym
    }

    pub fn is_variant(maccess: &EA::ModuleAccess) -> bool {
        matches!(
            maccess.value,
            EA::ModuleAccess_::ModuleAccess(_, _, Some(_))
        )
    }

    /// If `maccess` takes the form `ModuleAccess(M, _, Some(V))`,
    /// check `M::V` is a struct/enum, constant or schema,
    /// if so, return the form `ModuleAccess(M, V, None)`,
    /// see how `maccess` is created by
    /// function `name_access_chain` in `expansion/translate.rs`
    pub fn check_no_variant_and_convert_maccess(
        &self,
        maccess: &EA::ModuleAccess,
    ) -> (bool, EA::ModuleAccess) {
        if let EA::ModuleAccess_::ModuleAccess(mident, _, Some(var_name)) = &maccess.value {
            let addr = self
                .parent
                .resolve_address(&self.parent.to_loc(&mident.loc), &mident.value.address);
            let name = self
                .symbol_pool()
                .make(mident.value.module.0.value.as_str());
            let module_name = ModuleName::from_address_bytes_and_name(addr, name);
            let var_name_sym = self.symbol_pool().make(var_name.value.as_str());
            let qualitifed_name = QualifiedSymbol {
                module_name,
                symbol: var_name_sym,
            };
            if self.parent.struct_table.contains_key(&qualitifed_name)
                || self.parent.spec_schema_table.contains_key(&qualitifed_name)
                || self.parent.const_table.contains_key(&qualitifed_name)
            {
                let new_maccess = sp(
                    maccess.loc,
                    EA::ModuleAccess_::ModuleAccess(*mident, *var_name, None),
                );
                (true, new_maccess)
            } else {
                self.parent.env.error(
                    &self.parent.to_loc(&maccess.loc),
                    "variants not allowed in this context",
                );
                (false, maccess.clone())
            }
        } else {
            (true, maccess.clone())
        }
    }

    /// Converts a ModuleAccess into a qualified symbol which can be used for lookup of
    /// types or functions, plus an optional struct variant.
    pub fn module_access_to_qualified_with_variant(
        &self,
        access: &EA::ModuleAccess,
    ) -> (QualifiedSymbol, Option<Symbol>) {
        let (module_name_opt, symbol, variant) = self.module_access_to_parts(access);
        let module_name = module_name_opt.unwrap_or_else(|| self.module_name.clone());
        (
            QualifiedSymbol {
                module_name,
                symbol,
            },
            variant,
        )
    }

    /// Creates a SpecBlockContext from the given SpecBlockTarget. The context is used during
    /// definition analysis when visiting a schema block member (condition, invariant, etc.).
    /// This returns None if the SpecBlockTarget cannot be resolved; error reporting happens
    /// at caller side.
    fn get_spec_block_context(&self, target: &EA::SpecBlockTarget) -> Option<SpecBlockContext> {
        match &target.value {
            EA::SpecBlockTarget_::Code => None,
            EA::SpecBlockTarget_::Member(name, _) => {
                let qsym = self.qualified_by_module_from_name(name);
                if self.parent.fun_table.contains_key(&qsym) {
                    Some(SpecBlockContext::Function(qsym))
                } else if self.parent.struct_table.contains_key(&qsym) {
                    Some(SpecBlockContext::Struct(qsym))
                } else {
                    None
                }
            },
            EA::SpecBlockTarget_::Schema(name, _) => {
                let qsym = self.qualified_by_module_from_name(name);
                if self.parent.spec_schema_table.contains_key(&qsym) {
                    Some(SpecBlockContext::Schema(qsym))
                } else {
                    None
                }
            },
            EA::SpecBlockTarget_::Module => Some(SpecBlockContext::Module),
        }
    }
}

/// # Ability Analysis

impl ModuleBuilder<'_, '_> {
    pub(crate) fn translate_abilities(&self, set: &EA::AbilitySet) -> AbilitySet {
        let mut abilities = AbilitySet::EMPTY;
        if set.has_ability_(PA::Ability_::Key) {
            abilities = abilities.add(Ability::Key)
        }
        if set.has_ability_(PA::Ability_::Store) {
            abilities = abilities.add(Ability::Store)
        }
        if set.has_ability_(PA::Ability_::Copy) {
            abilities = abilities.add(Ability::Copy)
        }
        if set.has_ability_(PA::Ability_::Drop) {
            abilities = abilities.add(Ability::Drop)
        }
        abilities
    }
}

/// # Attribute Analysis

impl ModuleBuilder<'_, '_> {
    pub fn translate_attributes(&mut self, attrs: &EA::Attributes) -> Vec<Attribute> {
        attrs
            .iter()
            .map(|(_, _, attr)| self.translate_attribute(attr))
            .collect()
    }

    pub fn translate_attribute(&mut self, attr: &EA::Attribute) -> Attribute {
        let node_id = self
            .parent
            .env
            .new_node(self.parent.to_loc(&attr.loc), Type::Tuple(vec![]));
        match &attr.value {
            EA::Attribute_::Name(n) => {
                let sym = self.symbol_pool().make(n.value.as_str());
                Attribute::Apply(node_id, sym, vec![])
            },
            EA::Attribute_::Parameterized(n, vs) => {
                let sym = self.symbol_pool().make(n.value.as_str());
                Attribute::Apply(node_id, sym, self.translate_attributes(vs))
            },
            EA::Attribute_::Assigned(n, v) => {
                let value_node_id = self
                    .parent
                    .env
                    .new_node(self.parent.to_loc(&v.loc), Type::Tuple(vec![]));
                let v = match &v.value {
                    EA::AttributeValue_::Value(val) => {
                        let val = if let Some((val, _)) = ExpTranslator::new(self)
                            .translate_value_free(val, &ErrorMessageContext::General)
                        {
                            val
                        } else {
                            // Error reported
                            Value::Bool(false)
                        };
                        AttributeValue::Value(value_node_id, val)
                    },
                    EA::AttributeValue_::Module(mident) => {
                        let addr_bytes = self.parent.resolve_address(
                            &self.parent.to_loc(&mident.loc),
                            &mident.value.address,
                        );
                        let module_name = ModuleName::from_address_bytes_and_name(
                            addr_bytes,
                            self.symbol_pool()
                                .make(mident.value.module.0.value.as_str()),
                        );
                        // TODO support module attributes more than via empty string
                        AttributeValue::Name(
                            value_node_id,
                            Some(module_name),
                            self.symbol_pool().make(""),
                        )
                    },
                    EA::AttributeValue_::ModuleAccess(macc) => match macc.value {
                        EA::ModuleAccess_::Name(n) => AttributeValue::Name(
                            value_node_id,
                            None,
                            self.symbol_pool().make(n.value.as_str()),
                        ),
                        EA::ModuleAccess_::ModuleAccess(mident, n, _) => {
                            let (_, macc) = self.check_no_variant_and_convert_maccess(macc);
                            let addr_bytes = self.parent.resolve_address(
                                &self.parent.to_loc(&macc.loc),
                                &mident.value.address,
                            );
                            let module_name = ModuleName::from_address_bytes_and_name(
                                addr_bytes,
                                self.symbol_pool()
                                    .make(mident.value.module.0.value.as_str()),
                            );
                            AttributeValue::Name(
                                value_node_id,
                                Some(module_name),
                                self.symbol_pool().make(n.value.as_str()),
                            )
                        },
                    },
                };
                Attribute::Assign(node_id, self.symbol_pool().make(n.value.as_str()), v)
            },
        }
    }
}

/// # Declaration Analysis

impl ModuleBuilder<'_, '_> {
    /// Pre-declare this module's structs so a lemma signature pre-registered
    /// before the module is analyzed can name them. `decl_ana` declares them
    /// again on the real builder and tolerates the repeat.
    pub(crate) fn pre_declare_structs(&mut self, module_def: &EA::ModuleDefinition) {
        for (name, struct_def) in module_def.structs.key_cloned_iter() {
            self.decl_ana_struct(&name, struct_def);
        }
    }

    /// Pre-register lemma declarations from spec blocks so cross-module references
    /// resolve regardless of module processing order.
    pub(crate) fn pre_register_lemma_decls(&mut self, module_def: &EA::ModuleDefinition) {
        for spec in &module_def.specs {
            for member in &spec.value.members {
                use EA::SpecBlockMember_::*;
                let loc = self.parent.env.to_loc(&member.loc);
                if let Lemma {
                    name, signature, ..
                } = &member.value
                {
                    self.decl_ana_lemma(&loc, name, signature);
                }
            }
        }
    }

    fn decl_ana(&mut self, module_def: &EA::ModuleDefinition) {
        for (name, struct_def) in module_def.structs.key_cloned_iter() {
            self.decl_ana_struct(&name, struct_def);
        }
        for (name, fun_def) in module_def.functions.key_cloned_iter() {
            self.decl_ana_fun(&name, fun_def);
        }
        for (name, const_def) in module_def.constants.key_cloned_iter() {
            self.decl_ana_const(&name, const_def);
        }
        for spec in &module_def.specs {
            self.decl_ana_spec_block(spec);
        }
        for use_decl in &module_def.use_decls {
            self.decl_ana_use_decl(use_decl)
        }
        for (friend_mod_id, friend) in module_def.friends.key_cloned_iter() {
            self.decl_ana_friend_decl(&friend_mod_id, &friend.loc);
        }
        // we have collected all package and friend visibilities in the current module
        // and friend declarations in the current module, before we can check their compatibility
        self.check_visibility_compatibility();
    }

    fn decl_ana_const(&mut self, name: &PA::ConstantName, def: &EA::Constant) {
        let qsym = self.qualified_by_module_from_name(&name.0);
        if self.parent.const_table.contains_key(&qsym) {
            self.parent.env.error(
                &self.parent.to_loc(&name.loc()),
                &format!("duplicate declaration of const `{}`", name.value()),
            )
        }
        let (move_visibility, has_package_visibility) = match def.visibility {
            EA::Visibility::Public(_) => (Visibility::Public, false),
            EA::Visibility::Friend(loc) => {
                if self.friend_visibility_loc.is_none() {
                    self.friend_visibility_loc = Some(loc);
                }
                (Visibility::Friend, false)
            },
            EA::Visibility::Internal => (Visibility::Private, false),
            EA::Visibility::Package(loc) => {
                if self.package_fun_loc.is_none() {
                    self.package_fun_loc = Some(loc);
                }
                (Visibility::Friend, true)
            },
        };
        let attributes = self.translate_attributes(&def.attributes);
        let mut et = ExpTranslator::new(self);
        et.set_translate_move_fun();
        let loc = et.to_loc(&def.loc);
        let ty = et.translate_type(&def.signature);
        et.parent.parent.define_const(qsym, ConstEntry {
            loc,
            ty,
            value: Value::Bool(false), // dummy value, actual will be assigned in def_ana
            visibility: EntryVisibility::SpecAndImpl,
            move_visibility,
            has_package_visibility,
            users: BTreeSet::new(),
            attributes,
        });
    }

    fn decl_ana_struct(&mut self, name: &PA::StructName, def: &EA::StructDefinition) {
        let qsym = self.qualified_by_module_from_name(&name.0);
        let def_loc = self.parent.to_loc(&def.loc);
        // The same definition, pre-declared for lemma signatures, is not a
        // duplicate; a different definition under the same name is.
        if self
            .parent
            .struct_table
            .get(&qsym)
            .is_some_and(|entry| entry.loc != def_loc)
        {
            self.parent.env.error(
                &self.parent.to_loc(&name.loc()),
                &format!("duplicate declaration of `{}`", name.value()),
            )
        }
        let struct_id = StructId::new(qsym.symbol);
        let attrs = self.translate_attributes(&def.attributes);
        let abilities = self.translate_abilities(&def.abilities);
        let visibility = match def.visibility {
            EA::Visibility::Public(_) => Visibility::Public,
            EA::Visibility::Friend(loc) => {
                if self.friend_visibility_loc.is_none() {
                    self.friend_visibility_loc = Some(loc);
                }
                Visibility::Friend
            },
            EA::Visibility::Internal => Visibility::Private,
            EA::Visibility::Package(loc) => {
                if self.package_fun_loc.is_none() {
                    self.package_fun_loc = Some(loc);
                }
                self.package_structs.insert(struct_id);
                Visibility::Friend
            },
        };
        let mut et = ExpTranslator::new(self);
        et.set_translate_move_fun();
        let type_params = et.analyze_and_add_type_params(
            def.type_parameters
                .iter()
                .map(|s| (&s.name, &s.constraints, s.is_phantom)),
        );
        et.parent.parent.define_struct(
            et.to_loc(&def.loc),
            attrs,
            qsym,
            et.parent.module_id,
            struct_id,
            abilities,
            type_params,
            StructLayout::None, // will be filled in during definition analysis,
            matches!(def.layout, EA::StructLayout::Native(_)),
            visibility,
        );
    }

    fn decl_ana_fun(&mut self, name: &PA::FunctionName, def: &EA::Function) {
        let qsym = self.qualified_by_module_from_name(&name.0);
        if self.parent.fun_table.contains_key(&qsym) {
            self.parent.env.error(
                &self.parent.to_loc(&name.loc()),
                &format!("duplicate declaration of `{}`", name.value()),
            )
        }
        let fun_id = FunId::new(qsym.symbol);
        let visibility = match def.visibility {
            EA::Visibility::Public(_) => Visibility::Public,
            EA::Visibility::Friend(loc) => {
                if self.friend_visibility_loc.is_none() {
                    self.friend_visibility_loc = Some(loc);
                }
                Visibility::Friend
            },
            EA::Visibility::Internal => Visibility::Private,
            EA::Visibility::Package(loc) => {
                if self.package_fun_loc.is_none() {
                    self.package_fun_loc = Some(loc);
                }
                self.package_funs.insert(fun_id);
                Visibility::Friend
            },
        };
        let attributes = self.translate_attributes(&def.attributes);
        let mut et = ExpTranslator::new(self);
        et.set_translate_move_fun();
        et.enter_scope();
        let type_params = et.analyze_and_add_type_params(
            def.signature
                .type_parameters
                .iter()
                .map(|(n, a)| (n, a, false)),
        );
        et.enter_scope();
        let params = et.analyze_and_add_params(&def.signature.parameters, true);
        let result_type = et.translate_type(&def.signature.return_type);
        let kind = if def.entry.is_some() {
            if def.inline {
                et.error(&et.to_loc(&def.loc), "An entry function cannot be inlined.");
            }
            FunctionKind::Entry
        } else if def.inline {
            FunctionKind::Inline
        } else {
            FunctionKind::Regular
        };
        let is_native = matches!(def.body.value, EA::FunctionBody_::Native);
        let def_loc = et.to_loc(&def.loc);
        let name_loc = et.to_loc(&name.loc());
        let result_type_loc = et.to_loc(&def.signature.return_type.loc);
        et.parent.parent.define_fun(qsym.clone(), FunEntry {
            loc: def_loc.clone(),
            name_loc,
            result_type_loc,
            module_id: et.parent.module_id,
            fun_id,
            visibility,
            is_native,
            kind,
            type_params: type_params.clone(),
            params: params.clone(),
            result_type: result_type.clone(),
            attributes,
            inline_specs: def.specs.clone(),
        });
    }

    fn decl_ana_use_decl(&mut self, use_decl: &PA::UseDecl) {
        // Get information from the parser AST
        let (mid, malias, members) = match use_decl {
            PA::UseDecl {
                attributes: _,
                use_: PA::Use::Module(mid, malias),
            } => (*mid, *malias, vec![]),
            PA::UseDecl {
                attributes: _,
                use_: PA::Use::Members(mid, members),
            } => (*mid, None, members.clone()),
        };

        // Unfortunately, parser did not attach location for whole use statement, so compute it.
        let last_name = if !members.is_empty() {
            let (name, alias) = &members[members.len() - 1];
            if let Some(a) = alias {
                Some(*a)
            } else {
                Some(*name)
            }
        } else {
            malias.map(|a| a.0)
        };
        let loc = self.join_loc_from_names(&mid.value.module.0, &last_name);

        // Now determine address and resolve module if possible.
        let (given_addr, resolved_addr) = match mid.value.address.value {
            PA::LeadingNameAccess_::Name(x) => {
                let addr_alias = self.symbol_pool().make(x.value.as_str());
                let addr = Address::Symbolic(addr_alias);
                if let Some(num) = self.parent.env.resolve_address_alias(addr_alias) {
                    (addr, Address::Numerical(num))
                } else {
                    (addr.clone(), addr)
                }
            },
            PA::LeadingNameAccess_::AnonymousAddress(num) => {
                let addr = Address::Numerical(num.into_inner());
                (addr.clone(), addr)
            },
        };
        let module_sym = self.symbol_pool().make(mid.value.module.0.value.as_str());
        let module_name = ModuleName::new(given_addr, module_sym);
        let module_id = self
            .parent
            .module_table
            .get(&ModuleName::new(resolved_addr, module_sym))
            .copied();
        self.use_decls.push(UseDecl {
            loc,
            module_name,
            module_id,
            alias: malias.map(|n| self.symbol_pool().make(n.value().as_str())),
            members: members
                .into_iter()
                .map(|(name, alias)| {
                    (
                        self.join_loc_from_names(&name, &alias),
                        self.symbol_pool().make(name.value.as_str()),
                        alias.map(|a| self.symbol_pool().make(a.value.as_str())),
                    )
                })
                .collect(),
        });
    }

    fn decl_ana_friend_decl(
        &mut self,
        friend_mod_id: &EA::ModuleIdent,
        friend_loc: &move_ir_types::location::Loc,
    ) {
        // Get various information about the declared friend module.
        let addr = self.parent.resolve_address(
            &self.parent.to_loc(&friend_mod_id.loc),
            &friend_mod_id.value.address,
        );
        let name = self
            .symbol_pool()
            .make(friend_mod_id.value.module.0.value.as_str());
        let module_name = ModuleName::from_address_bytes_and_name(addr, name);
        let loc = self.parent.to_loc(friend_loc);
        // Add a corresponding friend declaration.
        self.friend_decls.push(FriendDecl {
            loc,
            module_name,
            module_id: None, // will be filled in later after all modules have an id.
        });
    }

    /// Helper to join locations from names
    fn join_loc_from_names(&self, n1: &Name, n2_opt: &Option<Name>) -> Loc {
        let loc1 = self.parent.env.to_loc(&n1.loc);
        if let Some(n2) = n2_opt {
            let loc2 = self.parent.env.to_loc(&n2.loc);
            Loc::new(loc1.file_id(), loc1.span().merge(loc2.span()))
        } else {
            loc1
        }
    }

    fn decl_ana_spec_block(&mut self, block: &EA::SpecBlock) {
        // Ghost field declarations must be registered at declaration time:
        // function bodies — whose inline spec blocks may reference ghost
        // fields — are translated before struct spec blocks are
        // definition-analyzed.
        if let Some(SpecBlockContext::Struct(struct_name)) =
            self.get_spec_block_context(&block.value.target)
        {
            for member in &block.value.members {
                if let EA::SpecBlockMember_::Variable {
                    is_global: false,
                    is_ghost: true,
                    name,
                    type_parameters,
                    type_,
                    init,
                } = &member.value
                {
                    let loc = self.parent.env.to_loc(&member.loc);
                    self.decl_ana_ghost_field(
                        &loc,
                        &struct_name,
                        name,
                        type_parameters,
                        type_,
                        init,
                    );
                }
            }
        }
        for member in &block.value.members {
            self.decl_ana_spec_block_member(member)
        }
        // If this is a schema spec block, process its declaration.
        if let EA::SpecBlockTarget_::Schema(name, type_params) = &block.value.target.value {
            self.decl_ana_schema(block, name, type_params.iter().map(|(n, a)| (n, a)));
        }
    }

    /// Process any spec block members which introduce global declarations.
    fn decl_ana_spec_block_member(&mut self, member: &EA::SpecBlockMember) {
        use EA::SpecBlockMember_::*;
        let loc = self.parent.env.to_loc(&member.loc);
        match &member.value {
            Function {
                uninterpreted,
                name,
                signature,
                ..
            } => self.decl_ana_spec_fun(&loc, *uninterpreted, name, signature),
            Variable {
                is_global: true,
                is_ghost: _,
                name,
                type_,
                type_parameters,
                init: _,
            } => self.decl_ana_global_var(
                &loc,
                name,
                type_parameters.iter().map(|(n, a)| (n, a)),
                type_,
            ),
            Lemma {
                name, signature, ..
            } => self.decl_ana_lemma(&loc, name, signature),
            _ => {},
        }
    }

    fn decl_ana_spec_fun(
        &mut self,
        loc: &Loc,
        uninterpreted: bool,
        name: &PA::FunctionName,
        signature: &EA::FunctionSignature,
    ) {
        let name = self.symbol_pool().make(&name.0.value);
        let (type_params, params, result_type) = self.decl_ana_signature(signature, false);
        // Eliminate references in parameters and result type for spec functions,
        // but keep &mut parameters as-is since they have dual-state semantics.
        // `derive_spec_fun` does the same when generating spec functions from general move functions
        let params = params
            .into_iter()
            .map(|Parameter(sym, ty, loc)| {
                if ty.is_mutable_reference() {
                    Parameter(sym, ty, loc)
                } else {
                    Parameter(sym, ty.skip_reference().clone(), loc)
                }
            })
            .collect_vec();
        let result_type = result_type.skip_reference().clone();

        // Add the function to the symbol table.
        let fun_id = SpecFunId::new(self.spec_funs.len());
        self.parent.define_spec_or_builtin_fun(
            self.qualified_by_module(name),
            SpecOrBuiltinFunEntry {
                loc: loc.clone(),
                oper: Operation::SpecFunction(self.module_id, fun_id, MemoryRange::default()),
                type_params: type_params.clone(),
                type_param_constraints: BTreeMap::default(),
                params: params.clone(),
                result_type: result_type.clone(),
                visibility: EntryVisibility::Spec,
            },
        );

        // Add a prototype of the SpecFunDecl to the module build. This
        // will for now have an empty body which we fill in during a 2nd pass.
        let fun_decl = SpecFunDecl {
            loc: loc.clone(),
            name,
            type_params,
            params,
            result_type,
            used_memory: BTreeSet::new(),
            generic_used_memory: BTreeSet::new(),
            old_memory: BTreeSet::new(),
            generic_old_memory: BTreeSet::new(),
            uninterpreted,
            is_move_fun: false,
            is_native: false,
            body: None,
            callees: Default::default(),
            is_recursive: Default::default(),
            frame_spec: None,
            uses_old: false,
            insts_using_generic_type_reflection: Default::default(),
            spec: RefCell::new(Default::default()),
        };
        self.spec_funs.push(fun_decl);
    }

    /// Declaration-phase analysis for a lemma: register name, signature, and skeleton.
    /// This mirrors `decl_ana_spec_fun` so that lemma names are available during `def_ana`.
    fn decl_ana_lemma(
        &mut self,
        loc: &Loc,
        name: &PA::FunctionName,
        signature: &EA::FunctionSignature,
    ) {
        let lemma_sym = self.symbol_pool().make(name.0.value.as_str());
        let (type_params, params, result_type) = self.decl_ana_signature(signature, false);

        if !result_type.is_unit() {
            self.parent.error(loc, "lemma must have unit return type");
        }

        // Register in fun_table so condition analysis can find parameters.
        let lemma_qsym = self.qualified_by_module(lemma_sym);
        let fun_id = FunId::new(lemma_sym);
        let fun_entry = FunEntry {
            loc: loc.clone(),
            name_loc: loc.clone(),
            result_type_loc: loc.clone(),
            module_id: self.module_id,
            fun_id,
            visibility: Visibility::Private,
            is_native: false,
            kind: FunctionKind::Lemma,
            type_params: type_params.clone(),
            params: params.clone(),
            result_type: Type::unit(),
            attributes: vec![],
            inline_specs: BTreeMap::new(),
        };
        self.parent.fun_table.insert(lemma_qsym.clone(), fun_entry);

        // Register the lemma skeleton (without conditions or proof).
        let idx = self.lemmas.len();
        self.lemma_name_to_idx.insert(lemma_sym, idx);
        self.parent
            .lemma_decl_table
            .insert(lemma_qsym, (self.module_id, idx, params.clone()));
        self.lemmas.push(LemmaDecl {
            loc: loc.clone(),
            name: lemma_sym,
            type_params,
            params,
            conditions: vec![],
            properties: Default::default(),
            proof: None,
            decreases: None,
            recursion_group: None,
        });
    }

    fn decl_ana_signature(
        &mut self,
        signature: &EA::FunctionSignature,
        for_move_fun: bool,
    ) -> (Vec<TypeParameter>, Vec<Parameter>, Type) {
        let et = &mut ExpTranslator::new(self);
        if for_move_fun {
            et.set_translate_move_fun()
        }
        let type_params = et.analyze_and_add_type_params(
            signature.type_parameters.iter().map(|(n, a)| (n, a, false)),
        );
        et.enter_scope();
        let params = et.analyze_and_add_params(&signature.parameters, for_move_fun);
        let result_type = et.translate_type(&signature.return_type);
        et.finalize_types(true);
        (type_params, params, result_type)
    }

    fn decl_ana_global_var<'a, I>(
        &mut self,
        loc: &Loc,
        name: &Name,
        type_params: I,
        type_: &EA::Type,
    ) where
        I: IntoIterator<Item = (&'a Name, &'a EA::AbilitySet)>,
    {
        let name = self.symbol_pool().make(name.value.as_str());
        let (type_params, type_) = {
            let et = &mut ExpTranslator::new(self);
            let type_params =
                et.analyze_and_add_type_params(type_params.into_iter().map(|(n, a)| (n, a, false)));
            let type_ = et.translate_type(type_);
            (type_params, type_)
        };
        if type_.is_reference() {
            self.parent.error(
                loc,
                &format!(
                    "`{}` cannot have reference type",
                    name.display(self.symbol_pool())
                ),
            )
        }
        // Add the variable to the symbol table.
        let var_id = SpecVarId::new(self.spec_vars.len());
        self.parent.define_spec_var(
            loc,
            self.qualified_by_module(name),
            self.module_id,
            var_id,
            type_params.clone(),
            type_.clone(),
        );
        // Add the variable to the module builder. For now, the init expression stays unset.
        let var_decl = SpecVarDecl {
            loc: loc.clone(),
            name,
            type_params,
            type_,
            init: None,
        };
        self.spec_vars.push(var_decl);
    }

    fn decl_ana_schema<'a, I>(&mut self, block: &EA::SpecBlock, name: &Name, type_params: I)
    where
        I: IntoIterator<Item = (&'a Name, &'a EA::AbilitySet)>,
    {
        let qsym = self.qualified_by_module_from_name(name);
        let mut et = ExpTranslator::new(self);
        et.enter_scope();
        let type_params =
            et.analyze_and_add_type_params(type_params.into_iter().map(|(n, a)| (n, a, false)));
        // Extract local variables.
        let mut vars = vec![];
        for member in &block.value.members {
            if let EA::SpecBlockMember_::Variable {
                is_global: false,
                is_ghost: false,
                name,
                type_,
                type_parameters,
                init: _,
            } = &member.value
            {
                if !type_parameters.is_empty() {
                    et.error(
                        &et.to_loc(&member.loc),
                        "schema variable cannot have type parameters",
                    );
                }
                let name = et.symbol_pool().make(&name.value);
                let type_ = et.translate_type(type_);
                vars.push(Parameter(name, type_, et.to_loc(&member.loc)));
            }
        }
        // Add schema declaration prototype to the symbol table.
        let loc = et.to_loc(&block.loc);
        self.parent
            .define_spec_schema(&loc, qsym, self.module_id, type_params, vars);
    }
}

/// # Definition Analysis

impl ModuleBuilder<'_, '_> {
    /// Returns `true` if language version is ok. Otherwise,
    /// issues an error message and returns `false`.
    pub fn test_language_version(
        &self,
        loc: &Loc,
        feature: &str,
        version_min: LanguageVersion,
    ) -> bool {
        if !self.parent.env.language_version().is_at_least(version_min) {
            self.parent.env.error(
                loc,
                &format!(
                    "not supported before language version `{}`: {}",
                    version_min, feature
                ),
            );
            false
        } else {
            true
        }
    }

    /// Evaluation of constant `key`
    /// Performed in depth-first way to detect cyclic dependency
    /// and constants are evaluated according to dependency relation
    fn eval_constant(
        &mut self,
        key: &PA::ConstantName,
        constant_map: &UniqueMap<PA::ConstantName, EA::Constant>,
        visiting: &mut Vec<(PA::ConstantName, Loc)>, // constants that are being traversed during dfs
        visited: &mut BTreeSet<PA::ConstantName>, // constants that are already visited during dfs
    ) {
        // Get all names from an expression
        // only recursively check on expression types supported in constant definition.
        fn get_names_from_const_exp(exp: &EA::Exp_) -> BTreeSet<Name> {
            let mut names = BTreeSet::new();
            let mut add_names = |v: &EA::Exp| {
                let set = get_names_from_const_exp(&v.value);
                for n in set.iter() {
                    names.insert(*n);
                }
            };
            match exp {
                EA::Exp_::Name(access, _) => {
                    names.insert(*access.value.get_name());
                },
                EA::Exp_::Call(_, _, _, exp_vec) | EA::Exp_::Vector(_, _, exp_vec) => {
                    exp_vec.value.iter().for_each(&mut add_names);
                },
                EA::Exp_::UnaryExp(_, exp) => {
                    add_names(exp);
                },
                EA::Exp_::BinopExp(exp1, _, exp2) => {
                    add_names(exp1);
                    add_names(exp2);
                },
                EA::Exp_::Block(seq) => {
                    for s in seq.iter() {
                        match &s.value {
                            EA::SequenceItem_::Seq(exp) | EA::SequenceItem_::Bind(_, exp) => {
                                add_names(exp);
                            },
                            _ => {},
                        }
                    }
                },
                _ => {},
            }
            names
        }
        if visited.contains(key) {
            return;
        }
        let qsym = self.qualified_by_module_from_name(&key.0);
        let loc = self
            .parent
            .const_table
            .get(&qsym)
            .expect("constant declared")
            .loc
            .clone();
        if let Some(index) = visiting.iter().position(|r| r.0 == *key) {
            self.parent.env.diag_with_labels(
                Severity::Error,
                &loc,
                &format!("Found recursive definition of a constant `{}`; cycle formed by definitions below", key),
                visiting[index..]
                    .to_vec()
                    .iter()
                    .map(|(name, loc)| (loc.clone(), format!("`{}` is defined here", name)))
                    .collect_vec(),
            );
            return;
        }
        visiting.push((*key, loc.clone()));
        if let Some(exp) = constant_map.get(key) {
            let names = get_names_from_const_exp(&exp.value.value);
            for name in names {
                let const_name = PA::ConstantName(name);
                let qsym = self.qualified_by_module_from_name(&name);
                if !self.parent.const_table.contains_key(&qsym) {
                    continue;
                }
                if visited.contains(&const_name) {
                    continue;
                }
                self.eval_constant(&const_name, constant_map, visiting, visited);
            }
            self.def_ana_constant(key, exp);
        }
        visited.insert(*key);
        visiting.pop();
    }

    /// Evaluation of constants in the module
    fn analyze_constants(&mut self, module_def: &EA::ModuleDefinition) {
        let mut visited = BTreeSet::new();
        let mut visiting = vec![];
        for (name, _) in module_def.constants.key_cloned_iter() {
            self.eval_constant(&name, &module_def.constants, &mut visiting, &mut visited);
        }
    }

    fn def_ana(&mut self, module_def: &EA::ModuleDefinition) {
        // Analyze all structs.
        for (name, def) in module_def.structs.key_cloned_iter() {
            self.def_ana_struct(&name, def);
        }

        // Re-check ghost field types for recursion now that every struct in
        // the module has its runtime layout: the declaration-time check
        // cannot see same-module runtime fields (layouts are still empty
        // then), so a cycle routed through another struct's runtime field
        // (e.g. `spec S { ghost g: Two; }` with `Two { b: Wrap<S> }`) is
        // only detectable here.
        self.check_ghost_field_recursion();

        // Analyze all constants.
        self.analyze_constants(module_def);

        // Analyze all schemas. This must be done before other things because schemas need to be
        // ready for inclusion. We also must do this recursively, so use a visited set to detect
        // cycles.
        {
            let schema_defs: BTreeMap<QualifiedSymbol, &EA::SpecBlock> = module_def
                .specs
                .iter()
                .filter_map(|block| {
                    if let EA::SpecBlockTarget_::Schema(name, ..) = &block.value.target.value {
                        let qsym = self.qualified_by_module_from_name(name);
                        Some((qsym, block))
                    } else {
                        None
                    }
                })
                .collect();
            let mut visited = BTreeSet::new();
            let mut visiting = vec![];
            for (name, block) in schema_defs.iter() {
                self.def_ana_schema(
                    &schema_defs,
                    &mut visited,
                    &mut visiting,
                    name.clone(),
                    block,
                );
            }
        }

        // Analyze all function definitions.
        for (name, fun_def) in module_def.functions.key_cloned_iter() {
            self.def_ana_fun(&name, fun_def);
        }

        // The rules for specs on inline functions are:
        // - an inline function can have in-body spec blocks; they are expanded into the
        //   caller and verified in the caller's context
        // - an inline function without function-typed parameters can have a function spec;
        //   in verify mode such a function is compiled to bytecode and checked against its
        //   spec, and if it is opaque, calls are retained and use the spec at call sites
        // - an inline function with function-typed parameters cannot have a function spec:
        //   its spec would need to refer to the behavior of lambda arguments, which is not
        //   supported (see move-prover/doc/dev/inline_fun_specs.md)

        // Analyze all module level spec blocks (except schemas)
        for spec in &module_def.specs {
            if matches!(spec.value.target.value, EA::SpecBlockTarget_::Schema(..)) {
                continue;
            }
            match self.get_spec_block_context(&spec.value.target) {
                Some(context) => {
                    match &context {
                        SpecBlockContext::Function(qsym) => {
                            let fun_decl = self
                                .parent
                                .fun_table
                                .get(qsym)
                                .expect("function defined")
                                .clone();
                            let loc = self.parent.to_loc(&spec.value.target.loc);

                            // Validate that the provided signature matches the declaration
                            // This is needed to separate spec and code in different compilation unit
                            if let EA::SpecBlockTarget_::Member(_, Some(signature)) =
                                &spec.value.target.value
                            {
                                self.validate_target_signature(&fun_decl, &loc, signature);
                            }

                            if fun_decl.kind == FunctionKind::Inline
                                && fun_decl
                                    .params
                                    .iter()
                                    .any(|Parameter(_, ty, _)| ty.is_function())
                            {
                                self.parent.error(
                                    &loc,
                                    "function spec blocks are not supported for inline \
                                     functions with function-typed parameters; those \
                                     functions are verified at each application site",
                                );
                            }
                        },
                        SpecBlockContext::Struct(..) | SpecBlockContext::Module => (),
                        SpecBlockContext::Schema(..) => {
                            unreachable!("schema spec blocks should be filtered early");
                        },
                        SpecBlockContext::FunctionCodeV2(..) => {
                            unreachable!("unexpected inline spec block appearing at module level");
                        },
                    }

                    // the actual analysis
                    self.def_ana_spec_block(&context, spec)
                },
                None => {
                    let loc = self.parent.to_loc(&spec.value.target.loc);
                    self.parent.error(&loc, "unresolved spec target");
                },
            }
        }
    }

    pub(crate) fn def_ana_code_spec_block(
        &mut self,
        spec_block: &EA::SpecBlock,
        context: SpecBlockContext,
    ) {
        for member in &spec_block.value.members {
            let loc = &self.parent.env.to_loc(&member.loc);
            match &member.value {
                EA::SpecBlockMember_::Condition {
                    kind,
                    properties,
                    exp,
                    additional_exps,
                } => {
                    if let Some(kind) = self.convert_condition_kind(kind, &context) {
                        let properties = self.translate_properties(properties, &|_, _, prop| {
                            if !is_property_valid_for_condition(&kind, prop) {
                                Some((loc.clone(), vec![]))
                            } else {
                                None
                            }
                        });
                        self.def_ana_condition(
                            loc,
                            &context,
                            kind,
                            properties,
                            exp,
                            additional_exps,
                        );
                    }
                },
                EA::SpecBlockMember_::Update { lhs, rhs } => {
                    self.def_ana_global_var_update(loc, &context, lhs, rhs)
                },
                EA::SpecBlockMember_::Pragma { properties }
                    if matches!(context, SpecBlockContext::FunctionCodeV2(.., Some(..))) =>
                {
                    self.def_ana_pragma(loc, &context, properties);
                },
                EA::SpecBlockMember_::Modifies { targets } => {
                    self.def_ana_modifies(loc, &context, targets);
                },
                _ => {
                    self.parent.error(loc, "item not allowed");
                },
            }
        }
    }

    /// Validates whether a function signature provided with a spec block target matches the
    /// function declaration. Currently we require literal matching. We may want to allow
    /// matching modulo renaming to make specs more independent from the code, but this
    /// requires some changes on the APIs has parameter names in specs are currently hardwired to be
    /// discovered via function declarations.
    fn validate_target_signature(
        &mut self,
        fun_decl: &FunEntry,
        loc: &Loc,
        signature: &EA::FunctionSignature,
    ) {
        let (type_params, params, result_type) = self.decl_ana_signature(signature, true);
        let generic_msg = "provided function signature must match function declaration";
        if !fun_decl.type_params.eq_ignoring_loc(&type_params) {
            self.parent
                .error(loc, &format!("{}: type parameter mismatch", generic_msg));
        }
        if !fun_decl.params.eq_ignoring_loc(&params) {
            self.parent
                .error(loc, &format!("{}: parameter mismatch", generic_msg));
        }
        if fun_decl.result_type != result_type {
            self.parent
                .error(loc, &format!("{}: return type mismatch", generic_msg));
        }
    }
}

/// ## Constant Definition Analysis

impl ModuleBuilder<'_, '_> {
    fn def_ana_constant(&mut self, name: &PA::ConstantName, def: &EA::Constant) {
        let qsym = self.qualified_by_module_from_name(&name.0);
        let (loc, ty) = {
            let entry = self
                .parent
                .const_table
                .get(&qsym)
                .expect("constant declared");
            (entry.loc.clone(), entry.ty.clone())
        };
        let value = {
            // Type check the constant.
            let const_id = self.module_id.qualified(NamedConstantId::new(qsym.symbol));
            let mut et = ExpTranslator::new(self);
            et.set_constant_use_context(UserId::Constant(const_id));
            et.set_translate_move_fun();
            let exp = et.translate_exp(&def.value, &ty).into_exp();
            et.finalize_types(true);
            let mut reasons: Vec<(Loc, String)> = Vec::new();
            let mut ok = true;
            if !exp.is_valid_for_constant(self.parent.env, &mut reasons) {
                self.parent.env.diag_with_labels(
                    Severity::Error,
                    &self.parent.env.get_node_loc(exp.node_id()),
                    "Not a valid constant expression.",
                    reasons,
                );
                ok = false;
            }
            if !ty.is_valid_for_constant() {
                let reasons = vec![(loc, Type::describe_valid_for_constant().to_owned())];
                self.parent.env.diag_with_labels(
                    Severity::Error,
                    &self.parent.env.get_node_loc(exp.node_id()),
                    "Invalid type for constant",
                    reasons,
                );
                ok = false;
            }
            // Suppress the folder when the translated expression already contains an
            // `Invalid` placeholder: that means an upstream translator error fired
            // (e.g. a rejected cross-module const reference), and the folder would
            // only stack a redundant "not foldable" diagnostic on top.
            let has_invalid_subexp = exp.as_ref().any(&mut |e| matches!(e, ExpData::Invalid(_)));
            if ok && !has_invalid_subexp {
                let mut folder = ConstantFolder::new(self.parent.env, true);
                let rewritten = folder.rewrite_exp(exp);
                if let ExpData::Value(_, value) = rewritten.as_ref() {
                    value.clone()
                } else {
                    // The constant folder failed, but it already
                    // generated error diagnostics as needed.
                    Value::Bool(false)
                }
            } else {
                Value::Bool(false)
            }
        };
        self.parent
            .const_table
            .get_mut(&qsym)
            .expect("constant declared")
            .value = value;
    }
}

/// ## Struct Definition Analysis

impl ModuleBuilder<'_, '_> {
    fn def_ana_struct(&mut self, name: &PA::StructName, def: &EA::StructDefinition) {
        let qsym = self.qualified_by_module_from_name(&name.0);
        let struct_entry = self.parent.struct_table.get(&qsym).expect("struct invalid");
        let struct_abilities = struct_entry.abilities;
        let type_params = struct_entry.type_params.clone();
        let mut et = ExpTranslator::new(self);
        et.set_translate_move_fun(); // translating structs counts as move fun, not spec
        let loc = et.to_loc(&name.0.loc);
        et.define_type_params(&loc, &type_params, false);
        // Notice: duplicate field and variant declarations are currently checked in
        // the expansion phase, so don't need to do here again.
        let (layout, is_empty_struct) = match &def.layout {
            EA::StructLayout::Singleton(fields, is_positional) => {
                let (map, is_struct_empty) =
                    Self::build_field_map(&mut et, None, struct_abilities, &loc, fields);
                (
                    StructLayout::Singleton(map, *is_positional),
                    is_struct_empty,
                )
            },
            EA::StructLayout::Variants(variants) => {
                let variant_maps = variants
                    .iter()
                    .map(|v| {
                        let variant_loc = et.to_loc(&v.loc);
                        let variant_name = et.symbol_pool().make(v.name.0.value.as_str());
                        let attributes = et.parent.translate_attributes(&v.attributes);
                        let (variant_fields, _) = Self::build_field_map(
                            &mut et,
                            Some(variant_name),
                            struct_abilities,
                            &variant_loc,
                            &v.fields,
                        );
                        StructVariant {
                            loc: variant_loc,
                            name: variant_name,
                            attributes,
                            fields: variant_fields,
                            is_positional: v.is_positional,
                        }
                    })
                    .collect_vec();
                if variant_maps.is_empty() {
                    self.parent.error(
                        &self.parent.to_loc(&def.loc),
                        &format!(
                            "enum type `{}` must have at least one variant.",
                            qsym.symbol.display(self.parent.env.symbol_pool())
                        ),
                    )
                }
                (StructLayout::Variants(variant_maps), false)
            },
            EA::StructLayout::Native(_) => (StructLayout::None, false),
        };
        let entry = self
            .parent
            .struct_table
            .get_mut(&qsym)
            .expect("struct invalid");
        entry.layout = layout;
        entry.is_empty_struct = is_empty_struct;
        // Ghost fields are registered (from the struct's spec block) during
        // declaration analysis, before field definitions are known; check for
        // clashes with declared fields here, through the same field lookup
        // used everywhere else.
        let qid = entry.module_id.qualified(entry.struct_id);
        let ghost_decls = entry
            .ghost_fields
            .iter()
            .map(|(sym, data)| (*sym, data.loc.clone()))
            .collect_vec();
        for (sym, loc) in ghost_decls {
            if !self.parent.lookup_struct_field_decl(&qid, sym).0.is_empty() {
                self.parent.error(
                    &loc,
                    &format!(
                        "duplicate declaration of field `{}` in struct `{}`",
                        sym.display(self.parent.env.symbol_pool()),
                        qsym.display(self.parent.env)
                    ),
                );
                // Drop the clashing ghost so downstream analysis does not
                // treat the field name as ghost.
                self.parent
                    .struct_table
                    .get_mut(&qsym)
                    .expect("struct invalid")
                    .ghost_fields
                    .remove(&sym);
                self.parent
                    .struct_table
                    .get_mut(&qsym)
                    .expect("struct invalid")
                    .pending_ghost_inits
                    .remove(&sym);
            }
        }
        self.translate_pending_ghost_inits(&qsym);
    }

    fn build_field_map(
        et: &mut ExpTranslator,
        for_variant: Option<Symbol>,
        struct_abilities: AbilitySet,
        loc: &Loc,
        fields: &EA::Fields<EA::Type>,
    ) -> (BTreeMap<Symbol, FieldData>, bool) {
        let mut field_map = BTreeMap::new();
        for (name_loc, field_name, (idx, ty)) in fields {
            let field_loc = et.to_loc(&name_loc);
            let field_sym = et.symbol_pool().make(field_name);
            let mut field_ty = et.translate_type(ty);
            let field_ty_loc = et.to_loc(&ty.loc);
            // If the field type has a function type with empty abilities,
            // assign struct abilities.
            if let Type::Fun(arg, res, abilities) = &field_ty {
                if abilities.is_empty() {
                    let abilities = if struct_abilities.has_key() {
                        struct_abilities.remove(Ability::Key).add(Ability::Store)
                    } else {
                        struct_abilities
                    };
                    field_ty = Type::Fun(arg.clone(), res.clone(), abilities)
                }
            }
            for ctr in Constraint::for_field(struct_abilities, &field_ty) {
                et.add_constraint_and_report(
                    &field_ty_loc,
                    &ErrorMessageContext::General,
                    &field_ty,
                    Variance::NoVariance,
                    ctr,
                    Some(ConstraintContext::default().for_field(field_sym)),
                )
            }
            field_map.insert(field_sym, FieldData {
                name: field_sym,
                loc: field_loc.clone(),
                offset: *idx,
                variant: for_variant,
                ty: field_ty,
                is_ghost: false,
                init: None,
            });
        }
        let mut is_empty_struct = false;
        if for_variant.is_none() && field_map.is_empty() {
            // The legacy Move compiler inserts a `dummy_field: bool` here, we need to
            // simulate this behavior for now, as that is what we find in the bytecode
            // generated by the v1 compiler and stored on chain.
            let field_sym = et.parent.dummy_field_name();
            let field_ty = Type::new_prim(PrimitiveType::Bool);
            field_map.insert(field_sym, FieldData {
                name: field_sym,
                loc: loc.clone(),
                offset: 0,
                variant: None,
                ty: field_ty,
                is_ghost: false,
                init: None,
            });
            is_empty_struct = true;
        }
        (field_map, is_empty_struct)
    }

    /// The name of a dummy field the legacy Move compilers adds to zero-arity structs.
    pub(crate) fn dummy_field_name(&self) -> Symbol {
        self.symbol_pool().make("dummy_field")
    }
}

/// ## Move Function Definition Analysis

impl ModuleBuilder<'_, '_> {
    /// Definition analysis for Move functions.
    /// If we are operating as a Move compiler, we also translate its body.
    fn def_ana_fun(&mut self, name: &PA::FunctionName, def: &EA::Function) {
        let body = &def.body;
        if let EA::FunctionBody_::Defined(seq) = &body.value {
            let full_name = self.qualified_by_module_from_name(&name.0);
            let entry = self
                .parent
                .fun_table
                .get(&full_name)
                .expect("function defined");
            let type_params = entry.type_params.clone();
            let params = entry.params.clone();
            let result_type = entry.result_type.clone();
            let spec_block_map = entry.inline_specs.clone();
            let fun_qid = entry.module_id.qualified(entry.fun_id);
            let mut et = ExpTranslator::new(self);
            et.set_spec_block_map(spec_block_map);
            et.set_result_type(result_type.clone());
            et.set_fun_name(full_name.clone());
            et.set_constant_use_context(UserId::Function(fun_qid));
            et.set_translate_move_fun();
            let loc = et.to_loc(&body.loc);
            for (pos, TypeParameter(name, kind, loc)) in type_params.iter().enumerate() {
                et.define_type_param(loc, *name, Type::new_param(pos), kind.clone(), false);
            }
            et.enter_scope();
            for (idx, Parameter(n, ty, loc)) in params.iter().enumerate() {
                let symbol_pool = et.parent.parent.env.symbol_pool();
                if symbol_pool.string(*n).as_ref() != "_" {
                    et.define_local(loc, *n, ty.clone(), None, Some(idx));
                }
            }
            let access_specifiers = et.translate_access_specifiers(&def.access_specifiers);
            let result = et.translate_seq(&loc, seq, &result_type, &ErrorMessageContext::Return);
            // Run type inference finalization so post processing has all available type information,
            // but do not report errors yet because receiver functions can add more type bindings.
            et.finalize_types(false);
            let translated = et.post_process_body(result.into_exp());
            // Run finalization again, this time with reporting errors.
            et.finalize_types(true);
            et.check_mutable_borrow_field(&translated);
            et.check_match_guards(&params, &translated);
            et.check_lambda_types(&translated);
            assert!(self.fun_defs.insert(full_name.symbol, translated).is_none());
            if let Some(specifiers) = access_specifiers {
                assert!(self
                    .fun_access_specifiers
                    .insert(full_name.symbol, specifiers)
                    .is_none());
            }
        }
    }
}

/// ## Spec Block Definition Analysis

impl ModuleBuilder<'_, '_> {
    fn def_ana_spec_block(&mut self, context: &SpecBlockContext, block: &EA::SpecBlock) {
        let block_loc = self.parent.env.to_loc(&block.loc);
        let block_loc_for_spec = block_loc.clone();
        self.update_spec(context, move |spec| spec.loc = Some(block_loc_for_spec));

        assert!(self.spec_block_lets.is_empty());
        assert!(self.spec_block_state_labels.is_empty());

        // Sort members so that lets are processed first. This is needed so that lets included
        // from schemas are properly renamed on name clash.
        let let_sorted_members = block.value.members.iter().sorted_by(|m1, m2| {
            let m1_is_let = matches!(m1.value, EA::SpecBlockMember_::Let { .. });
            let m2_is_let = matches!(m2.value, EA::SpecBlockMember_::Let { .. });
            match (m1_is_let, m2_is_let) {
                (true, true) | (false, false) => std::cmp::Ordering::Equal,
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
            }
        });

        for member in let_sorted_members {
            self.def_ana_spec_block_member(context, member)
        }

        // Validate state labels
        self.validate_state_labels(context, &block_loc);

        // clear the let bindings and state labels stored in the build.
        self.spec_block_lets.clear();
        self.spec_block_state_labels.clear();
    }

    /// Validates state labels within a spec block.
    /// Checks that:
    /// 1. Every post-state label is referenced by a pre-state label in the same spec
    /// 2. There are no cycles in state label references
    fn validate_state_labels(&mut self, context: &SpecBlockContext, loc: &Loc) {
        use crate::ast::MemoryLabel;
        use std::collections::{BTreeMap, BTreeSet};

        // Each state-labeled expression can have:
        // - A pre-label: reads from this state (must be defined by another expression's post-label)
        // - A post-label: defines this state (other expressions can reference it as pre-label)

        // Collect: (pre_label, post_label, node_id, behavior_kind) for each expression with state labels
        let mut labeled_exprs: Vec<(
            Option<MemoryLabel>,
            Option<MemoryLabel>,
            NodeId,
            Option<BehaviorKind>,
        )> = Vec::new();

        // Also collect labels used in Global/Exists memory access operations, with NodeId
        // for error reporting
        let mut memory_access_labels: Vec<(MemoryLabel, NodeId)> = Vec::new();

        self.update_spec(context, |spec| {
            fn collect_state_labels(
                exp: &Exp,
                predicates: &mut Vec<(
                    Option<MemoryLabel>,
                    Option<MemoryLabel>,
                    NodeId,
                    Option<BehaviorKind>,
                )>,
                memory_labels: &mut Vec<(MemoryLabel, NodeId)>,
            ) {
                // Collect pre/post labels from MemoryRange on Behavior/SpecFunction
                // and memory labels from Global/Exists operations.
                exp.visit_pre_order(&mut |e| {
                    if let ExpData::Call(id, op, _) = e {
                        match op {
                            Operation::Behavior(kind, range) => {
                                if range.pre.is_some() || range.post.is_some() {
                                    predicates.push((range.pre, range.post, *id, Some(*kind)));
                                }
                            },
                            Operation::SpecFunction(_, _, range) => {
                                if range.pre.is_some() || range.post.is_some() {
                                    predicates.push((range.pre, range.post, *id, None));
                                }
                            },
                            Operation::SpecPublish(range)
                            | Operation::SpecRemove(range)
                            | Operation::SpecUpdate(range) => {
                                if range.pre.is_some() || range.post.is_some() {
                                    predicates.push((range.pre, range.post, *id, None));
                                }
                            },
                            Operation::Global(Some(label)) | Operation::Exists(Some(label)) => {
                                memory_labels.push((*label, *id));
                            },
                            _ => {},
                        }
                    }
                    true
                });
            }

            for cond in &spec.conditions {
                collect_state_labels(&cond.exp, &mut labeled_exprs, &mut memory_access_labels);
                for additional in &cond.additional_exps {
                    collect_state_labels(additional, &mut labeled_exprs, &mut memory_access_labels);
                }
            }
        });

        // Helper to get symbol name for a memory label
        let get_label_name =
            |label: MemoryLabel| -> Option<Symbol> { self.parent.env.get_memory_label_name(label) };

        // Build set of defined post-labels and used pre-labels
        // TODO(#18762): Duplicate post-state labels are silently overwritten; should report an error.
        let mut defined_post_labels: BTreeMap<Symbol, Loc> = BTreeMap::new();
        let mut used_pre_labels: BTreeSet<Symbol> = BTreeSet::new();
        for (pre_label, post_label, node_id, behavior_kind) in &labeled_exprs {
            if let Some(post_name) = post_label.and_then(get_label_name) {
                let exp_loc = self.parent.env.get_node_loc(*node_id);
                defined_post_labels.insert(post_name, exp_loc);
            }
            if let Some(pre_name) = pre_label.and_then(get_label_name) {
                used_pre_labels.insert(pre_name);
            }
            // Reject post-state labels on predicates without an explicit
            // post-state (requires_of, aborts_of, unchanged_of, folds_of).
            if post_label.is_some() {
                if let Some(
                    kind @ (BehaviorKind::RequiresOf
                    | BehaviorKind::AbortsOf
                    | BehaviorKind::UnchangedOf
                    | BehaviorKind::FoldsOf),
                ) = behavior_kind
                {
                    let msg = match kind {
                        BehaviorKind::RequiresOf | BehaviorKind::AbortsOf => format!(
                            "`{}` describes a single state and cannot have a post-state label; \
                             only `ensures_of` and `result_of` support state transitions",
                            kind,
                        ),
                        BehaviorKind::UnchangedOf | BehaviorKind::FoldsOf => format!(
                            "`{}` implicitly relates the pre-state to the current \
                             state and cannot have a post-state label",
                            kind,
                        ),
                        _ => unreachable!(),
                    };
                    let exp_loc = self.parent.env.get_node_loc(*node_id);
                    self.parent.env.error(&exp_loc, &msg);
                }
            }
        }
        // Labels in Global/Exists memory accesses also count as references
        for (label, _) in &memory_access_labels {
            if let Some(name) = get_label_name(*label) {
                used_pre_labels.insert(name);
            }
        }

        let symbol_pool = self.symbol_pool();

        // Note: we do NOT validate that pre-labels reference defined post-labels.
        // Pre-only labels are legitimate — they represent state snapshots from sequential
        // composition (e.g., the state after a `move_from` but before a `move_to`).

        // Validate that all post-labels are referenced by some pre-label
        for (post_label, post_loc) in &defined_post_labels {
            if !used_pre_labels.contains(post_label) {
                self.parent.env.error(
                    post_loc,
                    &format!(
                        "state label `{}` is defined but never referenced; \
                         every post-state label must be referenced by a pre-state label in the same spec",
                        post_label.display(symbol_pool)
                    ),
                );
            }
        }

        // Check for cycles: build a dependency graph
        // Each predicate that defines a post-label and uses a pre-label creates an edge:
        // post_label_defined -> pre_label_used
        // This means: to get the state of `post_label_defined`, we need the state of `pre_label_used`
        let mut edges: BTreeMap<Symbol, BTreeSet<Symbol>> = BTreeMap::new();
        for (pre_label, post_label, _, _) in &labeled_exprs {
            let pre_name = pre_label.and_then(get_label_name);
            let post_name = post_label.and_then(get_label_name);
            if let (Some(pre), Some(post)) = (pre_name, post_name) {
                // The predicate defines `post` and reads from `pre`
                // So `post` depends on `pre`
                edges.entry(post).or_default().insert(pre);
            }
        }

        // Detect cycles using DFS
        fn has_cycle(
            node: Symbol,
            edges: &BTreeMap<Symbol, BTreeSet<Symbol>>,
            visiting: &mut BTreeSet<Symbol>,
            visited: &mut BTreeSet<Symbol>,
        ) -> Option<Vec<Symbol>> {
            if visiting.contains(&node) {
                return Some(vec![node]); // Found cycle
            }
            if visited.contains(&node) {
                return None; // Already fully processed
            }

            visiting.insert(node);
            if let Some(neighbors) = edges.get(&node) {
                for &neighbor in neighbors {
                    if let Some(mut cycle) = has_cycle(neighbor, edges, visiting, visited) {
                        cycle.push(node);
                        return Some(cycle);
                    }
                }
            }
            visiting.remove(&node);
            visited.insert(node);
            None
        }

        let mut visiting = BTreeSet::new();
        let mut visited = BTreeSet::new();
        for &start in edges.keys() {
            if let Some(cycle) = has_cycle(start, &edges, &mut visiting, &mut visited) {
                let cycle_str = cycle
                    .iter()
                    .rev()
                    .map(|s| s.display(symbol_pool).to_string())
                    .join(" -> ");
                self.parent.env.error(
                    loc,
                    &format!("cyclic state label reference detected: {}", cycle_str),
                );
                break; // Report only one cycle
            }
        }
    }

    fn def_ana_spec_block_member(
        &mut self,
        context: &SpecBlockContext,
        member: &EA::SpecBlockMember,
    ) {
        use EA::SpecBlockMember_::*;
        let loc = &self.parent.env.to_loc(&member.loc);
        match &member.value {
            Condition {
                kind,
                properties,
                exp,
                additional_exps,
            } => {
                if let Some(kind) = self.convert_condition_kind(kind, context) {
                    let properties = self.translate_properties(properties, &|_, _, prop| {
                        if !is_property_valid_for_condition(&kind, prop) {
                            Some((loc.clone(), vec![]))
                        } else {
                            None
                        }
                    });
                    self.def_ana_condition(loc, context, kind, properties, exp, additional_exps)
                }
            },
            Function {
                uninterpreted,
                signature,
                modifies,
                reads,
                weight,
                body,
                ..
            } => self.def_ana_spec_fun(*uninterpreted, signature, modifies, reads, *weight, body),
            ModifiesOf {
                fun_param,
                params,
                targets,
                all,
            } => self.def_ana_modifies_of(loc, context, fun_param, params, targets, *all),
            ReadsOf {
                fun_param,
                types,
                all,
            } => self.def_ana_reads_of(loc, context, fun_param, types, *all),
            Modifies { targets } => self.def_ana_modifies(loc, context, targets),
            Reads { types } => self.def_ana_reads(loc, context, types),
            Let {
                name,
                post_state,
                def,
            } => self.def_ana_let(context, loc, *post_state, name, def),
            Include { properties, exp } => {
                let properties = self.translate_properties(properties, &|_, _, _| None);
                self.def_ana_schema_inclusion_outside_schema(loc, context, None, properties, exp)
            },
            Apply {
                exp,
                patterns,
                exclusion_patterns,
            } => self.def_ana_schema_apply(loc, context, exp, patterns, exclusion_patterns),
            Pragma { properties } => self.def_ana_pragma(loc, context, properties),
            Variable {
                is_global: true,
                name,
                init,
                ..
            } => self.def_ana_global_var(loc, name, init.as_ref()),
            Variable {
                is_global: false,
                is_ghost: true,
                ..
            } => {
                // Registered during declaration analysis when the enclosing
                // spec block targets a struct; anywhere else it is an error.
                if !matches!(context, SpecBlockContext::Struct(..)) {
                    self.parent.env.error(
                        loc,
                        "ghost fields can only be declared in a struct spec block",
                    );
                }
            },
            Variable {
                is_global: false, ..
            } => { /* nothing to do right now */ },
            Update { lhs, rhs } => self.def_ana_global_var_update(loc, context, lhs, rhs),
            Proof { body } => self.def_ana_proof_block(loc, context, body),
            Lemma {
                name,
                signature,
                spec_members,
                proof,
            } => self.def_ana_lemma(loc, context, name, signature, spec_members, proof),
        }
    }

    fn def_ana_proof_block(&mut self, loc: &Loc, context: &SpecBlockContext, proof: &EA::Proof) {
        // Proof blocks are only allowed in function-level spec blocks.
        if !matches!(
            context,
            SpecBlockContext::Function(_) | SpecBlockContext::FunctionCodeV2(..)
        ) {
            self.parent
                .error(loc, "proof block is only allowed in function spec blocks");
            return;
        }
        let mut proof_locals = vec![];
        if let Some(model_proof) =
            self.def_ana_proof(context, proof, &mut proof_locals, false, false)
        {
            self.update_spec(context, |spec| spec.proof = Some(model_proof));
        }
    }

    /// Recursively translates a parser proof to a model proof.
    /// `proof_locals` accumulates let-bound variables for scoping within blocks.
    /// `in_post` is true when inside a `post` wrapper (to detect nested `post post`).
    /// `is_lemma` is true when analyzing a lemma proof (where `post` is not allowed).
    fn def_ana_proof(
        &mut self,
        context: &SpecBlockContext,
        proof: &EA::Proof,
        proof_locals: &mut Vec<(Loc, Symbol, Type)>,
        in_post: bool,
        is_lemma: bool,
    ) -> Option<Proof> {
        let proof_loc = self.parent.to_loc(&proof.loc);
        match &proof.value {
            EA::Proof_::Let(name, exp) => {
                let sym = self.symbol_pool().make(name.value.as_str());
                let kind = if in_post {
                    ConditionKind::Ensures
                } else {
                    ConditionKind::Assume
                };
                let mut et = self.exp_translator_for_context(&proof_loc, context, &kind);
                if !in_post {
                    et.old_status = OldExpStatus::NotSupported;
                }
                add_proof_locals(&mut et, proof_locals);
                let (_, translated) = et.translate_exp_free(exp);
                let translated = translated.into_exp();
                // The type is that of the translated expression, as before. It is read after
                // post-processing, which records the type of a resolved receiver call on its
                // node and changes no other node type.
                let id = translated.node_id();
                let translated = et.post_process_spec_exp(translated);
                let ty = et.get_node_type(id);
                et.finalize_types(true);
                proof_locals.push((proof_loc.clone(), sym, ty));
                Some(Proof::Let(proof_loc, sym, translated))
            },
            EA::Proof_::IfElse(cond, then_branch, else_branch) => {
                let kind = if in_post {
                    ConditionKind::Ensures
                } else {
                    ConditionKind::Assert
                };
                let mut et = self.exp_translator_for_context(&proof_loc, context, &kind);
                if !in_post {
                    et.old_status = OldExpStatus::NotSupported;
                }
                add_proof_locals(&mut et, proof_locals);
                let cond_exp = et.translate_exp(cond, &BOOL_TYPE).into_exp();
                let cond_exp = et.post_process_spec_exp(cond_exp);
                et.finalize_types(true);
                // Save/restore proof_locals per branch so let bindings don't leak.
                // Truncate before `?` so that a failing branch doesn't leak bindings
                // into subsequent statements when this IfElse is inside a Block.
                let saved_len = proof_locals.len();
                let then_result =
                    self.def_ana_proof(context, then_branch, proof_locals, in_post, is_lemma);
                proof_locals.truncate(saved_len);
                let then_proof = then_result?;
                let else_proof = match else_branch {
                    Some(eb) => {
                        let saved_len = proof_locals.len();
                        let else_result =
                            self.def_ana_proof(context, eb, proof_locals, in_post, is_lemma);
                        proof_locals.truncate(saved_len);
                        Some(Box::new(else_result?))
                    },
                    None => None,
                };
                Some(Proof::IfElse(
                    proof_loc,
                    cond_exp,
                    Box::new(then_proof),
                    else_proof,
                ))
            },
            EA::Proof_::Block(stmts) => {
                let mut model_stmts = vec![];
                let saved_len = proof_locals.len();
                for s in stmts {
                    if let Some(ms) =
                        self.def_ana_proof(context, s, proof_locals, in_post, is_lemma)
                    {
                        model_stmts.push(ms);
                    }
                }
                // Let bindings are block-scoped.
                proof_locals.truncate(saved_len);
                Some(Proof::Block(proof_loc, model_stmts))
            },
            EA::Proof_::Assert(exp) => {
                let kind = if in_post {
                    ConditionKind::Ensures
                } else {
                    ConditionKind::Assert
                };
                let mut et = self.exp_translator_for_context(&proof_loc, context, &kind);
                if !in_post {
                    et.old_status = OldExpStatus::NotSupported;
                }
                add_proof_locals(&mut et, proof_locals);
                let translated = et.translate_exp(exp, &BOOL_TYPE).into_exp();
                let translated = et.post_process_spec_exp(translated);
                et.finalize_types(true);
                Some(Proof::Assert(proof_loc, translated))
            },
            EA::Proof_::Assume(properties, exp) => {
                let has_trusted = properties
                    .iter()
                    .any(|p| p.value.name.value.as_str() == "trusted");
                if !has_trusted {
                    self.parent.error(
                        &proof_loc,
                        "`assume` in proof block requires `[trusted]` annotation",
                    );
                    return None;
                }
                let kind = ConditionKind::Assume;
                let mut et = self.exp_translator_for_context(&proof_loc, context, &kind);
                et.old_status = OldExpStatus::NotSupported;
                add_proof_locals(&mut et, proof_locals);
                let translated = et.translate_exp(exp, &BOOL_TYPE).into_exp();
                let translated = et.post_process_spec_exp(translated);
                et.finalize_types(true);
                self.parent.env.diag(
                    Severity::Warning,
                    &proof_loc,
                    "proof uses trusted assumption",
                );
                Some(Proof::Assume(proof_loc, translated))
            },
            EA::Proof_::Apply(maccess, args) => self.def_ana_proof_apply(
                &proof_loc,
                context,
                proof,
                maccess,
                args,
                proof_locals,
                in_post,
            ),
            EA::Proof_::ForallApply {
                bindings,
                patterns,
                lemma,
                args,
                weight,
            } => self.def_ana_proof_forall_apply(
                &proof_loc,
                context,
                bindings,
                patterns,
                lemma,
                args,
                *weight,
                proof_locals,
                in_post,
            ),
            EA::Proof_::Calc(steps) => {
                let kind = if in_post {
                    ConditionKind::Ensures
                } else {
                    ConditionKind::Assert
                };
                let mut expanded = vec![];
                let mut prev_exp: Option<Exp> = None;
                let mut prev_op: Option<Operation> = None;
                for (exp, op) in steps {
                    let mut et = self.exp_translator_for_context(&proof_loc, context, &kind);
                    if !in_post {
                        et.old_status = OldExpStatus::NotSupported;
                    }
                    add_proof_locals(&mut et, proof_locals);
                    let (_, translated) = et.translate_exp_free(exp);
                    let translated = translated.into_exp();
                    let translated = et.post_process_spec_exp(translated);
                    et.finalize_types(true);
                    if let (Some(lhs), Some(relop)) = (prev_exp.take(), prev_op.take()) {
                        expanded.push((lhs, relop, translated.clone()));
                    }
                    prev_exp = Some(translated);
                    prev_op = match op.as_ref() {
                        Some(spanned) => Some(match &spanned.value {
                            PA::BinOp_::Eq => Operation::Eq,
                            PA::BinOp_::Neq => Operation::Neq,
                            PA::BinOp_::Lt => Operation::Lt,
                            PA::BinOp_::Gt => Operation::Gt,
                            PA::BinOp_::Le => Operation::Le,
                            PA::BinOp_::Ge => Operation::Ge,
                            _ => {
                                self.parent.error(
                                    &proof_loc,
                                    "unsupported operator in calc; \
                                     expected relational operator (==, !=, <, >, <=, >=)",
                                );
                                return None;
                            },
                        }),
                        None => None,
                    };
                }
                Some(Proof::Calc(proof_loc, expanded))
            },
            EA::Proof_::Post(inner) => {
                if is_lemma {
                    self.parent.error(
                        &proof_loc,
                        "`post` is not allowed in lemma proofs (lemmas have no return value)",
                    );
                    return None;
                }
                if in_post {
                    self.parent
                        .error(&proof_loc, "nested `post` is not allowed");
                    return None;
                }
                let inner_proof =
                    self.def_ana_proof(context, inner, proof_locals, true, is_lemma)?;
                Some(Proof::Post(proof_loc, Box::new(inner_proof)))
            },
            EA::Proof_::Split(exp) => {
                let kind = ConditionKind::Assume;
                let mut et = self.exp_translator_for_context(&proof_loc, context, &kind);
                et.old_status = OldExpStatus::NotSupported;
                add_proof_locals(&mut et, proof_locals);
                let (_, translated) = et.translate_exp_free(exp);
                let translated = translated.into_exp();
                let translated = et.post_process_spec_exp(translated);
                et.finalize_types(true);
                // Type validation (bool or enum) is deferred to spec instrumentation
                // because the full struct env is not yet available during model building.
                Some(Proof::Split(proof_loc, translated))
            },
        }
    }

    /// Resolve a lemma reference from a module access. Returns (module_id, lemma_index, params).
    /// Looks up first in the current module, then in the global lemma declaration table.
    fn resolve_lemma(
        &self,
        _proof_loc: &Loc,
        maccess: &EA::ModuleAccess,
    ) -> Option<(ModuleId, usize, Vec<Parameter>)> {
        // For unqualified names, try module-local first.
        if let EA::ModuleAccess_::Name(name) = &maccess.value {
            let sym = self.symbol_pool().make(name.value.as_str());
            if let Some(&idx) = self.lemma_name_to_idx.get(&sym) {
                let params = self.lemmas[idx].params.clone();
                return Some((self.module_id, idx, params));
            }
        }
        // Resolve via qualified symbol in the global lemma table (pre-populated).
        let qsym = self.module_access_to_qualified(maccess);
        if let Some((mod_id, idx, params)) = self.parent.lemma_decl_table.get(&qsym) {
            return Some((*mod_id, *idx, params.clone()));
        }
        None
    }

    /// Analyze an `apply lemma(args)` proof statement.
    fn def_ana_proof_apply(
        &mut self,
        proof_loc: &Loc,
        context: &SpecBlockContext,
        proof: &EA::Proof,
        maccess: &EA::ModuleAccess,
        args: &[EA::Exp],
        proof_locals: &[(Loc, Symbol, Type)],
        in_post: bool,
    ) -> Option<Proof> {
        use crate::model::QualifiedId;

        // Try to resolve as a lemma. First try module-local, then global table.
        if let Some((mod_id, idx, lemma_params)) = self.resolve_lemma(proof_loc, maccess) {
            let name_sym = match &maccess.value {
                EA::ModuleAccess_::Name(name) => self.symbol_pool().make(name.value.as_str()),
                EA::ModuleAccess_::ModuleAccess(_, name, _) => {
                    self.symbol_pool().make(name.value.as_str())
                },
            };
            if args.len() != lemma_params.len() {
                self.parent.error(
                    proof_loc,
                    &format!(
                        "lemma `{}` expects {} argument(s), but {} were provided",
                        name_sym.display(self.symbol_pool()),
                        lemma_params.len(),
                        args.len(),
                    ),
                );
                return None;
            }
            let kind = if in_post {
                ConditionKind::Ensures
            } else {
                ConditionKind::Assume
            };
            let mut et = self.exp_translator_for_context(proof_loc, context, &kind);
            if !in_post {
                et.old_status = OldExpStatus::NotSupported;
            }
            add_proof_locals(&mut et, proof_locals);
            let translated_args: Vec<Exp> = args
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let expected_ty = lemma_params
                        .get(i)
                        .map(|p| &p.1)
                        .cloned()
                        .unwrap_or(Type::Error);
                    et.translate_exp(a, &expected_ty).into_exp()
                })
                .collect();
            // Post-process only after all arguments are translated, as later arguments can
            // fix type variables that placeholders in earlier ones need.
            let translated_args: Vec<Exp> = translated_args
                .into_iter()
                .map(|e| et.post_process_spec_exp(e))
                .collect();
            et.finalize_types(true);
            let lemma_qid = QualifiedId {
                module_id: mod_id,
                id: LemmaId::new(idx),
            };
            return Some(Proof::Apply(proof_loc.clone(), lemma_qid, translated_args));
        }

        // Not a lemma — fall back to translating as a spec function call assertion.
        let args_loc = if let Some(last) = args.last() {
            last.loc
        } else {
            maccess.loc
        };
        let call_exp = sp(
            proof.loc,
            EA::Exp_::Call(
                maccess.clone(),
                PA::CallKind::Regular,
                None,
                sp(args_loc, args.to_vec()),
            ),
        );
        let kind = if in_post {
            ConditionKind::Ensures
        } else {
            ConditionKind::Assert
        };
        let mut et = self.exp_translator_for_context(proof_loc, context, &kind);
        if !in_post {
            et.old_status = OldExpStatus::NotSupported;
        }
        add_proof_locals(&mut et, proof_locals);
        let translated = et.translate_exp(&call_exp, &BOOL_TYPE).into_exp();
        let translated = et.post_process_spec_exp(translated);
        et.finalize_types(true);
        Some(Proof::Assert(proof_loc.clone(), translated))
    }

    /// Analyze a `forall bindings [triggers] apply lemma(args)` proof statement.
    fn def_ana_proof_forall_apply(
        &mut self,
        proof_loc: &Loc,
        context: &SpecBlockContext,
        bindings: &EA::LValueWithRangeList,
        patterns: &[Vec<EA::Exp>],
        lemma_access: &EA::ModuleAccess,
        args: &[EA::Exp],
        weight: Option<u32>,
        proof_locals: &[(Loc, Symbol, Type)],
        in_post: bool,
    ) -> Option<Proof> {
        use crate::model::QualifiedId;

        // Resolve lemma via global table.
        let (mod_id, idx, lemma_params) =
            if let Some(resolved) = self.resolve_lemma(proof_loc, lemma_access) {
                resolved
            } else {
                let name_sym = match &lemma_access.value {
                    EA::ModuleAccess_::Name(name) => self.symbol_pool().make(name.value.as_str()),
                    EA::ModuleAccess_::ModuleAccess(_, name, _) => {
                        self.symbol_pool().make(name.value.as_str())
                    },
                };
                self.parent.error(
                    proof_loc,
                    &format!("`{}` is not a lemma", name_sym.display(self.symbol_pool())),
                );
                return None;
            };

        if args.len() != lemma_params.len() {
            let name_sym = match &lemma_access.value {
                EA::ModuleAccess_::Name(name) => self.symbol_pool().make(name.value.as_str()),
                EA::ModuleAccess_::ModuleAccess(_, name, _) => {
                    self.symbol_pool().make(name.value.as_str())
                },
            };
            self.parent.error(
                proof_loc,
                &format!(
                    "lemma `{}` expects {} argument(s), but {} were provided",
                    name_sym.display(self.symbol_pool()),
                    lemma_params.len(),
                    args.len(),
                ),
            );
            return None;
        }

        // For now, translate forall...apply as a quantified assumption without trigger support.
        // The bindings define the quantifier variables, and the lemma is instantiated with args.
        let kind = if in_post {
            ConditionKind::Ensures
        } else {
            ConditionKind::Assume
        };
        let mut et = self.exp_translator_for_context(proof_loc, context, &kind);
        if !in_post {
            et.old_status = OldExpStatus::NotSupported;
        }
        add_proof_locals(&mut et, proof_locals);

        // Translate quantifier bindings (only `x: T` style type-domain bindings are supported).
        let mut bind_vars = vec![];
        for range in &bindings.value {
            let (ref bind, ref range_exp) = range.value;
            if let EA::LValue_::Var(maccess, _) = &bind.value {
                let name = match &maccess.value {
                    EA::ModuleAccess_::Name(n) => n,
                    _ => {
                        et.error(proof_loc, "expected simple name in forall binding");
                        return None;
                    },
                };
                let sym = et.symbol_pool().make(name.value.as_str());
                let (_, range_translated) = et.translate_exp_free(range_exp);
                let range_ty = et.get_node_type(range_translated.node_id());
                // Only `x: T` style bindings (TypeDomain) are supported.
                let elem_ty = if let Type::TypeDomain(inner) = &range_ty {
                    *inner.clone()
                } else {
                    et.error(
                        proof_loc,
                        "range expressions in `forall ... apply` are not supported; \
                         use `x: T` type bindings instead",
                    );
                    return None;
                };
                bind_vars.push((sym, elem_ty));
            }
        }
        // Define quantifier locals in translator scope for arg translation.
        et.enter_scope();
        for (sym, ty) in &bind_vars {
            et.define_local(proof_loc, *sym, ty.clone(), None, None);
        }

        // Translate patterns (trigger groups).
        let translated_patterns: Vec<Vec<Exp>> = patterns
            .iter()
            .map(|group| {
                group
                    .iter()
                    .map(|e| {
                        let (_, te) = et.translate_exp_free(e);
                        te.into_exp()
                    })
                    .collect()
            })
            .collect();

        // Translate args.
        let translated_args: Vec<Exp> = args
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let expected_ty = lemma_params
                    .get(i)
                    .map(|p| &p.1)
                    .cloned()
                    .unwrap_or(Type::Error);
                et.translate_exp(a, &expected_ty).into_exp()
            })
            .collect();
        // Post-process only after all triggers and arguments are translated, as later ones can
        // fix type variables that placeholders in earlier ones need.
        let translated_patterns: Vec<Vec<Exp>> = translated_patterns
            .into_iter()
            .map(|group| {
                group
                    .into_iter()
                    .map(|e| et.post_process_spec_exp(e))
                    .collect()
            })
            .collect();
        let translated_args: Vec<Exp> = translated_args
            .into_iter()
            .map(|e| et.post_process_spec_exp(e))
            .collect();
        et.finalize_types(true);

        let lemma_qid = QualifiedId {
            module_id: mod_id,
            id: LemmaId::new(idx),
        };
        Some(Proof::ForallApply(
            proof_loc.clone(),
            bind_vars,
            translated_patterns,
            lemma_qid,
            translated_args,
            weight,
        ))
    }

    /// Definition-phase analysis for a lemma: analyze conditions and defer proof body.
    /// The name, signature, and skeleton were already registered in `decl_ana_lemma`.
    fn def_ana_lemma(
        &mut self,
        loc: &Loc,
        context: &SpecBlockContext,
        name: &PA::FunctionName,
        _signature: &EA::FunctionSignature,
        spec_members: &[EA::SpecBlockMember],
        proof: &Option<EA::Proof>,
    ) {
        // Lemmas are only allowed in module-level spec blocks.
        if !matches!(context, SpecBlockContext::Module) {
            self.parent.error(
                loc,
                "lemma declarations are only allowed in module spec blocks",
            );
            return;
        }

        let lemma_sym = self.symbol_pool().make(name.0.value.as_str());
        let idx = self.lemma_name_to_idx[&lemma_sym];

        // Create a function-like context for analyzing conditions.
        let lemma_qsym = self.qualified_by_module(lemma_sym);
        let lemma_context = SpecBlockContext::Function(lemma_qsym.clone());

        // Analyze spec conditions (requires/ensures) using the standard method.
        for member in spec_members {
            self.def_ana_spec_block_member(&lemma_context, member);
        }

        // Collect the conditions and properties from the spec built by the condition analysis.
        let (conditions, properties) = self
            .fun_specs
            .get(&lemma_sym)
            .map(|spec| (spec.conditions.clone(), spec.properties.clone()))
            .unwrap_or_default();

        // A `decreases` clause is the lemma's termination measure, not a
        // condition of its synthetic function.
        let (decreases, conditions): (Vec<_>, Vec<_>) = conditions
            .into_iter()
            .partition(|c| c.kind == ConditionKind::Decreases);
        if decreases.len() > 1 {
            self.parent.error(
                &decreases[1].loc,
                "at most one `decreases` clause per lemma",
            );
        }
        self.lemmas[idx].decreases = decreases
            .into_iter()
            .next()
            .map(|c| std::iter::once(c.exp).chain(c.additional_exps).collect());
        self.lemmas[idx].conditions = conditions;
        self.lemmas[idx].properties = properties;

        // Translate proof body. All lemma names are already registered from decl_ana,
        // so mutual recursion works without deferral.
        if let Some(p) = proof {
            let mut proof_locals = vec![];
            let model_proof = self.def_ana_proof(&lemma_context, p, &mut proof_locals, false, true);
            self.lemmas[idx].proof = model_proof;
        }
    }
}

/// ## Lemma Recursion Analysis

impl ModuleBuilder<'_, '_> {
    /// Whether the context is the condition block of a lemma.
    fn is_lemma_context(&self, context: &SpecBlockContext) -> bool {
        match context {
            SpecBlockContext::Function(qsym) => self
                .parent
                .fun_table
                .get(qsym)
                .is_some_and(|entry| entry.kind == FunctionKind::Lemma),
            _ => false,
        }
    }

    /// Computes the recursion groups of this module's lemmas (strongly connected
    /// components of the lemma application graph) and checks that every recursive
    /// lemma has a measure of the group's arity. `forall ... apply` of a lemma from
    /// the same group is rejected: it has no decreasing instance to check.
    fn analyze_lemma_recursion(&mut self) {
        use petgraph::{algo::tarjan_scc, graph::DiGraph};
        let module_id = self.module_id;
        let mut graph = DiGraph::<(), ()>::new();
        let nodes: Vec<_> = self.lemmas.iter().map(|_| graph.add_node(())).collect();
        let applies: Vec<Vec<(Loc, usize, bool)>> = self
            .lemmas
            .iter()
            .map(|lemma| {
                let mut applies = vec![];
                if let Some(proof) = &lemma.proof {
                    collect_lemma_applies(proof, &mut applies);
                }
                applies
                    .into_iter()
                    .filter(|(_, qid, _)| qid.module_id == module_id)
                    .map(|(loc, qid, forall)| (loc, qid.id.as_usize(), forall))
                    .collect()
            })
            .collect();
        for (from, applies) in applies.iter().enumerate() {
            for (_, to, _) in applies {
                graph.add_edge(nodes[from], nodes[*to], ());
            }
        }
        for (group, members) in tarjan_scc(&graph).into_iter().enumerate() {
            let members: Vec<usize> = members.into_iter().map(|n| n.index()).collect();
            let recursive = members.len() > 1
                || applies[members[0]]
                    .iter()
                    .any(|(_, to, _)| *to == members[0]);
            if !recursive {
                continue;
            }
            // The first declared member fixes the group's arity.
            let reference = *members.iter().min().expect("non-empty component");
            let arity = self.lemmas[reference].measure_arity();
            for &idx in &members {
                self.lemmas[idx].recursion_group = Some(group);
                let lemma = &self.lemmas[idx];
                let name = lemma.name.display(self.symbol_pool()).to_string();
                if lemma.measure_arity() == 0 {
                    self.parent.error(
                        &lemma.loc,
                        &format!(
                            "recursive lemma `{}` needs a `decreases` clause: it has no integer \
                             parameter to use as the default measure",
                            name
                        ),
                    );
                } else if lemma.measure_arity() != arity {
                    self.parent.error(
                        &lemma.loc,
                        &format!(
                            "lemma `{}` has a measure of {} component(s), but its recursion \
                             group uses {}",
                            name,
                            lemma.measure_arity(),
                            arity
                        ),
                    );
                }
                for (loc, to, forall) in &applies[idx] {
                    if *forall && members.contains(to) {
                        self.parent.error(
                            loc,
                            "`forall ... apply` cannot apply a lemma from the same recursion \
                             group; use `apply` at a decreasing instance",
                        );
                    }
                }
            }
        }
    }
}

/// Collects the lemma applications in a proof: (location, lemma, is forall-apply).
fn collect_lemma_applies(
    proof: &Proof,
    out: &mut Vec<(Loc, crate::model::QualifiedId<LemmaId>, bool)>,
) {
    match proof {
        Proof::Apply(loc, qid, _) => out.push((loc.clone(), *qid, false)),
        Proof::ForallApply(loc, _, _, qid, _, _) => out.push((loc.clone(), *qid, true)),
        Proof::IfElse(_, _, then_p, else_p) => {
            collect_lemma_applies(then_p, out);
            if let Some(else_p) = else_p {
                collect_lemma_applies(else_p, out);
            }
        },
        Proof::Block(_, proofs) => {
            for p in proofs {
                collect_lemma_applies(p, out);
            }
        },
        Proof::Post(_, inner) => collect_lemma_applies(inner, out),
        Proof::Let(..)
        | Proof::Assert(..)
        | Proof::Assume(..)
        | Proof::Calc(..)
        | Proof::Split(..) => {},
    }
}

/// Adds accumulated proof-local let bindings to an ExpTranslator's scope.
fn add_proof_locals(et: &mut ExpTranslator, proof_locals: &[(Loc, Symbol, Type)]) {
    if !proof_locals.is_empty() {
        et.enter_scope();
        for (ploc, name, ty) in proof_locals {
            et.define_local(ploc, *name, ty.clone(), None, None);
        }
    }
}

/// ## Let Definition Analysis

impl ModuleBuilder<'_, '_> {
    fn def_ana_let(
        &mut self,
        context: &SpecBlockContext,
        loc: &Loc,
        post_state: bool,
        name: &Name,
        def: &EA::Exp,
    ) {
        // Check the expression and extract results.
        let sym = self.symbol_pool().make(&name.value);
        let kind = if post_state {
            ConditionKind::LetPost(sym, loc.clone())
        } else {
            ConditionKind::LetPre(sym, loc.clone())
        };
        let mut et = self.exp_translator_for_context(loc, context, &kind);
        let (_, def) = et.translate_exp_free(def);
        // Need to acquire type information to be able to resolve receiver-style functions.
        et.finalize_types(false);
        // Post-process to resolve placeholders including receiver-style function calls.
        let desugared_exp = et.post_process_body(def.into_exp());
        // Run type inference again with proper error reporting.
        et.finalize_types(true);

        // Check whether a let of this name is already defined, and add it to the
        // map which tracks lets in this block.
        if self
            .spec_block_lets
            .insert(sym, (post_state, desugared_exp.node_id()))
            .is_some()
        {
            self.parent.error(
                &self.parent.to_loc(&name.loc),
                &format!("duplicate declaration of `{}`", name.value),
            );
        }

        // Add the let to the context spec.
        self.update_spec(context, |spec| {
            spec.conditions.push(Condition {
                loc: loc.clone(),
                kind,
                properties: Default::default(),
                exp: desugared_exp,
                additional_exps: vec![],
            })
        })
    }
}

/// ## Pragma Definition Analysis

impl ModuleBuilder<'_, '_> {
    /// Definition analysis for a pragma.
    fn def_ana_pragma(
        &mut self,
        loc: &Loc,
        context: &SpecBlockContext,
        properties: &[EA::PragmaProperty],
    ) {
        let mut properties = self.translate_properties(properties, &|symbols, bag, prop| {
            if !is_pragma_valid_for_block(symbols, bag, context, prop) {
                let valid = valid_pragmas_for_block(context);
                let notes = if valid.is_empty() {
                    vec!["this specification block accepts no pragmas".to_string()]
                } else {
                    vec![format!("valid pragmas here are: {}", valid.join(", "))]
                };
                Some((loc.clone(), notes))
            } else {
                None
            }
        });

        // extra processing on concrete pragma declarations
        process_intrinsic_declaration(self, loc, context, &mut properties);

        self.update_spec(context, move |spec| {
            spec.properties.extend(properties);
        });
    }

    /// Translate properties (of conditions or in pragmas), using the provided function
    /// to check their validness.
    fn translate_properties<F>(
        &mut self,
        properties: &[EA::PragmaProperty],
        check_prop: &F,
    ) -> PropertyBag
    where
        // Returns the location and explanatory notes if not valid
        F: Fn(&SymbolPool, &PropertyBag, &str) -> Option<(Loc, Vec<String>)>,
    {
        let mut props = PropertyBag::default();
        for prop in properties {
            self.process_one_property(&mut props, prop, check_prop);
        }
        props
    }

    fn process_one_property<F>(
        &mut self,
        bag: &mut PropertyBag,
        prop: &EA::PragmaProperty,
        check_prop: &F,
    ) where
        // Returns the location and explanatory notes if not valid
        F: Fn(&SymbolPool, &PropertyBag, &str) -> Option<(Loc, Vec<String>)>,
    {
        let prop_str = prop.value.name.value.as_str();
        if let Some((loc, notes)) = check_prop(self.symbol_pool(), bag, prop_str) {
            self.parent.error_with_notes(
                &loc,
                &format!("property `{}` is not valid in this context", prop_str),
                notes,
            );
            return;
        }

        let name = self.symbol_pool().make(&prop.value.name.value);
        let value = match &prop.value.value {
            None => PropertyValue::Value(Value::Bool(true)),
            Some(EA::PragmaValue::Literal(ev)) => {
                let mut et = ExpTranslator::new(self);
                match et.translate_value_free(ev, &ErrorMessageContext::General) {
                    None => {
                        // Error reported
                        return;
                    },
                    Some((v, _)) => PropertyValue::Value(v),
                }
            },
            Some(EA::PragmaValue::Ident(ema)) => match self.module_access_to_parts(ema) {
                (None, sym, _) => PropertyValue::Symbol(sym),
                _ => PropertyValue::QualifiedSymbol(self.module_access_to_qualified(ema)),
            },
        };
        if (prop_str == SPLIT_VCS_BY_ASSERT_PRAGMA
            || prop_str == INLINE_KEEP_ENTRY_STATE_ABORTS_PRAGMA)
            && !matches!(value, PropertyValue::Value(Value::Bool(_)))
        {
            self.parent.error(
                &self.parent.to_loc(&prop.loc),
                &format!("the value of `{}` must be `true` or `false`", prop_str),
            );
            return;
        }

        if bag.insert(name, value).is_some() {
            self.parent.error(
                &self.parent.to_loc(&prop.loc),
                &format!(
                    "property `{}` specified more than once in the same pragma declaration",
                    prop_str
                ),
            );
        }
    }

    fn add_bool_property(&self, mut properties: PropertyBag, name: &str, val: bool) -> PropertyBag {
        let sym = self.symbol_pool().make(name);
        properties.insert(sym, PropertyValue::Value(Value::Bool(val)));
        properties
    }
}

/// ## General Helpers for Definition Analysis

impl<'env, 'translator> ModuleBuilder<'env, 'translator> {
    /// Updates the Spec of a given context via an update function.
    fn update_spec<F>(&mut self, context: &SpecBlockContext, update: F)
    where
        F: FnOnce(&mut Spec),
    {
        use SpecBlockContext::*;
        match context {
            Function(name) => update(self.fun_specs.entry(name.symbol).or_default()),
            FunctionCodeV2(..) => update(
                // For v2 compilation only: direct to builder which will be flushed at end
                // of spec block. In v2 spec blocks are inserted into the AST instead of
                // associated with bytecode offsets (code is not yet generated).
                &mut self.inline_spec_builder,
            ),
            Schema(name) => update(
                &mut self
                    .parent
                    .spec_schema_table
                    .get_mut(name)
                    .expect("schema defined")
                    .spec,
            ),
            Struct(name) => update(self.struct_specs.entry(name.symbol).or_default()),
            Module => update(&mut self.module_spec),
        }
    }

    /// Sets up an expression translator for the given spec block context. If kind
    /// is given, includes all the symbols which can be consumed by the condition,
    /// otherwise only defines type parameters.
    fn exp_translator_for_context<'module_translator>(
        &'module_translator mut self,
        loc: &Loc,
        context: &SpecBlockContext,
        kind: &ConditionKind,
    ) -> ExpTranslator<'env, 'translator, 'module_translator> {
        use SpecBlockContext::*;
        let allows_old = kind.allows_old();
        let mut et = match context {
            Function(name) => {
                let entry = &self
                    .parent
                    .fun_table
                    .get(name)
                    .expect("invalid spec block context")
                    .clone();
                let mut et = ExpTranslator::new_with_old(self, allows_old);
                for (pos, TypeParameter(name, kind, loc)) in entry.type_params.iter().enumerate() {
                    et.define_type_param(
                        loc,
                        *name,
                        Type::new_param(pos),
                        kind.clone(),
                        false, /*report_errors*/
                    );
                }
                et.enter_scope();
                for (idx, Parameter(n, ty, loc)) in entry.params.iter().enumerate() {
                    et.define_local(loc, *n, ty.clone(), None, Some(idx));
                }
                // Define the placeholders for the result values of a function if this condition
                // is evaluated when the function returns.
                if matches!(
                    kind,
                    ConditionKind::Ensures | ConditionKind::Emits | ConditionKind::LetPost(..)
                ) {
                    et.enter_scope();
                    if let Type::Tuple(ts) = &entry.result_type {
                        for (i, ty) in ts.iter().enumerate() {
                            let name = et.symbol_pool().make(&format!("result_{}", i + 1));
                            let oper = Some(Operation::Result(i));
                            et.define_local(loc, name, ty.clone(), oper, None);
                        }
                    } else {
                        let name = et.symbol_pool().make("result");
                        let oper = Some(Operation::Result(0));
                        et.define_local(loc, name, entry.result_type.clone(), oper, None);
                    }
                }

                et
            },
            FunctionCodeV2(name, locals, from_lambda) => {
                let entry = &self
                    .parent
                    .fun_table
                    .get(name)
                    .expect("invalid spec block context")
                    .clone();
                let mut et = ExpTranslator::new_with_old(self, allows_old);
                for (pos, TypeParameter(name, kind, loc)) in entry.type_params.iter().enumerate() {
                    et.define_type_param(loc, *name, Type::new_param(pos), kind.clone(), false);
                }

                et.enter_scope();
                for (sym, (loc, type_, index)) in locals {
                    et.define_local(loc, *sym, type_.clone(), None, *index)
                }

                if from_lambda.is_some()
                    && matches!(kind, ConditionKind::Ensures | ConditionKind::Emits)
                {
                    let (_, ty) = from_lambda.clone().unwrap();
                    et.enter_scope();
                    if let Type::Tuple(ts) = &ty {
                        for (i, ty) in ts.iter().enumerate() {
                            let name: Symbol = et.symbol_pool().make(&format!("result_{}", i + 1));
                            let oper = Some(Operation::Result(i));
                            et.define_local(loc, name, ty.clone(), oper, None);
                        }
                    } else {
                        let name = et.symbol_pool().make("result");
                        let oper = Some(Operation::Result(0));
                        et.define_local(loc, name, ty.clone(), oper, None);
                    }
                }
                et
            },
            Struct(name) => {
                let entry = &self
                    .parent
                    .struct_table
                    .get(name)
                    .expect("invalid spec block context")
                    .clone();

                let mut et = ExpTranslator::new_with_old(self, allows_old);
                et.define_type_params(loc, &entry.type_params, false);
                // Build the self type with proper type parameter instantiation.
                // Type params were just defined as TypeParameter(0), TypeParameter(1), ...
                let self_type_args: Vec<Type> = (0..entry.type_params.len())
                    .map(|i| Type::TypeParameter(i as u16))
                    .collect();
                if let StructLayout::Singleton(fields, _is_positional) = &entry.layout {
                    et.enter_scope();
                    for f in fields.values() {
                        // Field `self` is omitted from local bindings
                        // so `self` can be used to refer to the `self` parameter.
                        if f.name.display(et.symbol_pool()).to_string()
                            == well_known::RECEIVER_PARAM_NAME
                        {
                            continue;
                        }
                        et.define_local(
                            loc,
                            f.name,
                            f.ty.clone(),
                            Some(Operation::Select(
                                entry.module_id,
                                entry.struct_id,
                                FieldId::new(f.name),
                            )),
                            None,
                        );
                    }
                    // Ghost fields are also bindable bare in struct invariants
                    // (`invariant g > 0` instead of only `invariant self.g > 0`).
                    for f in entry.ghost_fields.values() {
                        et.define_local(
                            loc,
                            f.name,
                            f.ty.clone(),
                            Some(Operation::Select(
                                entry.module_id,
                                entry.struct_id,
                                FieldId::new(f.name),
                            )),
                            None,
                        );
                    }
                    let receiver_param_name =
                        et.symbol_pool().make(well_known::RECEIVER_PARAM_NAME);
                    let struct_type =
                        Type::Struct(entry.module_id, entry.struct_id, self_type_args);
                    et.define_local(loc, receiver_param_name, struct_type, None, None);
                } else if let StructLayout::Variants(_) = &entry.layout {
                    et.enter_scope();
                    // Ghost fields on enums are variant-agnostic and also
                    // bindable bare in struct invariants.
                    for f in entry.ghost_fields.values() {
                        et.define_local(
                            loc,
                            f.name,
                            f.ty.clone(),
                            Some(Operation::Select(
                                entry.module_id,
                                entry.struct_id,
                                FieldId::new(f.name),
                            )),
                            None,
                        );
                    }
                    let receiver_param_name =
                        et.symbol_pool().make(well_known::RECEIVER_PARAM_NAME);
                    let struct_type =
                        Type::Struct(entry.module_id, entry.struct_id, self_type_args);
                    et.define_local(loc, receiver_param_name, struct_type, None, None);
                }

                et
            },
            Module => {
                let mut et = ExpTranslator::new_with_old(self, allows_old);

                // define the type params
                match kind {
                    ConditionKind::GlobalInvariant(ty_params)
                    | ConditionKind::GlobalInvariantUpdate(ty_params) => et.define_type_params(
                        loc,
                        &TypeParameter::from_symbols(ty_params.iter()),
                        false,
                    ),
                    _ => (),
                }

                et
            },
            Schema(name) => {
                let entry = self
                    .parent
                    .spec_schema_table
                    .get(name)
                    .expect("schema defined");
                // Unfortunately need to clone elements from the entry because we need mut borrow
                // of self for expression build.
                let type_params = entry.type_params.clone();
                let all_vars = entry.all_vars.clone();
                let mut et = ExpTranslator::new_with_old(self, allows_old);
                et.define_type_params(loc, &type_params, false);
                et.enter_scope();
                for (n, entry) in all_vars {
                    et.define_local(loc, n, entry.type_, None, None);
                }

                et
            },
        };

        // Add lets to translator.
        if !et.parent.spec_block_lets.is_empty() {
            // Put them into a new scope, they can shadow outer names.
            et.enter_scope();
            for (name, (post_state, node_id)) in et.parent.spec_block_lets.clone() {
                // If allow_old is true, we are looking at a condition in a post state like ensures.
                // In this case all lets are available. If allow_old is false, only !post_state
                // lets are available.
                if allows_old || !post_state {
                    let ty = et.parent.parent.env.get_node_type(node_id);
                    let loc = et.parent.parent.env.get_node_loc(node_id);
                    et.define_let_local(&loc, name, ty);
                }
            }
        }

        et
    }

    /// Checks if both package and friend visibility/declaration are used in the same module
    fn check_visibility_compatibility(&self) {
        if let Some(package_vis_loc) = &self.package_fun_loc {
            let package_vis_loc = self.parent.to_loc(package_vis_loc);
            let friend_vis_loc = if let Some(friend_vis_loc) = &self.friend_visibility_loc {
                Some(self.parent.to_loc(friend_vis_loc))
            } else {
                self.friend_decls
                    .first()
                    .map(|friend_decl| friend_decl.loc.clone())
            };
            if let Some(friend_vis_loc) = friend_vis_loc {
                self.parent.env.diag_with_labels(
                    Severity::Error,
                    &friend_vis_loc,
                    "Cannot use both package and friend visibility in the same module",
                    vec![
                        (
                            package_vis_loc,
                            "package visibility declared here".to_string(),
                        ),
                        (
                            friend_vis_loc.clone(),
                            "friend visibility declared here".to_string(),
                        ),
                    ],
                );
            }
        }
    }
}

/// ## Condition Definition Analysis

impl ModuleBuilder<'_, '_> {
    /// Check whether the condition is allowed in the given context. Return true if so, otherwise
    /// report an error and return false.
    fn check_condition_is_valid(
        &mut self,
        context: &SpecBlockContext,
        loc: &Loc,
        cond: &Condition,
        detail: &str,
    ) -> bool {
        use SpecBlockContext::*;
        let notes = vec![];
        let mut ok = match context {
            Module => cond.kind.allowed_on_module(),
            Struct(_) => cond.kind.allowed_on_struct(),
            Function(name) => {
                let entry = self.parent.fun_table.get(name).expect("function defined");
                cond.kind.allowed_on_fun_decl(entry.visibility)
                    || (entry.kind == FunctionKind::Lemma && cond.kind == ConditionKind::Decreases)
            },
            FunctionCodeV2(.., from_lambda) => {
                if from_lambda.is_some() {
                    cond.kind.allowed_on_lambda_spec()
                } else {
                    cond.kind.allowed_on_fun_impl()
                }
            },
            Schema(_) => true,
        };
        if !ok {
            self.parent.error_with_notes(
                loc,
                &format!("`{}` not allowed in {} {}", cond.kind, context, detail),
                notes,
            );
        }
        if !cond.kind.allows_old() {
            // Check whether the inclusion is correct regards usage of post state.

            // First check for lets.
            for (name, _) in cond.exp.free_vars_with_types(self.parent.env) {
                if let Some((true, id)) = self.spec_block_lets.get(&name) {
                    let label_cond = (cond.loc.clone(), "not allowed to use post state".to_owned());
                    let label_let = (
                        self.parent.env.get_node_loc(*id),
                        "let defined here".to_owned(),
                    );
                    self.parent.env.diag_with_labels(
                        Severity::Error,
                        loc,
                        &format!(
                            "let bound `{}` propagated via schema inclusion is referring to post state",
                            name.display(self.parent.env.symbol_pool())
                        ),
                        vec![label_cond, label_let],
                    );
                    ok = false;
                }
            }

            // Next check for old(..) and Operation::Result
            let mut visitor = |e: &ExpData| {
                if let ExpData::Call(id, Operation::Old, ..)
                | ExpData::Call(id, Operation::Result(..), ..) = e
                {
                    let label_cond = (
                        cond.loc.clone(),
                        "not allowed to refer to post state".to_owned(),
                    );
                    let label_exp = (
                        self.parent.env.get_node_loc(*id),
                        "expression referring to post state".to_owned(),
                    );
                    self.parent.env.diag_with_labels(
                        Severity::Error,
                        loc,
                        "invalid reference to post state",
                        vec![label_cond, label_exp],
                    );
                    ok = false;
                }
                true // continue visit, note all problematic subexprs
            };
            cond.exp.visit_post_order(&mut visitor);
        } else if !context.allow_old() {
            let name = context.name().expect("should have name");
            // For `old(..)` in an inline spec block, restrict the wrapped
            // expression to function parameters and global state: local
            // variables have no value at function entry. Everything built
            // from parameters, `global`/`exists` reads, selections thereof,
            // and pure operations is admissible.
            let entry = self.parent.fun_table.get(name).expect("function defined");
            let param_count = entry.params.len();
            // Variables bound within the condition itself (quantifiers, lets,
            // lambdas) are rigid values, not state-dependent: `old(..)`
            // reinterprets only state reads. Only occurrences free in the
            // whole condition refer to locals of the enclosing function.
            let mut free_occurrences = BTreeSet::new();
            cond.exp.visit_free_local_vars(|id, _sym| {
                free_occurrences.insert(id);
            });
            let mut visitor = |e: &ExpData| {
                if let ExpData::Call(_, Operation::Old, args) = e {
                    let arg = &args[0];
                    let mut offender = None;
                    arg.visit_pre_order(&mut |sub| {
                        if offender.is_some() {
                            return false;
                        }
                        match sub {
                            ExpData::LocalVar(id, _) if free_occurrences.contains(id) => {
                                offender = Some(*id);
                                false
                            },
                            ExpData::Temporary(id, idx) if *idx >= param_count => {
                                offender = Some(*id);
                                false
                            },
                            _ => true,
                        }
                    });
                    if let Some(offender_id) = offender {
                        let label_cond = (
                            cond.loc.clone(),
                            "only function parameters and global state can be used \
                            in old(..) in inline spec blocks"
                                .to_owned(),
                        );
                        let label_exp = (
                            self.parent.env.get_node_loc(offender_id),
                            "this refers to a local variable, which has no value \
                            at function entry"
                                .to_owned(),
                        );
                        self.parent.env.diag_with_labels(
                            Severity::Error,
                            loc,
                            "invalid old(..) expression in inline spec block",
                            vec![label_cond, label_exp],
                        );
                        ok = false;
                    }
                }
                true // continue visit, note all problematic subexprs
            };
            cond.exp.visit_post_order(&mut visitor);
        }
        ok
    }

    /// Add the given conditions to the context, after checking whether they are valid in the
    /// context. Reports errors for invalid conditions. Also detects name clashes of let-bound
    /// names.
    fn add_conditions_to_context(
        &mut self,
        context: &SpecBlockContext,
        loc: &Loc,
        conditions: Vec<Condition>,
        context_properties: PropertyBag,
        error_msg: &str,
    ) {
        use ConditionKind::*;
        // Compute the let-bound names in the context block. (We misuse the update_spec function
        // to get hold of them.)
        let mut bound_lets = BTreeSet::new();
        self.update_spec(context, |spec| {
            bound_lets = spec
                .conditions
                .iter()
                .filter_map(|c| match &c.kind {
                    LetPost(name, _) | LetPre(name, _) => Some(*name),
                    _ => None,
                })
                .collect()
        });

        // We build a substitution for imported let names which clash with names in the context.
        let mut let_substitution = BTreeMap::new();
        for mut cond in conditions {
            if !let_substitution.is_empty() {
                // If there is a non-empty let_substitution, apply it to all expressions in the
                // condition.
                let Condition {
                    loc,
                    kind,
                    properties,
                    exp,
                    additional_exps,
                } = cond;
                let mut replacer = |id: NodeId, target: RewriteTarget| {
                    if let RewriteTarget::LocalVar(name) = target {
                        if let Some(unique_name) = let_substitution.get(&name) {
                            return Some(ExpData::LocalVar(id, *unique_name).into_exp());
                        }
                    }
                    None
                };
                let mut rewriter = ExpRewriter::new(self.parent.env, &mut replacer);
                let exp = rewriter.rewrite_exp(exp);
                let additional_exps = additional_exps
                    .into_iter()
                    .map(|e| rewriter.rewrite_exp(e))
                    .collect_vec();
                cond = Condition {
                    loc,
                    kind,
                    properties,
                    exp,
                    additional_exps,
                }
            }

            // If this is a let, check for name collision.
            match &cond.kind {
                LetPost(name, loc) | LetPre(name, loc) => {
                    let name = *name;
                    if bound_lets.contains(&name) {
                        // Find a new name by appending #0, #1, .. to this name.
                        let mut cnt = 1;
                        let new_name = loop {
                            let symbol_pool = self.parent.env.symbol_pool();
                            let new_name =
                                symbol_pool.make(&format!("{}#{}", name.display(symbol_pool), cnt));
                            if !bound_lets.contains(&new_name) {
                                break new_name;
                            }
                            cnt += 1;
                        };
                        let_substitution.insert(name, new_name);
                        if matches!(&cond.kind, LetPost(..)) {
                            cond.kind = LetPost(new_name, loc.clone())
                        } else {
                            cond.kind = LetPre(new_name, loc.clone())
                        }
                        bound_lets.insert(new_name);
                    } else {
                        bound_lets.insert(name);
                    }
                },
                _ => {},
            }

            // If this is a schema invariant, convert the kind based on its application context
            if cond.kind == ConditionKind::SchemaInvariant {
                let new_kind = match context {
                    SpecBlockContext::Module => ConditionKind::GlobalInvariant(vec![]),
                    SpecBlockContext::Struct(..) => ConditionKind::StructInvariant,
                    SpecBlockContext::Function(..) => ConditionKind::FunctionInvariant,
                    SpecBlockContext::FunctionCodeV2(_, _, Some(..)) => {
                        ConditionKind::FunctionInvariant
                    },
                    SpecBlockContext::FunctionCodeV2(_, _, None) => ConditionKind::LoopInvariant,
                    SpecBlockContext::Schema(..) => {
                        // this is the initial pass that put the condition into the schema context
                        cond.kind.clone()
                    },
                };
                cond.kind = new_kind;
            }

            // Expand invariants on functions in requires/ensures
            let derived_conds = if matches!(
                context,
                SpecBlockContext::Function(..) | SpecBlockContext::FunctionCodeV2(_, _, Some(..))
            ) && matches!(cond.kind, FunctionInvariant)
            {
                let mut ensures = cond.clone();
                ensures.kind = ConditionKind::Ensures;
                cond.kind = ConditionKind::Requires;
                vec![cond, ensures]
            } else {
                vec![cond]
            };

            for mut derived_cond in derived_conds {
                // Merge context properties.
                derived_cond.properties.extend(context_properties.clone());

                // Add condition to context.
                if self.check_condition_is_valid(context, loc, &derived_cond, error_msg)
                    && !self
                        .parent
                        .env
                        .is_property_true(&derived_cond.properties, CONDITION_DEACTIVATED_PROP)
                        .unwrap_or(false)
                {
                    self.update_spec(context, |spec| spec.conditions.push(derived_cond));
                }
            }
        }
    }

    /// Definition analysis for a condition.
    fn def_ana_condition(
        &mut self,
        loc: &Loc,
        context: &SpecBlockContext,
        kind: ConditionKind,
        properties: PropertyBag,
        exp: &EA::Exp,
        additional_exps: &[EA::Exp],
    ) {
        if matches!(kind, ConditionKind::SucceedsIf)
            || (kind == ConditionKind::Decreases && !self.is_lemma_context(context))
        {
            self.parent.error(loc, "condition kind is not supported");
            return;
        }
        let expected_type = self.expected_type_for_condition(&kind);
        let mut et = self.exp_translator_for_context(loc, context, &kind);
        let (translated, translated_additional) = match kind {
            ConditionKind::Decreases => {
                // `decreases e` or `decreases (e1, ..., en)`: integer components.
                if !additional_exps.is_empty() {
                    et.error(loc, "additional expressions not allowed with `decreases`");
                }
                let (_, translated) = et.translate_exp_free(exp);
                let mut components = match translated {
                    ExpData::Call(_, Operation::Tuple, items) => items,
                    other => vec![other.into_exp()],
                };
                if components.is_empty() {
                    et.error(loc, "`decreases` requires at least one component");
                    return;
                }
                for component in &components {
                    let ty = et.get_node_type(component.node_id());
                    if !ty.is_number() {
                        et.error(
                            &et.env().get_node_loc(component.node_id()),
                            "`decreases` components must be integers",
                        );
                    }
                }
                let first = components.remove(0);
                (first, components)
            },
            ConditionKind::AbortsIf => (
                et.translate_exp(exp, &expected_type).into_exp(),
                additional_exps
                    .iter()
                    .map(|code| {
                        et.translate_exp(code, &Type::Primitive(PrimitiveType::Num))
                            .into_exp()
                    })
                    .collect_vec(),
            ),
            ConditionKind::AbortsWith => {
                // Parser has created a dummy exp, codes are all in additional_exps
                let mut exps = additional_exps
                    .iter()
                    .map(|code| {
                        et.translate_exp(code, &Type::Primitive(PrimitiveType::Num))
                            .into_exp()
                    })
                    .collect_vec();
                let first = exps.remove(0);
                (first, exps)
            },
            ConditionKind::Emits => {
                // `first` is the "message" part, and `second` is the "handle" part.
                // For a `second` of type `event::EventHandle<T>`, `first` must have type `T`.
                // A `second` of unit type stands for no handle: the event is a module event.
                // The prover rejects any other `second`.
                let (handle_ty, second) = et.translate_exp_free(&additional_exps[0]);
                let is_event_handle = |et: &ExpTranslator, mid: &ModuleId, sid: &StructId| {
                    let name = et.parent.parent.get_struct_name(mid.qualified(*sid));
                    et.env()
                        .is_wellknown_event_handle_name(&name.module_name, name.symbol)
                };
                let first = match handle_ty.skip_reference() {
                    Type::Struct(mid, sid, inst)
                        if inst.len() == 1 && is_event_handle(&et, mid, sid) =>
                    {
                        et.translate_exp(exp, &inst[0])
                    },
                    _ => et.translate_exp_free(exp).1,
                };
                let mut exps = vec![second.into_exp()];
                if additional_exps.len() > 1 {
                    exps.push(et.translate_exp(&additional_exps[1], &BOOL_TYPE).into_exp());
                }
                (first.into_exp(), exps)
            },
            ConditionKind::Axiom(ref type_params) => {
                et.define_type_params(loc, &TypeParameter::from_symbols(type_params.iter()), false);
                (et.translate_exp(exp, &expected_type).into_exp(), vec![])
            },
            _ => {
                if !additional_exps.is_empty() {
                    et.error(
                        loc,
                        "additional expressions only allowed with `aborts_if`, `aborts_with`, `modifies`, or `emits`",
                    );
                }
                (et.translate_exp(exp, &expected_type).into_exp(), vec![])
            },
        };
        let translated = et.post_process_body(translated);
        let translated_additional = translated_additional
            .into_iter()
            .map(|e| et.post_process_body(e))
            .collect();
        et.finalize_types(true);
        self.add_conditions_to_context(
            context,
            loc,
            vec![Condition {
                loc: loc.clone(),
                kind,
                properties,
                exp: translated,
                additional_exps: translated_additional,
            }],
            PropertyBag::default(),
            "",
        );
    }

    /// Compute the expected type for the expression in a condition.
    fn expected_type_for_condition(&mut self, _kind: &ConditionKind) -> Type {
        BOOL_TYPE.clone()
    }

    /// Convert a condition kind from AST into the ConditionKind known by the move model.
    fn convert_condition_kind(
        &mut self,
        kind: &EA::SpecConditionKind,
        context: &SpecBlockContext,
    ) -> Option<ConditionKind> {
        // Defines a type local with duplication check
        fn define_type_param(
            builder: &mut ModuleBuilder,
            ty_params_defined: &mut BTreeMap<Symbol, Loc>,
            name: &Name,
        ) -> Option<(Symbol, Loc)> {
            let symbol = builder.symbol_pool().make(&name.value);
            let loc = builder.parent.to_loc(&name.loc);
            if let Some(old_loc) = ty_params_defined.get(&symbol) {
                builder
                    .parent
                    .error(&loc, &format!("duplicate declaration of `{}`", name.value));
                builder.parent.note(
                    old_loc,
                    &format!("previous declaration of `{}`", name.value),
                );
                None
            } else {
                ty_params_defined.insert(symbol, loc.clone());
                Some((symbol, loc))
            }
        }

        fn define_type_params(
            builder: &mut ModuleBuilder,
            type_params: &[(Name, EA::AbilitySet)],
        ) -> Option<Vec<(Symbol, Loc)>> {
            let mut ty_params_defined = BTreeMap::new();
            type_params
                .iter()
                .map(|(name, _)| define_type_param(builder, &mut ty_params_defined, name))
                .collect()
        }

        use ConditionKind::*;
        use EA::SpecConditionKind_ as PK;
        let converted = match &kind.value {
            PK::Assert => Assert,
            PK::Assume => Assume,
            PK::Decreases => Decreases,
            PK::Emits => Emits,
            PK::Ensures => Ensures,
            PK::Requires => Requires,
            PK::AbortsIf => AbortsIf,
            PK::AbortsWith => AbortsWith,
            PK::SucceedsIf => SucceedsIf,
            PK::Invariant(ty_params) => {
                let tys = define_type_params(self, ty_params)?;
                match context {
                    SpecBlockContext::Module => GlobalInvariant(tys),
                    SpecBlockContext::Struct(..) => {
                        if !tys.is_empty() {
                            self.parent.env.error(
                                &self.parent.to_loc(&kind.loc),
                                "type parameters are not allowed in struct invariants",
                            )
                        }
                        StructInvariant
                    },
                    SpecBlockContext::Function(..)
                    | SpecBlockContext::FunctionCodeV2(_, _, Some(..)) => {
                        if !tys.is_empty() {
                            self.parent.env.error(
                                &self.parent.to_loc(&kind.loc),
                                "type parameters are not allowed in function invariants",
                            )
                        }
                        FunctionInvariant
                    },
                    SpecBlockContext::FunctionCodeV2(_, _, None) => {
                        if !tys.is_empty() {
                            self.parent.env.error(
                                &self.parent.to_loc(&kind.loc),
                                "type parameters are not allowed in loop invariants",
                            )
                        }
                        LoopInvariant
                    },
                    SpecBlockContext::Schema(..) => {
                        if !tys.is_empty() {
                            self.parent.env.error(
                                &self.parent.to_loc(&kind.loc),
                                "type parameters are not allowed in schema invariants",
                            )
                        }
                        SchemaInvariant
                    },
                }
            },
            PK::InvariantUpdate(ty_params) => {
                let tys = define_type_params(self, ty_params)?;
                if !matches!(context, SpecBlockContext::Module) {
                    self.parent.env.error(
                        &self.parent.to_loc(&kind.loc),
                        "update invariants are only allowed in module specs",
                    )
                }
                GlobalInvariantUpdate(tys)
            },
            PK::Axiom(ty_params) => Axiom(define_type_params(self, ty_params)?),
        };
        Some(converted)
    }
}

/// ## Spec Function Definition Analysis

impl ModuleBuilder<'_, '_> {
    /// Definition analysis for a specification helper function.
    fn def_ana_spec_fun(
        &mut self,
        uninterpreted: bool,
        _signature: &EA::FunctionSignature,
        modifies: &[EA::Exp],
        reads: &[EA::Type],
        weight: Option<u32>,
        body: &EA::FunctionBody,
    ) {
        // Stash `[weight = N]` in the spec fun's properties for the Boogie backend.
        if let Some(n) = weight {
            use num::BigInt;
            let weight_sym = self.symbol_pool().make(WEIGHT_PROP);
            self.spec_funs[self.spec_fun_index]
                .spec
                .borrow_mut()
                .properties
                .insert(
                    weight_sym,
                    PropertyValue::Value(Value::Number(BigInt::from(n))),
                );
        }
        if !modifies.is_empty() || !reads.is_empty() {
            let entry = &self.spec_funs[self.spec_fun_index];
            let type_params = entry.type_params.clone();
            let params = entry.params.clone();
            let mut et = ExpTranslator::new_with_old(self, true);
            let loc = et.to_loc(&body.loc);
            et.define_type_params(&loc, &type_params, false);
            et.enter_scope();
            for Parameter(n, ty, loc) in params {
                et.define_local(&loc, n, ty, None, None);
            }
            let translated_modifies: Vec<Exp> = modifies
                .iter()
                .map(|target| {
                    let exp = et.translate_modify_target(target).into_exp();
                    et.post_process_body(exp)
                })
                .collect();
            // Translate reads types to QualifiedInstId<StructId>
            let mut reads_targets = BTreeSet::new();
            for ty in reads {
                let translated_ty = et.translate_type(ty);
                if let Type::Struct(module_id, struct_id, inst) = &translated_ty {
                    reads_targets.insert(module_id.qualified_inst(*struct_id, inst.clone()));
                } else {
                    et.error(
                        &loc,
                        &format!(
                            "expected a resource type, found `{}`",
                            translated_ty.display(&et.type_display_context()),
                        ),
                    );
                }
            }
            et.finalize_types(true);
            let frame = self.spec_funs[self.spec_fun_index]
                .frame_spec
                .get_or_insert_with(FrameSpec::default);
            frame.modifies_targets = translated_modifies;
            frame.reads_targets = reads_targets;
        }
        match &body.value {
            EA::FunctionBody_::Defined(seq) => {
                let entry = &self.spec_funs[self.spec_fun_index];
                let type_params = entry.type_params.clone();
                let params = entry.params.clone();
                let result_type = entry.result_type.clone();
                // Always allow old() in spec fun bodies
                let mut et = ExpTranslator::new_with_old(self, true);
                let loc = et.to_loc(&body.loc);
                et.define_type_params(&loc, &type_params, false);
                et.enter_scope();
                for Parameter(n, ty, loc) in params {
                    et.define_local(&loc, n, ty, None, None);
                }
                let translated =
                    et.translate_seq(&loc, seq, &result_type, &ErrorMessageContext::Return);
                // Run type inference finalization so post processing has all available type information,
                // but do not report errors yet because receiver functions can add more type bindings.
                // TODO: refactor `finalize_types` to run it only once.
                et.finalize_types(false);
                let translated = et.post_process_body(translated.into_exp());
                // Run finalization again, this time with reporting errors.
                et.finalize_types(true);
                self.spec_funs[self.spec_fun_index].body = Some(translated);
            },
            EA::FunctionBody_::Native => {
                if !uninterpreted {
                    self.spec_funs[self.spec_fun_index].is_native = true
                }
            },
        }
        self.spec_fun_index += 1;
    }

    fn def_ana_modifies_of(
        &mut self,
        loc: &Loc,
        context: &SpecBlockContext,
        fun_param: &Spanned<move_symbol_pool::Symbol>,
        params: &[(PA::Var, EA::Type)],
        targets: &[EA::Exp],
        all: bool,
    ) {
        let (owner_name, is_struct) = match context {
            SpecBlockContext::Function(name) => (name.clone(), false),
            SpecBlockContext::Struct(name) => (name.clone(), true),
            _ => {
                self.parent.env.error(
                    loc,
                    "`modifies_of` can only appear in a function or struct spec block",
                );
                return;
            },
        };
        // Validate that fun_param names a function-typed parameter or field.
        let param_sym = self.symbol_pool().make(&fun_param.value);
        if is_struct {
            if !self.validate_struct_fun_field(loc, &owner_name, param_sym) {
                return;
            }
        } else if let Some(entry) = self.parent.fun_table.get(&owner_name) {
            let found = entry
                .params
                .iter()
                .any(|Parameter(name, ty, _)| *name == param_sym && ty.is_function());
            if !found {
                self.parent.env.error(
                    loc,
                    &format!(
                        "`{}` is not a function-typed parameter of `{}`",
                        fun_param.value,
                        owner_name.display(self.parent.env)
                    ),
                );
                return;
            }
        }
        let mut et = ExpTranslator::new_with_old(self, true);
        et.enter_scope();
        // Define the formal parameter names so target expressions can reference them
        let translated_params: Vec<Parameter> = params
            .iter()
            .map(|(v, ty)| {
                let ty = et.translate_type(ty);
                let sym = et.symbol_pool().make(&v.0.value);
                let loc = et.to_loc(&v.0.loc);
                et.define_local(&loc, sym, ty.clone(), None, None);
                Parameter(sym, ty, loc)
            })
            .collect();
        let translated_targets: Vec<Exp> = targets
            .iter()
            .map(|target| {
                let exp = et.translate_modify_target(target).into_exp();
                et.post_process_body(exp)
            })
            .collect();
        et.finalize_types(true);
        // Find or create entry for this parameter/field
        let entries = if is_struct {
            self.struct_field_access_of
                .entry(owner_name.symbol)
                .or_default()
        } else {
            self.fun_param_access_of
                .entry(owner_name.symbol)
                .or_default()
        };
        if let Some(entry) = entries.iter_mut().find(|e| e.fun_param == param_sym) {
            entry.modifies_params = translated_params;
            entry.frame_spec.modifies_targets = translated_targets;
            entry.frame_spec.modifies_all = all;
        } else {
            entries.push(FunParamAccessOf {
                loc: loc.clone(),
                fun_param: param_sym,
                modifies_params: translated_params,
                frame_spec: FrameSpec {
                    modifies_targets: translated_targets,
                    reads_targets: BTreeSet::new(),
                    modifies_all: all,
                    ..Default::default()
                },
                used_memory: BTreeSet::new(),
                old_memory: BTreeSet::new(),
            });
        }
    }

    fn def_ana_reads_of(
        &mut self,
        loc: &Loc,
        context: &SpecBlockContext,
        fun_param: &Spanned<move_symbol_pool::Symbol>,
        types: &[EA::Type],
        all: bool,
    ) {
        let (owner_name, is_struct) = match context {
            SpecBlockContext::Function(name) => (name.clone(), false),
            SpecBlockContext::Struct(name) => (name.clone(), true),
            _ => {
                self.parent.env.error(
                    loc,
                    "`reads_of` can only appear in a function or struct spec block",
                );
                return;
            },
        };
        // Validate that fun_param names a function-typed parameter or field.
        let param_sym = self.symbol_pool().make(&fun_param.value);
        if is_struct {
            if !self.validate_struct_fun_field(loc, &owner_name, param_sym) {
                return;
            }
        } else if let Some(entry) = self.parent.fun_table.get(&owner_name) {
            let found = entry
                .params
                .iter()
                .any(|Parameter(name, ty, _)| *name == param_sym && ty.is_function());
            if !found {
                self.parent.env.error(
                    loc,
                    &format!(
                        "`{}` is not a function-typed parameter of `{}`",
                        fun_param.value,
                        owner_name.display(self.parent.env)
                    ),
                );
                return;
            }
        }
        let mut et = ExpTranslator::new(self);
        let mut reads_types = BTreeSet::new();
        for ty in types {
            let translated_ty = et.translate_type(ty);
            // Resolve the type to a struct type
            if let Type::Struct(module_id, struct_id, inst) = &translated_ty {
                reads_types.insert(module_id.qualified_inst(*struct_id, inst.clone()));
            } else {
                et.error(
                    loc,
                    &format!(
                        "expected a resource type, found `{}`",
                        translated_ty.display(&et.type_display_context()),
                    ),
                );
            }
        }
        et.finalize_types(true);
        let param_sym = self.symbol_pool().make(&fun_param.value);
        // Find or create entry for this parameter/field
        let entries = if is_struct {
            self.struct_field_access_of
                .entry(owner_name.symbol)
                .or_default()
        } else {
            self.fun_param_access_of
                .entry(owner_name.symbol)
                .or_default()
        };
        if let Some(entry) = entries.iter_mut().find(|e| e.fun_param == param_sym) {
            entry.frame_spec.reads_targets = reads_types;
            entry.frame_spec.reads_all = all;
        } else {
            entries.push(FunParamAccessOf {
                loc: loc.clone(),
                fun_param: param_sym,
                modifies_params: vec![],
                frame_spec: FrameSpec {
                    modifies_targets: vec![],
                    reads_targets: reads_types,
                    reads_all: all,
                    ..Default::default()
                },
                used_memory: BTreeSet::new(),
                old_memory: BTreeSet::new(),
            });
        }
    }

    /// Validate that `field_sym` names a function-typed field in the struct `struct_name`.
    fn validate_struct_fun_field(
        &self,
        loc: &Loc,
        struct_name: &QualifiedSymbol,
        field_sym: Symbol,
    ) -> bool {
        if let Some(entry) = self.parent.struct_table.get(struct_name) {
            let found = match &entry.layout {
                StructLayout::Singleton(fields, _) => fields
                    .values()
                    .any(|f| f.name == field_sym && f.ty.is_function()),
                StructLayout::Variants(variants) => variants.iter().any(|v| {
                    v.fields
                        .values()
                        .any(|f| f.name == field_sym && f.ty.is_function())
                }),
                StructLayout::None => false,
            };
            if !found {
                self.parent.env.error(
                    loc,
                    &format!(
                        "`{}` is not a function-typed field of `{}`",
                        field_sym.display(self.symbol_pool()),
                        struct_name.display(self.parent.env)
                    ),
                );
                return false;
            }
        }
        true
    }

    fn def_ana_modifies(&mut self, loc: &Loc, context: &SpecBlockContext, targets: &[EA::Exp]) {
        let mut et = self.exp_translator_for_context(loc, context, &ConditionKind::AbortsIf);
        let mut translated: Vec<Exp> = vec![];
        for target in targets {
            let (_, exp) = et.translate_exp_free(target);
            match &exp {
                ExpData::Call(_, Operation::Global(_), _) => {
                    let exp = et.post_process_body(exp.into_exp());
                    translated.push(exp);
                },
                _ => {
                    et.error(&et.to_loc(&target.loc), "global resource access expected");
                },
            }
        }
        et.finalize_types(true);
        self.update_spec(context, |spec| {
            let frame = spec.frame_spec.get_or_insert_with(FrameSpec::default);
            frame.modifies_targets.extend(translated);
        });
    }

    fn def_ana_reads(&mut self, loc: &Loc, context: &SpecBlockContext, types: &[EA::Type]) {
        let mut et = self.exp_translator_for_context(loc, context, &ConditionKind::AbortsIf);
        let mut resolved = BTreeSet::new();
        for ty in types {
            let translated_ty = et.translate_type(ty);
            if let Type::Struct(module_id, struct_id, inst) = &translated_ty {
                resolved.insert(module_id.qualified_inst(*struct_id, inst.clone()));
            } else {
                et.error(
                    loc,
                    &format!(
                        "expected a resource type, found `{}`",
                        translated_ty.display(&et.type_display_context()),
                    ),
                );
            }
        }
        et.finalize_types(true);
        self.update_spec(context, |spec| {
            let frame = spec.frame_spec.get_or_insert_with(FrameSpec::default);
            frame.reads_targets.extend(resolved);
        });
    }
}

/// ## Ghost Field Definition Analysis

impl ModuleBuilder<'_, '_> {
    /// Declaration analysis for a ghost field (`ghost f: T;`) in a struct
    /// spec block: registers a model-only field on the struct. Ghost fields
    /// have no runtime counterpart; they are fresh (unconstrained) when the
    /// struct is packed, carried along by every copy/move/borrow, excluded
    /// from equality, and only accessible in specification expressions. This
    /// runs in the declaration phase so that inline spec blocks in function
    /// bodies, which are translated before struct spec blocks are
    /// definition-analyzed, can reference ghost fields.
    fn decl_ana_ghost_field(
        &mut self,
        loc: &Loc,
        struct_name: &QualifiedSymbol,
        name: &Name,
        type_parameters: &[(Name, EA::AbilitySet)],
        type_: &EA::Type,
        init: &Option<EA::Exp>,
    ) {
        let struct_name = struct_name.clone();
        if !type_parameters.is_empty() {
            self.parent
                .env
                .error(loc, "ghost fields cannot have their own type parameters");
            return;
        }
        let entry = self
            .parent
            .struct_table
            .get(&struct_name)
            .expect("invalid spec block context")
            .clone();
        // Translate the field type with the struct's type parameters in scope.
        let mut et = ExpTranslator::new(self);
        for (pos, TypeParameter(tp_name, tp_kind, tp_loc)) in entry.type_params.iter().enumerate() {
            et.define_type_param(
                tp_loc,
                *tp_name,
                Type::new_param(pos),
                tp_kind.clone(),
                false, /*report_errors*/
            );
        }
        let ty = et.translate_type(type_);
        // Reference types would generate ill-typed Boogie: the datatype
        // constructor arg would require `$Mutation(...)`, but ghost value
        // generation supplies bare typed values. Ghost state is model-only
        // and shouldn't carry runtime reference semantics anyway.
        if matches!(&ty, Type::Reference(..)) {
            self.parent
                .env
                .error(loc, "ghost field type cannot be a reference");
            return;
        }
        // A ghost field whose type transitively references its own enclosing
        // struct produces a non-well-founded Boogie datatype (the only
        // constructor requires another value of the same type). Reject it
        // up front — the recursive-type check that runs over runtime fields
        // doesn't see ghost fields.
        let self_qid = entry.module_id.qualified(entry.struct_id);
        if self.type_contains_struct(&ty, self_qid, &mut BTreeSet::new()) {
            self.parent.env.error(
                loc,
                &format!(
                    "ghost field type cannot reference its enclosing struct `{}`, \
                     directly or transitively",
                    struct_name.display(self.parent.env)
                ),
            );
            return;
        }
        let field_sym = self.symbol_pool().make(&name.value);
        // Collisions with declared (runtime) fields are checked when the
        // struct definition is analyzed (`def_ana_struct`), where the field
        // layout is known; only ghost-vs-ghost duplicates are checked here.
        let duplicate_ghost = self
            .parent
            .struct_table
            .get(&struct_name)
            .expect("struct entry")
            .ghost_fields
            .contains_key(&field_sym);
        if duplicate_ghost {
            self.parent.env.error(
                loc,
                &format!(
                    "duplicate declaration of field `{}` in struct `{}`",
                    name.value,
                    struct_name.display(self.parent.env)
                ),
            );
            return;
        }
        let ghost_fields = &mut self
            .parent
            .struct_table
            .get_mut(&struct_name)
            .expect("struct entry")
            .ghost_fields;
        let offset = ghost_fields.len();
        ghost_fields.insert(field_sym, FieldData {
            name: field_sym,
            loc: loc.clone(),
            offset,
            variant: None,
            ty,
            is_ghost: true,
            init: None,
        });
        // Stash the raw initializer expression until the struct's runtime
        // field layout is known; `def_ana_struct` translates and installs it
        // on the FieldData.
        if let Some(init_exp) = init {
            self.parent
                .struct_table
                .get_mut(&struct_name)
                .expect("struct entry")
                .pending_ghost_inits
                .insert(field_sym, init_exp.clone());
        }
    }

    /// Translates any pending ghost-field initializer expressions (`ghost f: T = expr;`)
    /// on the given struct into `Exp`s and installs them on the corresponding
    /// ghost `FieldData::init`. Called from `def_ana_struct` once the struct's
    /// runtime layout is known.
    ///
    /// Scope for the initializer:
    /// * Type parameters of the enclosing struct.
    /// * For singleton structs, each runtime field is bare-bindable (bound as a
    ///   `LocalVar` of the field's type). Pack sites substitute the pack
    ///   argument in for each `LocalVar`.
    /// * For enums, only type parameters are in scope: ghost fields are
    ///   variant-agnostic, so the initializer cannot reference variant fields.
    fn translate_pending_ghost_inits(&mut self, struct_name: &QualifiedSymbol) {
        let entry = self
            .parent
            .struct_table
            .get(struct_name)
            .expect("struct entry")
            .clone();
        if entry.pending_ghost_inits.is_empty() {
            return;
        }
        for (field_sym, init_ea) in entry.pending_ghost_inits.iter() {
            let ghost_ty = match entry.ghost_fields.get(field_sym) {
                Some(fd) => fd.ty.clone(),
                None => continue,
            };
            let mut et = ExpTranslator::new(self);
            for (pos, TypeParameter(tp_name, tp_kind, tp_loc)) in
                entry.type_params.iter().enumerate()
            {
                et.define_type_param(
                    tp_loc,
                    *tp_name,
                    Type::new_param(pos),
                    tp_kind.clone(),
                    false, /*report_errors*/
                );
            }
            et.enter_scope();
            if let StructLayout::Singleton(field_map, _) = &entry.layout {
                for (fname, fdata) in field_map {
                    et.define_local(&fdata.loc, *fname, fdata.ty.clone(), None, None);
                }
            }
            let init_exp = et.translate_exp(init_ea, &ghost_ty).into_exp();
            let init_exp = et.post_process_spec_exp(init_exp);
            et.finalize_types(true);
            if exp_contains_bitwise_op(&init_exp) {
                self.parent.env.error(
                    &self.parent.env.get_node_loc(init_exp.node_id()),
                    "bitvector expressions (|, &, ^, int2bv) cannot appear in a \
                     ghost field initializer (ghost integer fields are modeled \
                     as mathematical integers)",
                );
                continue;
            }
            if !self.parent.env.has_errors() {
                self.parent
                    .struct_table
                    .get_mut(struct_name)
                    .expect("struct entry")
                    .ghost_fields
                    .get_mut(field_sym)
                    .expect("ghost field")
                    .init = Some(init_exp);
            }
        }
        // Drain pending; translated (or errored-out) initializers stay on the
        // FieldData.
        self.parent
            .struct_table
            .get_mut(struct_name)
            .expect("struct entry")
            .pending_ghost_inits
            .clear();
    }

    /// Backend-synthesized iterator-validity slots. Binding a validity
    /// predicate role (`map_spec_iter_valid`, `map_spec_leaf_iter_valid`, or
    /// `map_spec_iter_preserved`) gives the intrinsic map — and, for the
    /// per-iterator predicates, the predicate's iterator enum — a hidden
    /// ghost field named `$validity`. The name is not spellable in Move
    /// source, so no user spec can read, write, initialize, or constrain the
    /// slot; the ghost machinery (carrier representation, fresh-at-pack,
    /// havoc on structural mutation, equality exclusion) carries it, and the
    /// role templates define the predicates over it.
    fn synthesize_validity_slots(&mut self) {
        use crate::pragmas::{
            INTRINSIC_FUN_MAP_SPEC_ITER_PRESERVED, INTRINSIC_FUN_MAP_SPEC_ITER_VALID,
            INTRINSIC_FUN_MAP_SPEC_LEAF_ITER_VALID,
        };
        let hidden = self.symbol_pool().make("$validity");
        let mut to_stamp: Vec<QualifiedSymbol> = vec![];
        let mut bad_roles: Vec<(&'static str, Loc)> = vec![];
        for decl in &self.parent.intrinsics {
            if decl.get_move_type().module_id != self.module_id {
                continue;
            }
            let mut any = false;
            for role in [
                INTRINSIC_FUN_MAP_SPEC_ITER_VALID,
                INTRINSIC_FUN_MAP_SPEC_LEAF_ITER_VALID,
            ] {
                let Some(sf_qid) = decl.lookup_spec_fun(self.parent.env, role) else {
                    continue;
                };
                any = true;
                // The iterator enum is the predicate's first parameter; it
                // must live in this module so its slot can be synthesized
                // here. Full signature validation happens at mono analysis.
                let (iter_qsym, sf_loc) = if sf_qid.module_id == self.module_id {
                    let sf = &self.spec_funs[sf_qid.id.as_usize()];
                    let qsym = match sf.params.first() {
                        Some(Parameter(_, Type::Struct(mid, sid, _), _))
                            if *mid == self.module_id =>
                        {
                            Some(QualifiedSymbol {
                                module_name: self.module_name.clone(),
                                symbol: sid.symbol(),
                            })
                        },
                        _ => None,
                    };
                    (qsym, sf.loc.clone())
                } else {
                    let sf_loc = self
                        .parent
                        .env
                        .get_module(sf_qid.module_id)
                        .get_spec_fun(sf_qid.id)
                        .loc
                        .clone();
                    (None, sf_loc)
                };
                match iter_qsym {
                    Some(qsym) => to_stamp.push(qsym),
                    None => bad_roles.push((role, sf_loc)),
                }
            }
            if decl
                .lookup_spec_fun(self.parent.env, INTRINSIC_FUN_MAP_SPEC_ITER_PRESERVED)
                .is_some()
            {
                any = true;
            }
            if any {
                to_stamp.push(QualifiedSymbol {
                    module_name: self.module_name.clone(),
                    symbol: decl.get_move_type().id.symbol(),
                });
            }
        }
        for (role, loc) in bad_roles {
            self.parent.env.error(
                &loc,
                &format!(
                    "the first parameter of a `{}` binding must be an iterator \
                     type declared in the same module as the map",
                    role
                ),
            );
        }
        for qsym in to_stamp {
            let Some(entry) = self.parent.struct_table.get_mut(&qsym) else {
                continue;
            };
            if entry.ghost_fields.contains_key(&hidden) {
                continue;
            }
            let offset = entry.ghost_fields.len();
            entry.ghost_fields.insert(hidden, FieldData {
                name: hidden,
                loc: entry.loc.clone(),
                offset,
                variant: None,
                ty: Type::Primitive(PrimitiveType::Num),
                is_ghost: true,
                init: None,
            });
        }
    }

    /// Post-definition-analysis check of all ghost field types in this
    /// module for recursion through runtime fields. Rejecting ghosts whose
    /// type reaches back to the enclosing struct keeps the generated Boogie
    /// datatypes well-founded.
    fn check_ghost_field_recursion(&mut self) {
        let ghost_decls: Vec<(QualifiedSymbol, Symbol, Loc, Type)> = self
            .parent
            .struct_table
            .iter()
            .filter(|(_, entry)| entry.module_id == self.module_id)
            .flat_map(|(qsym, entry)| {
                entry
                    .ghost_fields
                    .values()
                    .map(|f| (qsym.clone(), f.name, f.loc.clone(), f.ty.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        for (struct_name, field_sym, loc, ty) in ghost_decls {
            let entry = self.parent.struct_table.get(&struct_name).expect("entry");
            let self_qid = entry.module_id.qualified(entry.struct_id);
            if self.type_contains_struct(&ty, self_qid, &mut BTreeSet::new()) {
                self.parent.env.error(
                    &loc,
                    &format!(
                        "ghost field type cannot reference its enclosing struct `{}`, \
                         directly or transitively",
                        struct_name.display(self.parent.env)
                    ),
                );
                self.parent
                    .struct_table
                    .get_mut(&struct_name)
                    .expect("entry")
                    .ghost_fields
                    .remove(&field_sym);
            }
        }
    }

    /// Whether `ty` transitively references the struct identified by `needle`.
    /// Used by ghost-field declaration analysis to reject self-referential
    /// ghost types (which would generate a non-well-founded Boogie datatype).
    ///
    /// Runs during declaration analysis, when structs in the current module
    /// may not yet be visible via `GlobalEnv::get_struct`. For same-module
    /// struct references, walks the builder's `struct_table` instead; for
    /// cross-module references, uses the global env.
    fn type_contains_struct(
        &self,
        ty: &Type,
        needle: crate::model::QualifiedId<StructId>,
        visited: &mut BTreeSet<(crate::model::QualifiedId<StructId>, Vec<Type>)>,
    ) -> bool {
        match ty {
            Type::Struct(mid, sid, inst) => {
                let qid = mid.qualified(*sid);
                if qid == needle {
                    return true;
                }
                // Key the visited set on the full instantiation: `Wrap<u64>`
                // must not shield a later `Wrap<S>` whose argument reaches
                // the needle. Struct declarations are acyclic (up to the
                // ghost edges being checked), so the set of instantiations
                // encountered is finite.
                if !visited.insert((qid, inst.clone())) {
                    return false;
                }
                // Same-module structs may not be in GlobalEnv yet during
                // declaration analysis; look them up in the builder table
                // via the reverse index.
                if *mid == self.module_id {
                    let sym = self
                        .parent
                        .reverse_struct_table
                        .get(&(*mid, *sid))
                        .expect("same-module struct in builder table");
                    let entry = self
                        .parent
                        .struct_table
                        .get(sym)
                        .expect("same-module struct entry");
                    let mut hit = false;
                    let mut check_fields = |fields: &BTreeMap<Symbol, FieldData>| {
                        for f in fields.values() {
                            if self.type_contains_struct(&f.ty.instantiate(inst), needle, visited) {
                                hit = true;
                            }
                        }
                    };
                    match &entry.layout {
                        StructLayout::Singleton(field_map, _) => check_fields(field_map),
                        StructLayout::Variants(variants) => {
                            for v in variants {
                                check_fields(&v.fields);
                            }
                        },
                        StructLayout::None => {},
                    }
                    // Ghost fields are constructor arguments of the Boogie
                    // datatype too, so a cycle through another struct's ghost
                    // is just as non-well-founded as one through a runtime
                    // field.
                    check_fields(&entry.ghost_fields);
                    return hit;
                }
                let s = self.parent.env.get_struct(qid);
                let mut hit = false;
                if s.has_variants() {
                    for variant in s.get_variants() {
                        for f in s.get_fields_of_variant(variant) {
                            if self.type_contains_struct(
                                &f.get_type().instantiate(inst),
                                needle,
                                visited,
                            ) {
                                hit = true;
                            }
                        }
                    }
                } else {
                    for f in s.get_fields() {
                        if self.type_contains_struct(
                            &f.get_type().instantiate(inst),
                            needle,
                            visited,
                        ) {
                            hit = true;
                        }
                    }
                }
                for f in s.get_ghost_fields() {
                    if self.type_contains_struct(&f.get_type().instantiate(inst), needle, visited) {
                        hit = true;
                    }
                }
                hit
            },
            Type::Vector(inner) | Type::Reference(_, inner) => {
                self.type_contains_struct(inner, needle, visited)
            },
            Type::Tuple(tys) => tys
                .iter()
                .any(|t| self.type_contains_struct(t, needle, visited)),
            _ => false,
        }
    }
}

/// ## Global Variable Definition Analysis

impl ModuleBuilder<'_, '_> {
    /// Definition analysis for a specification variable function.
    fn def_ana_global_var(&mut self, loc: &Loc, name: &Name, init: Option<&EA::Exp>) {
        if let Some(exp) = init {
            // Type check and translate the initialization expression.
            let sym = self.qualified_by_module_from_name(name);
            let entry = &self
                .parent
                .spec_var_table
                .get(&sym)
                .expect("spec var defined")
                .clone();
            let mut et = ExpTranslator::new(self);
            et.define_type_params(loc, &entry.type_params, false);
            let translated = et.translate_exp(exp, &entry.type_).into_exp();
            let translated = et.post_process_spec_exp(translated);
            et.finalize_types(true);
            // Store the translated init expression into the declaration.
            let decl = self
                .spec_vars
                .iter_mut()
                .find(|d| d.name == sym.symbol)
                .expect("spec var defined");
            decl.init = Some(translated)
        }
    }

    fn def_ana_global_var_update(
        &mut self,
        loc: &Loc,
        context: &SpecBlockContext,
        lhs: &EA::Exp,
        rhs: &EA::Exp,
    ) {
        // Type check and translate lhs and rhs. They must have the same type.
        let mut et = self.exp_translator_for_context(loc, context, &ConditionKind::Requires);
        let (expected_ty, translated_lhs) = et.translate_exp_free(lhs);
        let translated_rhs = et.translate_exp(rhs, &expected_ty).into_exp();
        let translated_lhs = et.post_process_spec_exp(translated_lhs.into_exp());
        let translated_rhs = et.post_process_spec_exp(translated_rhs);
        et.finalize_types(true);
        if translated_lhs
            .extract_ghost_mem_access(self.parent.env)
            .is_some()
        {
            // Add as a condition to the context.
            self.add_conditions_to_context(
                context,
                loc,
                vec![Condition {
                    loc: loc.clone(),
                    kind: ConditionKind::Update,
                    properties: Default::default(),
                    exp: translated_rhs,
                    additional_exps: vec![translated_lhs],
                }],
                PropertyBag::default(),
                "",
            );
        } else if let Some((base, is_ghost_field)) =
            self.extract_ghost_field_update_target(&translated_lhs)
        {
            if !is_ghost_field {
                self.parent.error(
                    &self.parent.env.get_node_loc(translated_lhs.node_id()),
                    "target of `update` restricted to specification variables and ghost fields",
                );
                return;
            }
            // Local variables of inline spec blocks appear as `LocalVar` here
            // and are remapped to `Temporary` when the spec is attached to
            // the code.
            if !matches!(
                base.as_ref(),
                ExpData::Temporary(..) | ExpData::LocalVar(..)
            ) {
                self.parent.error(
                    &self.parent.env.get_node_loc(translated_lhs.node_id()),
                    "ghost field update target must be a local variable or parameter",
                );
                return;
            }
            // Immutable references are eliminated before spec instrumentation:
            // the write would land on an owned prover copy, but the callee's
            // postcondition over the immutable reference is still assumed —
            // letting a caller certify false assertions about unchanged
            // runtime state. Only owned values and mutable references have
            // observable ghost mutations.
            let base_ty = self.parent.env.get_node_type(base.node_id());
            if matches!(
                base_ty,
                crate::ty::Type::Reference(crate::ty::ReferenceKind::Immutable, _)
            ) {
                self.parent.error(
                    &self.parent.env.get_node_loc(translated_lhs.node_id()),
                    "ghost field update target cannot be behind an immutable reference; \
                     use an owned value or a mutable reference",
                );
                return;
            }
            // Read-only-ness of intrinsic-map ghosts is checked in spec
            // instrumentation, where the intrinsics annotation is complete
            // even for same-module declarations.
            // Bitwise operators on the RHS produce bitvector-typed Boogie
            // expressions, but ghost fields are declared as unbounded integer
            // in Boogie (they are model-only and don't participate in
            // number-operation analysis). Emitting the update would yield an
            // ill-typed Boogie program, so reject at model build time.
            if exp_contains_bitwise_op(&translated_rhs) {
                self.parent.error(
                    &self.parent.env.get_node_loc(translated_rhs.node_id()),
                    "bitvector expressions (|, &, ^, int2bv) cannot appear in a \
                     ghost field update expression (ghost integer fields are \
                     modeled as mathematical integers)",
                );
                return;
            }
            self.add_conditions_to_context(
                context,
                loc,
                vec![Condition {
                    loc: loc.clone(),
                    kind: ConditionKind::Update,
                    properties: Default::default(),
                    exp: translated_rhs,
                    additional_exps: vec![translated_lhs],
                }],
                PropertyBag::default(),
                "",
            );
        } else {
            self.parent.error(
                &self.parent.env.get_node_loc(translated_lhs.node_id()),
                "target of `update` restricted to specification variables and ghost fields",
            )
        }
    }

    /// If the expression is a field selection `base.f`, returns the base
    /// expression and whether `f` is a ghost field of the base's struct.
    /// Consults the builder tables since the struct's module may still be
    /// under construction.
    fn extract_ghost_field_update_target(&self, lhs: &ExpData) -> Option<(Exp, bool)> {
        if let ExpData::Call(_, Operation::Select(mid, sid, fid), args) = lhs {
            let is_ghost = self
                .parent
                .reverse_struct_table
                .get(&(*mid, *sid))
                .and_then(|qsym| self.parent.struct_table.get(qsym))
                .is_some_and(|entry| entry.ghost_fields.contains_key(&fid.symbol()));
            Some((args[0].clone(), is_ghost))
        } else {
            None
        }
    }
}

/// ## Schema Definition Analysis

impl<'env, 'translator> ModuleBuilder<'env, 'translator> {
    /// Definition analysis for a schema. This proceeds in two steps: first we ensure recursively
    /// that all included schemas are analyzed, checking for cycles. Then we actually analyze this
    /// schema's content.
    fn def_ana_schema(
        &mut self,
        schema_defs: &BTreeMap<QualifiedSymbol, &EA::SpecBlock>,
        visited: &mut BTreeSet<QualifiedSymbol>,
        visiting: &mut Vec<QualifiedSymbol>,
        name: QualifiedSymbol,
        block: &EA::SpecBlock,
    ) {
        if !visited.insert(name.clone()) {
            // Already analyzed.
            return;
        }
        visiting.push(name.clone());

        // First recursively visit all schema includes and ensure they are analyzed.
        for included_name in
            self.iter_schema_includes(&block.value.members)
                .flat_map(|(_, _, exp)| {
                    let mut res = vec![];
                    extract_schema_access(exp, &mut res);
                    res
                })
        {
            let included_loc = self.parent.env.to_loc(&included_name.loc);
            let included_name = self.module_access_to_qualified(included_name);
            if included_name.module_name == self.module_name {
                // A schema in the module we are currently analyzing. We need to check
                // for cycles before recursively analyzing it.
                if visiting.contains(&included_name) {
                    self.parent.error(
                        &included_loc,
                        &format!(
                            "cyclic schema dependency: {} -> {}",
                            visiting
                                .iter()
                                .map(|name| format!("{}", name.display_simple(self.parent.env)))
                                .join(" -> "),
                            included_name.display_simple(self.parent.env)
                        ),
                    )
                } else if let Some(included_block) = schema_defs.get(&included_name) {
                    // Recursively analyze it, if its defined. If not, we report an undeclared
                    // error in 2nd phase.
                    self.def_ana_schema(
                        schema_defs,
                        visited,
                        visiting,
                        included_name,
                        included_block,
                    );
                }
            }
        }

        // Now actually analyze this schema.
        self.def_ana_schema_content(name, block);

        // Remove from visiting list
        visiting.pop();
    }

    /// Analysis of schema after it is ensured that all included schemas are fully analyzed.
    fn def_ana_schema_content(&mut self, name: QualifiedSymbol, block: &EA::SpecBlock) {
        let entry = self
            .parent
            .spec_schema_table
            .get(&name)
            .expect("schema defined");
        let type_params = entry.type_params.clone();
        let mut all_vars: BTreeMap<Symbol, LocalVarEntry> = entry
            .vars
            .iter()
            .map(|Parameter(n, ty, loc)| {
                (*n, LocalVarEntry {
                    loc: loc.clone(),
                    type_: ty.clone(),
                    operation: None,
                    temp_index: None,
                })
            })
            .collect();
        let mut included_spec = Spec::default();

        // Store back all_vars computed so far (which does not include those coming from
        // included schemas). This is needed so we can analyze lets.
        {
            let entry = self
                .parent
                .spec_schema_table
                .get_mut(&name)
                .expect("schema defined");
            entry.all_vars = all_vars.clone();
        }

        // Process all lets. We need to do this before includes so we have them available
        // in schema arguments of includes. This unfortunately means we can't refer in
        // lets to variables included from schemas, but this seems to be a rare use case.
        assert!(self.spec_block_lets.is_empty());
        assert!(self.spec_block_state_labels.is_empty());
        for member in &block.value.members {
            let member_loc = self.parent.to_loc(&member.loc);
            if let EA::SpecBlockMember_::Let {
                name: let_name,
                post_state,
                def,
            } = &member.value
            {
                let context = SpecBlockContext::Schema(name.clone());
                self.def_ana_let(&context, &member_loc, *post_state, let_name, def);
            }
        }

        // Process all schema includes. We need to do this before we type check expressions to have
        // all variables from includes in the environment.
        for (_, included_props, included_exp) in self.iter_schema_includes(&block.value.members) {
            let included_props = self.translate_properties(included_props, &|_, _, _| None);
            self.def_ana_schema_exp(
                &type_params,
                &mut all_vars,
                &mut included_spec,
                true,
                &included_props,
                included_exp,
            );
        }
        // Store the results back to the schema entry.
        {
            let entry = self
                .parent
                .spec_schema_table
                .get_mut(&name)
                .expect("schema defined");
            entry.all_vars = all_vars;
            entry.included_spec = included_spec;
        }

        // Now process all conditions and invariants.
        for member in &block.value.members {
            let member_loc = self.parent.to_loc(&member.loc);
            match &member.value {
                EA::SpecBlockMember_::Variable {
                    is_global: false, ..
                } => { /* handled during decl analysis */ },
                EA::SpecBlockMember_::Include { .. } => { /* handled above */ },
                EA::SpecBlockMember_::Let { .. } => { /* handled above */ },
                EA::SpecBlockMember_::Condition {
                    kind,
                    properties,
                    exp,
                    additional_exps,
                } => {
                    let context = SpecBlockContext::Schema(name.clone());
                    if let Some(kind) = self.convert_condition_kind(kind, &context) {
                        let properties = self.translate_properties(properties, &|_, _, prop| {
                            if !is_property_valid_for_condition(&kind, prop) {
                                Some((member_loc.clone(), vec![]))
                            } else {
                                None
                            }
                        });
                        self.def_ana_condition(
                            &member_loc,
                            &context,
                            kind,
                            properties,
                            exp,
                            additional_exps,
                        );
                    }
                },
                EA::SpecBlockMember_::Modifies { targets } => {
                    let context = SpecBlockContext::Schema(name.clone());
                    self.def_ana_modifies(&member_loc, &context, targets);
                },
                EA::SpecBlockMember_::Reads { types } => {
                    let context = SpecBlockContext::Schema(name.clone());
                    self.def_ana_reads(&member_loc, &context, types);
                },
                _ => {
                    self.parent.error(&member_loc, "item not allowed in schema");
                },
            };
        }
        self.spec_block_lets.clear();
        self.spec_block_state_labels.clear();
    }

    /// Extracts all schema inclusions from a list of spec block members.
    fn iter_schema_includes<'a>(
        &self,
        members: &'a [EA::SpecBlockMember],
    ) -> impl Iterator<Item = (&'a MoveIrLoc, &'a Vec<EA::PragmaProperty>, &'a EA::Exp)> + use<'a>
    {
        members.iter().filter_map(|m| {
            if let EA::SpecBlockMember_::Include { properties, exp } = &m.value {
                Some((&m.loc, properties, exp))
            } else {
                None
            }
        })
    }

    /// Analyzes a schema expression. Depending on whether `allow_new_vars` is true, this will
    /// add new variables to `vars` and match types of existing ones. All conditions
    /// from the schema are rewritten for the inclusion context and added to the provided spec.
    ///
    /// We accept a very restricted set of Move expressions for schemas:
    ///
    /// - `P ==> SchemaExp`: all conditions in the schema will be prefixed with `P ==> ..`.
    ///   Conditions which are not based on boolean expressions (as VarUpdate et. al) will
    ///   be rejected.
    /// - `if (P) SchemaExp else SchemaExp`: this is treated similar as one include for
    ///   `P ==> SchemaExp` and one for `!P ==> SchemaExp`.
    /// - `SchemaExp1 && SchemaExp2`: this is treated as two includes for the both expressions.
    /// - `SchemaExp1 || SchemaExp2`: this could be treated as
    ///   `exists b: bool :: if (b) SchemaExp1 else SchemaExp2` (but as we do not have the
    ///   existential quantifier yet in the spec language, it is actually not supported..)
    ///
    /// The implementation works via a recursive function which accumulates a path condition
    /// leading to a Move "pack" expression which is interpreted as a schema reference.
    fn def_ana_schema_exp(
        &mut self,
        context_type_params: &[TypeParameter],
        vars: &mut BTreeMap<Symbol, LocalVarEntry>,
        spec: &mut Spec,
        allow_new_vars: bool,
        properties: &PropertyBag,
        exp: &EA::Exp,
    ) {
        self.def_ana_schema_exp_oper(
            context_type_params,
            vars,
            spec,
            allow_new_vars,
            None,
            properties,
            exp,
        )
    }

    /// Analyzes operations in schema expressions. This extends the path condition as needed
    /// and continues recursively.
    fn def_ana_schema_exp_oper(
        &mut self,
        context_type_params: &[TypeParameter],
        vars: &mut BTreeMap<Symbol, LocalVarEntry>,
        spec: &mut Spec,
        allow_new_vars: bool,
        path_cond: Option<Exp>,
        properties: &PropertyBag,
        exp: &EA::Exp,
    ) {
        let loc = self.parent.to_loc(&exp.loc);
        match &exp.value {
            EA::Exp_::BinopExp(
                lhs,
                Spanned {
                    value: PA::BinOp_::Implies,
                    ..
                },
                rhs,
            ) => {
                let mut et = self.exp_translator_for_schema(&loc, context_type_params, vars);
                let lhs_exp = et.translate_exp(lhs, &BOOL_TYPE).into_exp();
                let lhs_exp = et.post_process_spec_exp(lhs_exp);
                et.finalize_types(true);
                let path_cond = Some(self.extend_path_condition(&loc, path_cond, lhs_exp));
                self.def_ana_schema_exp_oper(
                    context_type_params,
                    vars,
                    spec,
                    allow_new_vars,
                    path_cond,
                    properties,
                    rhs,
                );
            },
            EA::Exp_::BinopExp(
                lhs,
                Spanned {
                    value: PA::BinOp_::And,
                    ..
                },
                rhs,
            ) => {
                self.def_ana_schema_exp_oper(
                    context_type_params,
                    vars,
                    spec,
                    allow_new_vars,
                    path_cond.clone(),
                    properties,
                    lhs,
                );
                self.def_ana_schema_exp_oper(
                    context_type_params,
                    vars,
                    spec,
                    allow_new_vars,
                    path_cond,
                    properties,
                    rhs,
                );
            },
            EA::Exp_::IfElse(c, t, e) => {
                let mut et = self.exp_translator_for_schema(&loc, context_type_params, vars);
                let c_exp = et.translate_exp(c, &BOOL_TYPE).into_exp();
                let c_exp = et.post_process_spec_exp(c_exp);
                et.finalize_types(true);
                let t_path_cond =
                    Some(self.extend_path_condition(&loc, path_cond.clone(), c_exp.clone()));
                self.def_ana_schema_exp_oper(
                    context_type_params,
                    vars,
                    spec,
                    allow_new_vars,
                    t_path_cond,
                    properties,
                    t,
                );
                let node_id = self.parent.env.new_node(loc.clone(), BOOL_TYPE.clone());
                let not_c_exp = ExpData::Call(node_id, Operation::Not, vec![c_exp]).into_exp();
                let e_path_cond = Some(self.extend_path_condition(&loc, path_cond, not_c_exp));
                self.def_ana_schema_exp_oper(
                    context_type_params,
                    vars,
                    spec,
                    allow_new_vars,
                    e_path_cond,
                    properties,
                    e,
                );
            },
            EA::Exp_::Name(maccess, type_args_opt) => self.def_ana_schema_exp_leaf(
                context_type_params,
                vars,
                spec,
                allow_new_vars,
                path_cond,
                properties,
                &loc,
                maccess,
                type_args_opt,
                None,
            ),
            EA::Exp_::Pack(maccess, type_args_opt, fields) => self.def_ana_schema_exp_leaf(
                context_type_params,
                vars,
                spec,
                allow_new_vars,
                path_cond,
                properties,
                &loc,
                maccess,
                type_args_opt,
                Some(fields),
            ),
            _ => self
                .parent
                .error(&loc, "expression construct not supported for schemas"),
        }
    }

    /// Analyzes a schema leaf expression.
    fn def_ana_schema_exp_leaf(
        &mut self,
        context_type_params: &[TypeParameter],
        vars: &mut BTreeMap<Symbol, LocalVarEntry>,
        spec: &mut Spec,
        allow_new_vars: bool,
        path_cond: Option<Exp>,
        schema_properties: &PropertyBag,
        loc: &Loc,
        maccess: &EA::ModuleAccess,
        type_args_opt: &Option<Vec<EA::Type>>,
        args_opt: Option<&EA::Fields<EA::Exp>>,
    ) {
        let schema_name = self.module_access_to_qualified(maccess);

        // Remove schema from unused table since it is used in an expression
        self.parent.unused_schema_set.remove(&schema_name);

        // We need to temporarily detach the schema entry from the parent table because of
        // borrowing problems, as we need to traverse it while at the same time mutate self.
        let schema_entry = if let Some(e) = self.parent.spec_schema_table.remove(&schema_name) {
            e
        } else {
            self.parent.error(
                loc,
                &format!(
                    "schema `{}` undeclared",
                    schema_name.display(self.parent.env)
                ),
            );
            return;
        };

        // Translate type arguments
        let mut et = self.exp_translator_for_schema(loc, context_type_params, vars);
        let type_arguments = &et.translate_types_opt(type_args_opt);
        if schema_entry.type_params.len() != type_arguments.len() {
            self.parent.error(
                loc,
                &format!(
                    "wrong number of type arguments (expected {}, got {})",
                    schema_entry.type_params.len(),
                    type_arguments.len()
                ),
            );
            // Don't forget to put schema back.
            self.parent
                .spec_schema_table
                .insert(schema_name, schema_entry);
            return;
        }

        // Translate schema arguments.
        let mut argument_map: BTreeMap<Symbol, Exp> = args_opt
            .map(|args| {
                args.iter()
                    .map(|(var_loc, schema_var_, (_, exp))| {
                        let pool = et.symbol_pool();
                        let schema_sym = pool.make(schema_var_);
                        let schema_type = if let Some(LocalVarEntry { type_, .. }) =
                            schema_entry.all_vars.get(&schema_sym)
                        {
                            type_.instantiate(type_arguments)
                        } else {
                            et.error(
                                &et.to_loc(&var_loc),
                                &format!("`{}` not declared in schema", schema_sym.display(pool)),
                            );
                            Type::Error
                        };
                        // Check the expression in the argument list.
                        // Note we currently only use the vars defined so far in this context. Variables
                        // which are introduced by schemas after the inclusion of this one are not in scope.
                        let exp = et.translate_exp(exp, &schema_type).into_exp();
                        // Resolve placeholders such as receiver calls, as for conditions.
                        let exp = et.post_process_spec_exp(exp);
                        et.finalize_types(true);
                        (schema_sym, exp)
                    })
                    .collect()
            })
            .unwrap_or_default();

        // Go over all variables in the schema which are not in the argument map and either match
        // them against existing one or declare new, if allowed.
        for (name, LocalVarEntry { type_, .. }) in &schema_entry.all_vars {
            if argument_map.contains_key(name) {
                continue;
            }
            let ty = type_.instantiate(type_arguments);
            let pool = et.symbol_pool();
            if let Some(entry) = vars.get(name) {
                // Name already exists in inclusion context, check its type.
                et.check_type(
                    loc,
                    &ty,
                    &entry.type_,
                    &ErrorMessageContext::SchemaInclusion(*name),
                );
                // Put into argument map.
                let node_id = et.new_node_id_with_type_loc(&entry.type_, loc);
                let exp = if let Some(oper) = &entry.operation {
                    ExpData::Call(node_id, oper.clone(), vec![])
                } else if let Some(index) = &entry.temp_index {
                    ExpData::Temporary(node_id, *index)
                } else {
                    ExpData::LocalVar(node_id, *name)
                };
                argument_map.insert(*name, exp.into_exp());
            } else if allow_new_vars {
                // Name does not yet exists in inclusion context, but is allowed to be introduced.
                // This happens if we include a schema in another schema.
                vars.insert(*name, LocalVarEntry {
                    loc: loc.clone(),
                    type_: ty.clone(),
                    operation: None,
                    temp_index: None,
                });
            } else {
                et.error(
                    loc,
                    &format!(
                        "`{}` cannot be matched to an existing name in inclusion context",
                        name.display(pool)
                    ),
                );
            }
        }
        // Done with expression build; ensure all types are inferred correctly.
        et.finalize_types(true);
        // A function parameter in an argument is a temporary, which has no name in the
        // expression. Its name still matters for capture: a backend may print it by name.
        let temp_names: BTreeMap<TempIndex, Symbol> = et
            .extract_var_map()
            .into_iter()
            .filter_map(|(name, entry)| entry.temp_index.map(|idx| (idx, name)))
            .collect();

        // Go over all conditions in the schema, rewrite them, and add to the inclusion conditions.
        for Condition {
            loc,
            kind,
            properties,
            exp,
            additional_exps,
        } in schema_entry
            .spec
            .conditions
            .iter()
            .chain(schema_entry.included_spec.conditions.iter())
        {
            let mut replacer = |_, target: RewriteTarget| {
                if let RewriteTarget::LocalVar(sym) = target {
                    argument_map.get(&sym).cloned()
                } else {
                    None
                }
            };
            let mut exps = vec![exp.to_owned()];
            exps.extend(additional_exps.iter().cloned());
            let mut exps =
                rename_capturing_binders(self.parent.env, &argument_map, &temp_names, exps);
            let mut rewriter =
                ExpRewriter::new(self.parent.env, &mut replacer).set_type_args(type_arguments);
            let mut additional_exps = rewriter.rewrite_vec(&exps.split_off(1));
            let mut exp = rewriter.rewrite_exp(exps.pop().expect("condition expression"));
            if let Some(cond) = &path_cond {
                // There is a path condition to be added.
                if kind == &ConditionKind::Emits {
                    let cond_exp = if additional_exps.len() < 2 {
                        cond.clone()
                    } else {
                        self.make_path_expr(
                            Operation::And,
                            cond.node_id(),
                            cond.clone(),
                            additional_exps.pop().unwrap(),
                        )
                    };
                    additional_exps.push(cond_exp);
                } else if matches!(kind, ConditionKind::LetPre(..) | ConditionKind::LetPost(..)) {
                    // Ignore path condition for lets.
                } else {
                    // In case of AbortsIf, the path condition is combined with the predicate using
                    // &&, otherwise ==>.
                    exp = self.make_path_expr(
                        if kind == &ConditionKind::AbortsIf {
                            Operation::And
                        } else {
                            Operation::Implies
                        },
                        cond.node_id(),
                        cond.clone(),
                        exp,
                    );
                }
            }
            let mut effective_properties = schema_properties.clone();
            effective_properties.extend(properties.clone());
            spec.conditions.push(Condition {
                loc: loc.clone(),
                kind: kind.clone(),
                properties: effective_properties,
                exp,
                additional_exps,
            });

            // If a formal argument is bound to an expression that contains a name
            // that conflicts with variables defined in the condition, return an error
            for bound_expr in argument_map.values() {
                let mut labels = Vec::new();
                for loc_sym in bound_expr.bound_local_vars_with_node_id().keys() {
                    match kind {
                        ConditionKind::LetPost(name, loc) | ConditionKind::LetPre(name, loc) => {
                            if name == loc_sym {
                                labels.push((
                                    loc.clone(),
                                    format!(
                                        "...variable {} defined here",
                                        name.display(self.symbol_pool())
                                    )
                                    .to_owned(),
                                ))
                            }
                        },
                        _ => {},
                    }
                }
                if !labels.is_empty() {
                    let exp_loc = self.parent.env.get_node_loc(bound_expr.node_id());
                    self.parent.env.error_with_labels(
                        &exp_loc,
                        &format!(
                            "A specification variable in the schema {} conflicts with...",
                            schema_name.display(self.parent.env)
                        ),
                        labels,
                    );
                }
            }

            match kind {
                ConditionKind::LetPost(name, _) | ConditionKind::LetPre(name, _) => {
                    // If a let name is introduced by this condition, remove it from argument_map
                    // as it shadows schema arguments.
                    argument_map.remove(name);
                },
                _ => {},
            }
        }

        // Transfer frame_spec from schema (and included schemas) to the target spec.
        for source_spec in [&schema_entry.spec, &schema_entry.included_spec] {
            if let Some(frame) = &source_spec.frame_spec {
                let mut replacer = |_, target: RewriteTarget| {
                    if let RewriteTarget::LocalVar(sym) = target {
                        argument_map.get(&sym).cloned()
                    } else {
                        None
                    }
                };
                let targets = rename_capturing_binders(
                    self.parent.env,
                    &argument_map,
                    &temp_names,
                    frame.modifies_targets.clone(),
                );
                let mut rewriter =
                    ExpRewriter::new(self.parent.env, &mut replacer).set_type_args(type_arguments);
                let rewritten_targets: Vec<Exp> = rewriter.rewrite_vec(&targets);
                let target_frame = spec.frame_spec.get_or_insert_with(FrameSpec::default);
                target_frame.modifies_targets.extend(rewritten_targets);
                target_frame
                    .reads_targets
                    .extend(frame.reads_targets.iter().cloned());
            }
        }

        // Put schema entry back.
        self.parent
            .spec_schema_table
            .insert(schema_name, schema_entry);
    }

    /// Make a path expression.
    fn make_path_expr(&mut self, oper: Operation, node_id: NodeId, cond: Exp, exp: Exp) -> Exp {
        let env = &self.parent.env;
        let path_cond_loc = env.get_node_loc(node_id);
        let new_node_id = env.new_node(path_cond_loc, BOOL_TYPE.clone());
        ExpData::Call(new_node_id, oper, vec![cond, exp]).into_exp()
    }

    /// Creates an expression translator for use in schema expression. This defines the context
    /// type parameters and the variables.
    fn exp_translator_for_schema<'module_translator>(
        &'module_translator mut self,
        loc: &Loc,
        context_type_params: &[TypeParameter],
        vars: &mut BTreeMap<Symbol, LocalVarEntry>,
    ) -> ExpTranslator<'env, 'translator, 'module_translator> {
        let mut et = ExpTranslator::new_with_old(self, true);
        et.define_type_params(loc, context_type_params, false);
        et.enter_scope();
        for (n, entry) in vars.iter() {
            et.define_local(
                &entry.loc,
                *n,
                entry.type_.clone(),
                entry.operation.clone(),
                entry.temp_index,
            );
        }
        et.enter_scope();
        for (n, id) in et
            .parent
            .spec_block_lets
            .iter()
            .map(|(n, (_, id))| (*n, *id))
            .collect_vec()
        {
            let ty = et.parent.parent.env.get_node_type(id);
            let loc = et.parent.parent.env.get_node_loc(id);
            et.define_let_local(&loc, n, ty);
        }
        et
    }

    /// Extends a path condition for schema expression analysis.
    fn extend_path_condition(&mut self, loc: &Loc, path_cond: Option<Exp>, exp: Exp) -> Exp {
        if let Some(cond) = path_cond {
            let node_id = self.parent.env.new_node(loc.clone(), BOOL_TYPE.clone());
            ExpData::Call(node_id, Operation::And, vec![cond, exp]).into_exp()
        } else {
            exp
        }
    }

    /// Analyze schema inclusion in the spec block for a function, struct or module. This
    /// instantiates the schema and adds all conditions and invariants it contains to the context.
    ///
    /// The `alt_context_type_params` allows to use different type parameter names as would
    /// otherwise be inferred from the SchemaBlockContext. This is used for the apply weaving
    /// operator which allows to use different type parameter names than the function declarations
    /// to which it is applied to.
    fn def_ana_schema_inclusion_outside_schema(
        &mut self,
        loc: &Loc,
        context: &SpecBlockContext,
        alt_context_type_params: Option<&[TypeParameter]>,
        context_properties: PropertyBag,
        exp: &EA::Exp,
    ) {
        // Compute the type parameters and variables this spec block uses. We do this by constructing
        // an expression translator and immediately extracting  from it. Depending on whether in
        // function or struct context, we use a condition kind which defines the maximum
        // of available symbols. We need to potentially revise this to only declare variables which
        // have a proper use in a condition/invariant, depending on what is actually included in
        // the block.
        let (mut vars, context_type_params) = match context {
            SpecBlockContext::Function(..) | SpecBlockContext::FunctionCodeV2(..) => {
                let et = self.exp_translator_for_context(loc, context, &ConditionKind::Ensures);
                (et.extract_var_map(), et.get_type_params_with_name())
            },
            SpecBlockContext::Struct(..) => {
                let et =
                    self.exp_translator_for_context(loc, context, &ConditionKind::StructInvariant);
                (et.extract_var_map(), et.get_type_params_with_name())
            },
            SpecBlockContext::Module => (BTreeMap::new(), vec![]),
            SpecBlockContext::Schema { .. } => panic!("unexpected schema context"),
        };
        let mut spec = Spec::default();

        // Analyze the schema inclusion. This will instantiate conditions for
        // this block.
        let context_type_params = context_type_params
            .iter()
            .map(|(n, _, loc)| TypeParameter(*n, TypeParameterKind::default(), loc.clone()))
            .collect::<Vec<_>>();
        self.def_ana_schema_exp(
            if let Some(type_params) = alt_context_type_params {
                type_params
            } else {
                &context_type_params
            },
            &mut vars,
            &mut spec,
            false,
            &PropertyBag::default(),
            exp,
        );

        // Write the conditions to the context item.
        self.add_conditions_to_context(
            context,
            loc,
            spec.conditions,
            context_properties,
            "(included from schema)",
        );
        // Transfer frame_spec (modifies/reads) from the schema to the context.
        if let Some(frame) = spec.frame_spec {
            self.update_spec(context, |target_spec| {
                let target_frame = target_spec
                    .frame_spec
                    .get_or_insert_with(FrameSpec::default);
                target_frame.modifies_targets.extend(frame.modifies_targets);
                target_frame.reads_targets.extend(frame.reads_targets);
            });
        }
    }

    /// Analyzes a schema apply weaving operator.
    fn def_ana_schema_apply(
        &mut self,
        loc: &Loc,
        context: &SpecBlockContext,
        exp: &EA::Exp,
        patterns: &[PA::SpecApplyPattern],
        exclusion_patterns: &[PA::SpecApplyPattern],
    ) {
        if !matches!(context, SpecBlockContext::Module) {
            self.parent.error(
                loc,
                "the `apply` schema weaving operator can only be used inside a `spec module` block",
            );
            return;
        }
        for fun_name in self.parent.fun_table.keys().cloned().collect_vec() {
            // Note we need the vector clone above to avoid borrowing self for the
            // whole loop.
            let entry = self.parent.fun_table.get(&fun_name).unwrap();
            if entry.module_id != self.module_id {
                // Not a function from this module
                continue;
            }
            let is_public = matches!(entry.visibility, Visibility::Public);
            let type_arg_count = entry.type_params.len();
            let is_excluded = exclusion_patterns.iter().any(|p| {
                self.apply_pattern_matches(fun_name.symbol, is_public, type_arg_count, true, p)
            });
            if is_excluded {
                // Explicitly excluded from matching.
                continue;
            }
            if let Some(matched) = patterns.iter().find(|p| {
                self.apply_pattern_matches(fun_name.symbol, is_public, type_arg_count, false, p)
            }) {
                // This is a match, so apply this schema to this function.
                let type_params = {
                    let mut et = ExpTranslator::new(self);
                    let ability_set = EA::AbilitySet::empty();
                    et.analyze_and_add_type_params(
                        matched
                            .value
                            .type_parameters
                            .iter()
                            .map(|(n, _)| (n, &ability_set, false)),
                    );
                    et.get_type_params()
                };
                // Create a property marking this as injected.
                let mut context_properties =
                    self.add_bool_property(PropertyBag::default(), CONDITION_INJECTED_PROP, true);
                context_properties =
                    self.add_bool_property(context_properties, CONDITION_EXPORT_PROP, true);
                self.def_ana_schema_inclusion_outside_schema(
                    loc,
                    &SpecBlockContext::Function(fun_name),
                    Some(&type_params),
                    context_properties,
                    exp,
                );
            }
        }
    }

    /// Returns true if the pattern matches the function of name, type arity, and
    /// visibility.
    ///
    /// The `ignore_type_args` parameter is used for exclusion matches. In exclusion matches we
    /// do not want to include type args because its to easy for a user to get this wrong, so
    /// we match based only on visibility and name pattern. On the other hand, we want a user
    /// in inclusion matches to use a pattern like `*<X>` to match any generic function with
    /// one type argument.
    fn apply_pattern_matches(
        &self,
        name: Symbol,
        is_public: bool,
        type_arg_count: usize,
        ignore_type_args: bool,
        pattern: &PA::SpecApplyPattern,
    ) -> bool {
        if !ignore_type_args && pattern.value.type_parameters.len() != type_arg_count {
            return false;
        }
        if let Some(v) = &pattern.value.visibility {
            match v {
                PA::Visibility::Public(..) => {
                    if !is_public {
                        return false;
                    }
                },
                PA::Visibility::Internal => {
                    if is_public {
                        return false;
                    }
                },
                PA::Visibility::Script(..) => {
                    // TODO: model script visibility properly
                    unimplemented!("Script visibility not supported yet")
                },
                PA::Visibility::Friend(..) => {
                    // TODO: model friend visibility properly
                    unimplemented!("Friend visibility not supported yet")
                },
                PA::Visibility::Package(..) => {
                    // TODO: model package visibility properly
                    unimplemented!("Package visibility not supported yet")
                },
            }
        }
        let rex = Regex::new(&format!(
            "^{}$",
            pattern
                .value
                .name_pattern
                .iter()
                .map(|p| match &p.value {
                    PA::SpecApplyFragment_::Wildcard => ".*".to_string(),
                    PA::SpecApplyFragment_::NamePart(n) => n.value.to_string(),
                })
                .join("")
        ))
        .expect("regex valid");
        rex.is_match(self.symbol_pool().string(name).as_str())
    }
}

/// # Spec Block Infos

impl ModuleBuilder<'_, '_> {
    /// Collect location and target information for all spec blocks. This is used for documentation
    /// generation.
    fn collect_spec_block_infos(&mut self, module_def: &EA::ModuleDefinition) {
        for block in &module_def.specs {
            let block_loc = self.parent.to_loc(&block.loc);
            let member_locs = block
                .value
                .members
                .iter()
                .map(|m| self.parent.to_loc(&m.loc))
                .collect_vec();
            let target = match self.get_spec_block_context(&block.value.target) {
                Some(SpecBlockContext::Module) => SpecBlockTarget::Module(self.module_id),
                Some(SpecBlockContext::Function(qsym)) => {
                    SpecBlockTarget::Function(self.module_id, FunId::new(qsym.symbol))
                },
                Some(SpecBlockContext::FunctionCodeV2(qsym, ..)) => SpecBlockTarget::FunctionCode(
                    self.module_id,
                    FunId::new(qsym.symbol),
                    0, // TODO: investigate what to do with this in v2 compile chain
                ),
                Some(SpecBlockContext::Struct(qsym)) => {
                    SpecBlockTarget::Struct(self.module_id, StructId::new(qsym.symbol))
                },
                Some(SpecBlockContext::Schema(qsym)) => {
                    let entry = self
                        .parent
                        .spec_schema_table
                        .get(&qsym)
                        .expect("schema defined");
                    SpecBlockTarget::Schema(
                        self.module_id,
                        SchemaId::new(qsym.symbol),
                        entry.type_params.clone(),
                    )
                },
                None => {
                    // This has been reported as an error. Choose a dummy target.
                    SpecBlockTarget::Inline
                },
            };
            self.spec_block_infos.push(SpecBlockInfo {
                loc: block_loc,
                member_locs,
                target,
            })
        }
    }
}

/// # Tweak application

/// # Environment Population and finalization

impl ModuleBuilder<'_, '_> {
    fn populate_and_finalize_env(&mut self, loc: Loc, attributes: Vec<Attribute>) {
        let mut struct_data: BTreeMap<StructId, StructData> = Default::default();
        for (name, entry) in &self.parent.struct_table {
            if name.module_name != self.module_name {
                continue;
            }
            // New struct in this module
            let spec = self.struct_specs.remove(&name.symbol).unwrap_or_default();
            // Intrinsic types have no generated Boogie datatype to carry
            // ghost constructor arguments; reject ghosts on them — except
            // intrinsic MAP types, which gain a carrier datatype. This is the
            // earliest point where the intrinsic pragma is reliably known.
            if !entry.ghost_fields.is_empty() {
                let pool = self.parent.env.symbol_pool();
                if spec.properties.contains_key(&pool.make(INTRINSIC_PRAGMA)) {
                    for f in entry.ghost_fields.values() {
                        // Backend-synthesized validity slots carry unspellable
                        // `$`-names and exist precisely for intrinsic maps.
                        if pool.string(f.name).starts_with('$') {
                            continue;
                        }
                        self.parent
                            .env
                            .error(&f.loc, "ghost fields are not supported on intrinsic types");
                    }
                }
            }
            let mut field_data: BTreeMap<FieldId, FieldData> = BTreeMap::new();
            let mut variants: BTreeMap<Symbol, model::StructVariant> = BTreeMap::new();
            let is_enum = match &entry.layout {
                StructLayout::Singleton(fields, _) => {
                    field_data.extend(fields.values().map(|f| (FieldId::new(f.name), f.clone())));
                    false
                },
                StructLayout::Variants(entry_variants) => {
                    for (order, variant) in entry_variants.iter().enumerate() {
                        variants.insert(variant.name, model::StructVariant {
                            loc: variant.loc.clone(),
                            order,
                            attributes: variant.attributes.clone(),
                        });
                        for field in variant.fields.values().sorted_by_key(|f| f.offset).cloned() {
                            let pool = self.parent.env.symbol_pool();
                            let field_id =
                                FieldId::new(pool.make(&FieldId::make_variant_field_id_str(
                                    pool.string(variant.name).as_str(),
                                    pool.string(field.name).as_str(),
                                )));
                            field_data.insert(field_id, field);
                        }
                    }
                    true
                },
                StructLayout::None => false,
            };
            // Collect field access declarations for this struct
            let field_access_of = self
                .struct_field_access_of
                .remove(&name.symbol)
                .unwrap_or_default();
            let data = StructData {
                name: name.symbol,
                loc: entry.loc.clone(),
                def_idx: None,
                attributes: entry.attributes.clone(),
                type_params: entry.type_params.clone(),
                abilities: entry.abilities,
                spec_var_opt: None,
                field_data,
                ghost_field_data: entry
                    .ghost_fields
                    .iter()
                    .map(|(sym, data)| (FieldId::new(*sym), data.clone()))
                    .collect(),
                variants: if is_enum { Some(variants) } else { None },
                spec: RefCell::new(spec),
                field_access_of,
                is_native: entry.is_native,
                visibility: entry.visibility,
                has_package_visibility: self.package_structs.contains(&entry.struct_id),
                is_empty_struct: entry.is_empty_struct,
                users: entry.users.clone(),
            };
            struct_data.insert(StructId::new(name.symbol), data);
            if entry.visibility != Visibility::Private
                && !self
                    .parent
                    .env
                    .language_version()
                    .language_version_for_public_struct()
            {
                self.parent.env.warning(
                        &loc,
                        &format!("structs/enums with visibility modifier are only supported at version {} or later",
                        LANGUAGE_VERSION_FOR_PUBLIC_STRUCT)
                    );
            }
        }
        let mut function_data: BTreeMap<FunId, FunctionData> = Default::default();
        for (name, entry) in &self.parent.fun_table {
            if entry.module_id != self.module_id {
                continue;
            }
            // Skip lemma entries — they were added to fun_table for name resolution
            // during condition analysis but are handled separately below.
            if entry.kind == FunctionKind::Lemma {
                continue;
            }
            // If the function is from a script, its return value must be unit.
            if self.module_name.is_script() && !entry.result_type.is_unit() {
                self.parent.error(
                    &entry.name_loc,
                    "The function entry point to a `script` must have the return type `()`",
                );
            }
            // New function
            let spec = self.fun_specs.remove(&name.symbol).unwrap_or_default();
            let def = self.fun_defs.remove(&name.symbol);
            let called_funs = Some(def.as_ref().map(|e| e.called_funs()).unwrap_or_default());
            let used_funs = Some(def.as_ref().map(|e| e.used_funs()).unwrap_or_default());
            let access_specifiers = self.fun_access_specifiers.remove(&name.symbol);
            let fun_param_access_of = self
                .fun_param_access_of
                .remove(&name.symbol)
                .unwrap_or_default();
            let fun_id = FunId::new(name.symbol);
            let data = FunctionData {
                name: name.symbol,
                loc: FunctionLoc {
                    full: entry.loc.clone(),
                    id_loc: entry.name_loc.clone(),
                    result_type_loc: entry.result_type_loc.clone(),
                },
                def_idx: None,
                handle_idx: None,
                visibility: entry.visibility,
                has_package_visibility: self.package_funs.contains(&fun_id),
                is_native: entry.is_native,
                is_struct_api: false,
                kind: entry.kind,
                attributes: entry.attributes.clone(),
                type_params: entry.type_params.clone(),
                params: entry.params.clone(),
                result_type: entry.result_type.clone(),
                access_specifiers,
                fun_param_access_of,
                spec_used_memory: std::cell::RefCell::new(BTreeSet::new()),
                spec_generic_used_memory: std::cell::RefCell::new(BTreeSet::new()),
                spec_old_memory: std::cell::RefCell::new(BTreeSet::new()),
                spec_generic_old_memory: std::cell::RefCell::new(BTreeSet::new()),
                spec_uses_old: std::cell::Cell::new(false),
                acquired_structs: None,
                spec: spec.into(),
                def,
                called_funs,
                used_funs,
                used_structs: None,
            };
            function_data.insert(fun_id, data);
        }

        self.analyze_lemma_recursion();

        // Create synthetic FunctionData entries for lemma declarations so they are visible
        // to the prover pipeline via `get_functions()`. They have `def: None` and
        // `kind: FunctionKind::Lemma`, and their spec conditions come from the LemmaDecl.
        for lemma in &self.lemmas {
            let fun_id = FunId::new(lemma.name);
            let spec = Spec {
                loc: Some(lemma.loc.clone()),
                conditions: lemma.conditions.clone(),
                properties: lemma.properties.clone(),
                proof: lemma.proof.clone(),
                ..Default::default()
            };
            let data = FunctionData {
                name: lemma.name,
                loc: FunctionLoc::from_single(lemma.loc.clone()),
                def_idx: None,
                handle_idx: None,
                visibility: Visibility::Private,
                has_package_visibility: false,
                is_native: false,
                is_struct_api: false,
                kind: FunctionKind::Lemma,
                attributes: vec![],
                type_params: lemma.type_params.clone(),
                params: lemma.params.clone(),
                result_type: Type::unit(),
                access_specifiers: None,
                fun_param_access_of: vec![],
                spec_used_memory: std::cell::RefCell::new(BTreeSet::new()),
                spec_generic_used_memory: std::cell::RefCell::new(BTreeSet::new()),
                spec_old_memory: std::cell::RefCell::new(BTreeSet::new()),
                spec_generic_old_memory: std::cell::RefCell::new(BTreeSet::new()),
                spec_uses_old: std::cell::Cell::new(false),
                acquired_structs: None,
                spec: spec.into(),
                def: None,
                called_funs: Some(Default::default()),
                used_funs: Some(Default::default()),
                used_structs: None,
            };
            function_data.insert(fun_id, data);
        }

        let mut named_constants: BTreeMap<NamedConstantId, NamedConstantData> = Default::default();
        for (name, const_entry) in &self.parent.const_table {
            if name.module_name != self.module_name {
                continue;
            }
            // New constant
            let ConstEntry {
                loc,
                value,
                ty,
                visibility: _,
                move_visibility,
                has_package_visibility,
                users,
                attributes,
            } = const_entry.clone();
            let data = NamedConstantData {
                name: name.symbol,
                loc,
                type_: ty,
                value,
                visibility: move_visibility,
                has_package_visibility,
                attributes,
                users,
            };
            named_constants.insert(NamedConstantId::new(name.symbol), data);
        }

        let _ = self.parent.env.add(
            loc,
            self.module_name.clone(),
            attributes,
            std::mem::take(&mut self.use_decls),
            std::mem::take(&mut self.friend_decls),
            named_constants,
            struct_data,
            function_data,
            std::mem::take(&mut self.spec_vars),
            std::mem::take(&mut self.spec_funs),
            std::mem::take(&mut self.lemmas),
            std::mem::take(&mut self.module_spec),
            std::mem::take(&mut self.spec_block_infos),
        );
    }
}

/// Prepares expressions of a schema for the substitution of the schema's variables by the
/// arguments of an include, which happens wherever a variable occurs, also under binders.
/// A binder which has the name of a free variable or of a parameter of an argument, and has
/// that argument's schema variable in its scope, would capture it; such binders are renamed.
/// `temp_names` gives the names of parameters, which are temporaries in an expression.
fn rename_capturing_binders(
    env: &crate::model::GlobalEnv,
    argument_map: &BTreeMap<Symbol, Exp>,
    temp_names: &BTreeMap<TempIndex, Symbol>,
    exps: Vec<Exp>,
) -> Vec<Exp> {
    let capturing: BTreeMap<Symbol, BTreeSet<Symbol>> = argument_map
        .iter()
        .map(|(schema_var, arg)| {
            let params = arg
                .used_temporaries()
                .into_iter()
                .filter_map(|idx| temp_names.get(&idx).copied());
            (
                *schema_var,
                arg.free_vars().into_iter().chain(params).collect(),
            )
        })
        .collect();
    if capturing.values().all(|names| names.is_empty()) {
        return exps;
    }
    // Fresh names differ from every name of the expressions, of the arguments, and of the
    // parameters.
    let mut avoid: BTreeSet<Symbol> = temp_names.values().copied().collect();
    for e in exps.iter().chain(argument_map.values()) {
        avoid.append(&mut BinderRenamer::all_var_names(e));
    }
    BinderRenamer::new(env, &capturing, avoid).rewrite_vec(&exps)
}

/// Whether `exp` contains a bitvector-producing operation anywhere in its
/// tree: a bitwise operator or `int2bv`. These lower to bitvector-typed
/// Boogie expressions and cannot be assigned into a ghost integer field
/// (which is modeled as unbounded int).
pub(crate) fn exp_contains_bitwise_op(exp: &crate::ast::Exp) -> bool {
    use crate::ast::{ExpData, Operation};
    exp.as_ref().any(&mut |e| {
        matches!(
            e,
            ExpData::Call(
                _,
                Operation::BitOr | Operation::BitAnd | Operation::Xor | Operation::Int2Bv,
                _
            )
        )
    })
}

/// Extract all accesses of a schema from a schema expression.
pub(crate) fn extract_schema_access<'a>(exp: &'a EA::Exp, res: &mut Vec<&'a EA::ModuleAccess>) {
    match &exp.value {
        EA::Exp_::Name(maccess, _) => res.push(maccess),
        EA::Exp_::Pack(maccess, ..) => res.push(maccess),
        EA::Exp_::BinopExp(_, _, rhs) => extract_schema_access(rhs, res),
        EA::Exp_::IfElse(_, t, e) => {
            extract_schema_access(t, res);
            extract_schema_access(e, res);
        },
        _ => {},
    }
}
