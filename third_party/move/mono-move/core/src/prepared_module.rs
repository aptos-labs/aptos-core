// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Defines a wrapper for [`CompiledModule`] with all its types pre-interned.

use crate::{
    interner::{
        is_script_module_id, InternedIdentifier, InternedModuleId, Interner, TypeSubstitutionError,
    },
    types::{view_type, view_type_list, InternedType, InternedTypeList, Type, EMPTY_TYPE_LIST},
    ExecutionErrorKind, IntoExecutionError,
};
use move_binary_format::{
    access::ModuleAccess,
    file_format::{
        ConstantPoolIndex, FieldDefinition, FieldHandleIndex, FunctionAttribute,
        FunctionDefinitionIndex, FunctionHandleIndex, FunctionInstantiationIndex, IdentifierIndex,
        ModuleHandleIndex, SignatureIndex, SignatureToken, StructDefinitionIndex,
        StructFieldInformation, StructHandle, StructHandleIndex, TableIndex, TypeParameterIndex,
        VariantFieldHandleIndex, VariantIndex, Visibility,
    },
    CompiledModule,
};
use move_core_types::language_storage::{FunctionParamOrReturnTag, StructTag, TypeTag};
use shared_dsa::UnorderedMap;
use smallvec::{smallvec, SmallVec};
use std::ops::Deref;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PreparedModuleError {
    #[error("native struct fields are deprecated")]
    NativeFieldsDeprecated,

    #[error(transparent)]
    TypeSubstitution(#[from] TypeSubstitutionError),
}

impl IntoExecutionError for PreparedModuleError {
    fn kind(&self) -> ExecutionErrorKind {
        use PreparedModuleError::*;
        match self {
            NativeFieldsDeprecated => ExecutionErrorKind::InvariantViolation,
            TypeSubstitution(err) => err.kind(),
        }
    }
}

/// Wraps deserialized and verified [`CompiledModule`] with pre-interned type
/// pools. Users can use interned type representation directly using same table
/// indices, without any runtime interning.
pub struct PreparedModule {
    /// Original compiled module. Kept so that its tables can be accessed.
    module: CompiledModule,
    /// Interned ID of this module.
    id: InternedModuleId,
    /// Interned signatures from compiled module. Note that below tables are
    /// still needed because file format does not deduplicate all signatures.
    /// For example, fields carry their own signature and not an index into
    /// signatures pool.
    ///
    /// Indexed by [`SignatureIndex`].
    signatures: Vec<Vec<InternedType>>,
    /// Interned nominal types (structs or enums) from compiled module (both
    /// declared and imported).
    ///
    /// Indexed by [`StructHandleIndex`].
    nominal_types: Vec<InternedType>,
    /// Interned identity -> the [`StructHandle`] declaring it, for every
    /// nominal this module can name, local or imported.
    ///
    /// We just need an index: the handle already lives in [`Self::module`] and
    /// carries both the declared abilities and the phantom markers. A module may
    /// declare an imported nominal with fewer of each than its definition, and
    /// that narrower declaration governs the module's own code, so it is the
    /// right basis for checking it.
    nominal_handles: UnorderedMap<(InternedModuleId, InternedIdentifier), StructHandleIndex>,
    /// Maps struct or enum name to its local [`StructDefinitionIndex`].
    nominal_definitions: UnorderedMap<InternedIdentifier, StructDefinitionIndex>,
    /// Interned struct or enum fields from compiled module. Only for declared
    /// structs or enums.
    ///
    /// Indexed by [`StructDefinitionIndex`].
    fields: Vec<NominalFields>,
    /// Bitwise-copy summary of every struct or enum definition.
    ///
    /// Indexed by [`StructDefinitionIndex`].
    nominal_bitwise_copy_summaries: Vec<BitwiseCopy>,
    /// Interned constant types from compiled module.
    ///
    /// Indexed by [`ConstantPoolIndex`].
    constant_types: Vec<InternedType>,
    /// Interned identifiers from compiled module.
    ///
    /// Indexed by [`IdentifierIndex`].
    interned_identifiers: Vec<InternedIdentifier>,
    /// Interned module IDs for every module handle in the compiled module.
    ///
    /// Indexed by [`ModuleHandleIndex`]. Self-handle resolves to the same id
    /// as [`Self::id`].
    module_ids: Vec<InternedModuleId>,
    /// Parameter and return types for every function handle referenced in
    /// the module. For a generic function, these may contain [`Type::TypeParam`]
    /// nodes referencing the function's own type parameters — they are not
    /// guaranteed to be fully concrete.
    ///
    /// Indexed by [`FunctionHandleIndex`].
    function_signatures: Vec<FunctionSignature>,
    /// Parameter and return types, as well as type arguments, for every
    /// function instantiation in this module. The type arguments have been
    /// applied to the underlying handle's params/returns. They may still
    /// contain [`Type::TypeParam`] nodes referencing type parameters of the
    /// *enclosing* (caller) function — substitution here only resolves the
    /// call site's own type arguments, not the caller's free type parameters.
    ///
    /// Indexed by [`FunctionInstantiationIndex`].
    function_instantiation_signatures: Vec<FunctionInstantiationSignature>,
}

/// Parameter and return types of a function handle, interned. Note that for a
/// generic function these may contain free type parameters of the function
/// itself, and are therefore not necessarily fully concrete.
#[derive(Clone, Copy)]
pub struct FunctionSignature {
    pub params: InternedTypeList,
    pub returns: InternedTypeList,
}

/// Parameter and return types of a function instantiation, together with the
/// type arguments applied at the call site. The type arguments have already
/// been substituted into `params` and `returns`. The result may still contain
/// free type parameters of the enclosing function, so this is not guaranteed
/// to be fully concrete either.
#[derive(Clone, Copy)]
pub struct FunctionInstantiationSignature {
    pub params: InternedTypeList,
    pub returns: InternedTypeList,
    pub ty_args: InternedTypeList,
}

/// One declared field of a struct or of an enum variant.
#[derive(Clone, Copy)]
pub struct FieldDecl {
    pub name: InternedIdentifier,
    pub ty: InternedType,
}

/// One declared variant of an enum, with its fields in declaration order.
#[derive(Clone)]
pub struct VariantDecl {
    pub name: InternedIdentifier,
    pub fields: Vec<FieldDecl>,
}

/// Declared fields of any struct or enum definition in this module.
#[derive(Clone)]
pub enum NominalFields {
    Struct(Vec<FieldDecl>),
    Enum(Vec<VariantDecl>),
}

// All compiled module pools are still accessible.
impl Deref for PreparedModule {
    type Target = CompiledModule;

    fn deref(&self) -> &Self::Target {
        &self.module
    }
}

impl PreparedModule {
    /// Returns interned module ID of this module.
    pub fn id(&self) -> InternedModuleId {
        self.id
    }

    /// Returns the interned module ID for the given module handle.
    pub fn module_id_at(&self, idx: ModuleHandleIndex) -> InternedModuleId {
        self.module_ids[idx.0 as usize]
    }

    /// Returns the interned module IDs of every module handle, this module's
    /// own included.
    pub fn module_ids(&self) -> &[InternedModuleId] {
        &self.module_ids
    }

    /// Whether this module's function definition `def_idx` is declared
    /// `#[module_lock]`.
    pub fn definition_has_module_lock(&self, def_idx: FunctionDefinitionIndex) -> bool {
        self.handle_has_module_lock(self.module.function_def_at(def_idx).function)
    }

    /// Whether the callee named by `handle_idx` is defined in this module without
    /// `#[module_lock]`.
    ///
    /// The bytecode verifier rejects duplicate `(module, name)` handles, so a
    /// same-module callee uses its definition's handle and attributes. Imported
    /// attributes may differ from the callee's definition and are not read
    /// here.
    pub fn is_unlocked_local_callee(&self, handle_idx: FunctionHandleIndex) -> bool {
        self.module.function_handle_at(handle_idx).module == self.module.self_handle_idx()
            && !self.handle_has_module_lock(handle_idx)
    }

    /// Whether this module's function definition `def_idx` is persistent:
    /// public or `#[persistent]`. Script functions never are.
    pub fn definition_is_persistent(&self, def_idx: FunctionDefinitionIndex) -> bool {
        let def = self.module.function_def_at(def_idx);
        !is_script_module_id(self.id)
            && (def.visibility == Visibility::Public
                || self
                    .module
                    .function_handle_at(def.function)
                    .attributes
                    .contains(&FunctionAttribute::Persistent))
    }

    /// Whether the function named by `handle_idx` is persistent, so a closure
    /// over it can be serialized. [`None`] when this module cannot tell.
    ///
    /// A callee in this module is read from its definition. An imported handle
    /// marked `Persistent` is trusted, because linking requires the callee's
    /// definition to be persistent too. An imported handle without it says
    /// nothing, so the caller has to read the callee's definition.
    pub fn function_handle_is_persistent(&self, handle_idx: FunctionHandleIndex) -> Option<bool> {
        let handle = self.module.function_handle_at(handle_idx);
        if handle.module != self.module.self_handle_idx() {
            return handle
                .attributes
                .contains(&FunctionAttribute::Persistent)
                .then_some(true);
        }
        Some(
            self.module
                .function_defs()
                .iter()
                .position(|def| def.function == handle_idx)
                .is_some_and(|idx| {
                    self.definition_is_persistent(FunctionDefinitionIndex(idx as TableIndex))
                }),
        )
    }

    fn handle_has_module_lock(&self, handle_idx: FunctionHandleIndex) -> bool {
        self.module
            .function_handle_at(handle_idx)
            .attributes
            .contains(&FunctionAttribute::ModuleLock)
    }

    /// Returns interned types corresponding to the compiled module's
    /// signature.
    pub fn interned_types_at(&self, idx: SignatureIndex) -> &[InternedType] {
        &self.signatures[idx.0 as usize]
    }

    /// Returns all interned types corresponding to the compiled module's
    /// nominal types (structs or enums). Note that these types can be imported
    /// from other modules.
    pub fn interned_nominal_types_at(&self) -> &[InternedType] {
        &self.nominal_types
    }

    /// Returns interned type corresponding to the compiled module's nominal
    /// type (struct or enum). Note that this type can be imported from other
    /// module.
    pub fn interned_nominal_type_at(&self, idx: StructHandleIndex) -> InternedType {
        self.nominal_types[idx.0 as usize]
    }

    /// Returns interned type corresponding to the compiled module's nominal
    /// type (struct or enum) definition.
    pub fn interned_nominal_def_type_at(&self, def_idx: StructDefinitionIndex) -> InternedType {
        let idx = self.module.struct_def_at(def_idx).struct_handle;
        self.interned_nominal_type_at(idx)
    }

    /// Looks up a struct or enum definition by its interned name, and returns
    /// its index.
    pub fn interned_nominal_type_def_idx(
        &self,
        name: InternedIdentifier,
    ) -> Option<StructDefinitionIndex> {
        let idx = self.nominal_definitions.get(&name).copied()?;
        Some(idx)
    }

    /// Returns interned fields corresponding to the compiled module's struct
    /// definition. Returns [`None`] if not a struct.
    pub fn interned_struct_fields_at(
        &self,
        def_idx: StructDefinitionIndex,
    ) -> Option<&[FieldDecl]> {
        match &self.fields[def_idx.0 as usize] {
            NominalFields::Struct(fields) => Some(fields.as_slice()),
            NominalFields::Enum(..) => None,
        }
    }

    /// Returns interned fields corresponding to the compiled module's enum
    /// variant definition. Returns [`None`] if not an enum.
    pub fn interned_variant_fields_at(
        &self,
        def_idx: StructDefinitionIndex,
        variant_idx: VariantIndex,
    ) -> Option<&[FieldDecl]> {
        match &self.fields[def_idx.0 as usize] {
            NominalFields::Enum(variants) => Some(variants[variant_idx as usize].fields.as_slice()),
            NominalFields::Struct(..) => None,
        }
    }

    /// The [`StructHandle`] by which this module declares a nominal type,
    /// carrying its abilities and type-parameter metadata. Resolves local and
    /// imported nominals alike; returns [`None`] for a nominal this module
    /// cannot name.
    pub fn nominal_handle(
        &self,
        module_id: InternedModuleId,
        name: InternedIdentifier,
    ) -> Option<&StructHandle> {
        let idx = self.nominal_handles.get(&(module_id, name))?;
        Some(self.module.struct_handle_at(*idx))
    }

    /// Looks up a struct or enum definition by its interned name, and returns
    /// its fields (or variants with fields).
    pub fn interned_fields(&self, name: InternedIdentifier) -> Option<&NominalFields> {
        let idx = self.interned_nominal_type_def_idx(name)?;
        Some(&self.fields[idx.0 as usize])
    }

    /// Whether a byte copy of `ty`'s frame bytes is by itself a complete,
    /// faithful copy. False when the value owns heap storage (vectors,
    /// closures, heap-boxed enums): both copies would then own the same
    /// allocation, so a faithful copy must also clone that storage. True for
    /// references: a copied reference must alias the same target, so copying
    /// the fat pointer bytes is correct.
    ///
    /// Only type arguments that contribute to stored fields affect the result,
    /// even across nested local structs. If the check reaches an imported struct
    /// or enum, or a type parameter of the enclosing function, it returns a
    /// conservative `false` regardless of module load order. Otherwise the result
    /// is exact at any nesting depth.
    ///
    /// Inherits safety contract of [`view_type`].
    ///
    /// TODO(perf): Cache results on first use in each function, keyed by value ID
    /// during slot allocation and by home slot during copy propagation and
    /// identity-copy removal.
    pub fn is_bitwise_copy_type(&self, ty: InternedType) -> bool {
        is_bitwise_copy(
            ty,
            self.id,
            &self.nominal_definitions,
            &self.nominal_bitwise_copy_summaries,
            |_| false,
        )
    }

    /// Returns interned type corresponding to the compiled module's struct
    /// field.
    pub fn interned_field_type_at(&self, idx: FieldHandleIndex) -> InternedType {
        let h = self.module.field_handle_at(idx);
        self.interned_struct_fields_at(h.owner)
            .expect("Must be a struct")[h.field as usize]
            .ty
    }

    /// Returns the field's position within its owning struct.
    pub fn field_position_at(&self, idx: FieldHandleIndex) -> u16 {
        self.module.field_handle_at(idx).field
    }

    /// Returns interned type corresponding to the compiled module's enum
    /// variant field.
    pub fn interned_variant_field_type_at(&self, idx: VariantFieldHandleIndex) -> InternedType {
        let h = self.module.variant_field_handle_at(idx);
        let fields = self
            .interned_variant_fields_at(h.struct_index, h.variants[0])
            .expect("Must be an enum");
        fields[h.field as usize].ty
    }

    /// Returns interned type corresponding to the compiled module's constant.
    pub fn interned_constant_type_at(&self, idx: ConstantPoolIndex) -> InternedType {
        self.constant_types[idx.0 as usize]
    }

    /// Interned type of the constant at `idx`, or `None` if `idx` is out of
    /// range of the constant pool.
    pub fn constant_type(&self, idx: ConstantPoolIndex) -> Option<InternedType> {
        self.constant_types.get(idx.0 as usize).copied()
    }

    /// Raw (BCS-encoded) bytes of the constant at `idx`.
    pub fn constant_data_at(&self, idx: ConstantPoolIndex) -> &[u8] {
        &self.module.constant_pool()[idx.0 as usize].data
    }

    /// Returns interned type corresponding to the compiled module's constant.
    pub fn interned_identifier_at(&self, idx: IdentifierIndex) -> InternedIdentifier {
        self.interned_identifiers[idx.0 as usize]
    }

    /// Returns parameter and return types for the given function handle.
    pub fn function_signature_at(&self, idx: FunctionHandleIndex) -> FunctionSignature {
        self.function_signatures[idx.0 as usize]
    }

    /// Returns parameter and return types, as well as type arguments for the
    /// given function instantiation. Parameters and returns have already
    /// been substituted under type arguments.
    pub fn function_instantiation_signature_at(
        &self,
        idx: FunctionInstantiationIndex,
    ) -> FunctionInstantiationSignature {
        self.function_instantiation_signatures[idx.0 as usize]
    }

    /// Builds resolved module from compiled one, interning all signatures,
    /// field and constant types.
    pub fn build(
        module: CompiledModule,
        interner: &impl Interner,
    ) -> Result<Self, PreparedModuleError> {
        let id = interner.module_id_of(module.self_addr(), module.self_name());

        let interned_identifiers = module
            .identifiers
            .iter()
            .map(|identifier| interner.identifier_of(identifier.as_ident_str()))
            .collect::<Vec<_>>();

        let module_ids = module
            .module_handles()
            .iter()
            .map(|mh| {
                let addr = module.address_identifier_at(mh.address);
                let name = module.identifier_at(mh.name);
                interner.module_id_of(addr, name)
            })
            .collect::<Vec<_>>();

        let signatures = module
            .signatures()
            .iter()
            .map(|sig| {
                sig.0
                    .iter()
                    .map(|tok| intern_sig_token(tok, &module, interner))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();

        // TODO(perf): intern the nominals first and pass a &[InternedType], indexed by struct handle
        // index, to intern_sig_token. That way, we could avoid re-interning the nominal in the
        // Struct case, or the module_id + struct_name in the StructInstantiation case. It saves
        // a few hashmap lookups per struct reference, which may add up across the signature.
        let mut nominal_types = Vec::with_capacity(module.struct_handles.len());
        let mut nominal_handles = UnorderedMap::with_capacity(module.struct_handles.len());
        for (handle_idx, handle) in module.struct_handles.iter().enumerate() {
            let (module_id, name) = intern_struct_handle(handle, &module, interner);
            let ty_args = if handle.type_parameters.is_empty() {
                EMPTY_TYPE_LIST
            } else {
                let params = (0..handle.type_parameters.len())
                    .map(|idx| interner.type_param_of(idx as u16))
                    .collect::<Vec<_>>();
                interner.type_list_of(&params)
            };
            nominal_types.push(interner.nominal_of(module_id, name, ty_args));

            // Uniqueness is a trusted bytecode-verification result.
            // Debug-asserted rather than re-checked.
            let previous =
                nominal_handles.insert((module_id, name), StructHandleIndex(handle_idx as u16));
            debug_assert!(
                previous.is_none(),
                "duplicate struct handle for one (module, name)"
            );
        }

        let intern_field = |f: &FieldDefinition| FieldDecl {
            name: interned_identifiers[f.name.0 as usize],
            ty: intern_sig_token(&f.signature.0, &module, interner),
        };

        let mut nominal_definitions = UnorderedMap::with_capacity(module.struct_defs().len());
        let fields = module
            .struct_defs()
            .iter()
            .enumerate()
            .map(|(idx, def)| {
                let fields = match &def.field_information {
                    StructFieldInformation::Native => {
                        return Err(PreparedModuleError::NativeFieldsDeprecated);
                    },
                    StructFieldInformation::Declared(fields) => {
                        NominalFields::Struct(fields.iter().map(intern_field).collect())
                    },
                    StructFieldInformation::DeclaredVariants(variants) => {
                        let variants = variants
                            .iter()
                            .map(|v| VariantDecl {
                                name: interned_identifiers[v.name.0 as usize],
                                fields: v.fields.iter().map(intern_field).collect(),
                            })
                            .collect::<Vec<_>>();
                        NominalFields::Enum(variants)
                    },
                };

                let handle = module.struct_handle_at(def.struct_handle);
                let name = interned_identifiers[handle.name.0 as usize];
                nominal_definitions.insert(name, StructDefinitionIndex(idx as u16));

                Ok(fields)
            })
            .collect::<Result<Vec<_>, _>>()?;

        let nominal_bitwise_copy_summaries =
            bitwise_copy_summaries(id, &module, &nominal_definitions, &fields);

        let constant_types = module
            .constant_pool()
            .iter()
            .map(|c| intern_sig_token(&c.type_, &module, interner))
            .collect::<Vec<_>>();

        let function_signatures = module
            .function_handles()
            .iter()
            .map(|h| FunctionSignature {
                params: interner.type_list_of(&signatures[h.parameters.0 as usize]),
                returns: interner.type_list_of(&signatures[h.return_.0 as usize]),
            })
            .collect::<Vec<_>>();

        let function_instantiation_signatures = module
            .function_instantiations()
            .iter()
            .map(|inst| {
                let handle_sig = function_signatures[inst.handle.0 as usize];
                let ty_args = interner.type_list_of(&signatures[inst.type_parameters.0 as usize]);
                let params = interner.subst_type_list(handle_sig.params, ty_args)?;
                let returns = interner.subst_type_list(handle_sig.returns, ty_args)?;
                Ok(FunctionInstantiationSignature {
                    params,
                    returns,
                    ty_args,
                })
            })
            .collect::<Result<Vec<_>, PreparedModuleError>>()?;

        Ok(Self {
            module,
            id,
            signatures,
            nominal_types,
            nominal_handles,
            nominal_definitions,
            fields,
            nominal_bitwise_copy_summaries,
            constant_types,
            interned_identifiers,
            module_ids,
            function_signatures,
            function_instantiation_signatures,
        })
    }
}

/// Summarizes [`PreparedModule::is_bitwise_copy_type`] for all instantiations
/// of one local struct or enum. In the examples, `Mid<T>` and `Leaf<T>` each
/// store one field of type `T`.
///
/// ```move
/// struct Point { x: u64, y: u64 }               // Always
/// struct Marker<phantom T> { count: u64 }       // Always
/// struct Pair<T> { a: T, b: T }                 // DependsOn([0])
/// struct Outer<T> { inner: Mid<Leaf<T>> }       // DependsOn([0])
/// struct Bytes { data: vector<u8> }             // Never
/// enum Shape { Square { side: u64 }, Empty }    // Never
/// struct Wrapper { pair: other::Pair }          // Never
/// ```
enum BitwiseCopy {
    /// `true` for every instantiation.
    Always,
    /// `false` for every instantiation.
    Never,
    /// `true` exactly when every type argument at the listed indices passes
    /// the bitwise-copy check. The list is nonempty.
    DependsOn(Box<[TypeParameterIndex]>),
}

/// Computes summaries in dependency order. The result is indexed by [`StructDefinitionIndex`].
fn bitwise_copy_summaries(
    module_id: InternedModuleId,
    module: &CompiledModule,
    definitions: &UnorderedMap<InternedIdentifier, StructDefinitionIndex>,
    fields: &[NominalFields],
) -> Vec<BitwiseCopy> {
    let mut summaries: Vec<BitwiseCopy> = fields.iter().map(|_| BitwiseCopy::Never).collect();
    let mut visits = vec![Visit::New; fields.len()];
    let mut stack: Vec<usize> = Vec::new();
    let mut field_types: Vec<InternedType> = Vec::new();
    let mut stored_params: Vec<bool> = Vec::new();

    for root in 0..fields.len() {
        stack.push(root);
        while let Some(def_idx) = stack.pop() {
            match visits[def_idx] {
                Visit::New => {
                    visits[def_idx] = Visit::Open;
                    // Revisit this definition after its dependencies have summaries.
                    stack.push(def_idx);
                    push_local_dependencies(
                        &fields[def_idx],
                        module_id,
                        definitions,
                        &visits,
                        &mut field_types,
                        &mut stack,
                    );
                },
                Visit::Open => {
                    let handle =
                        module.struct_handle_at(module.struct_defs()[def_idx].struct_handle);
                    summaries[def_idx] = definition_summary(
                        &fields[def_idx],
                        handle.type_parameters.len(),
                        module_id,
                        definitions,
                        &summaries,
                        &mut stored_params,
                    );
                    visits[def_idx] = Visit::Done;
                },
                Visit::Done => {},
            }
        }
    }
    summaries
}

/// Depth-first traversal state of a local definition.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    New,
    /// On the current dependency path.
    Open,
    Done,
}

/// Pushes unvisited local definitions whose summaries a field may need.
/// A field of type `Outer<Inner<T>>` can depend on both `Outer` and `Inner`.
fn push_local_dependencies(
    nominal: &NominalFields,
    module_id: InternedModuleId,
    definitions: &UnorderedMap<InternedIdentifier, StructDefinitionIndex>,
    visits: &[Visit],
    field_types: &mut Vec<InternedType>,
    stack: &mut Vec<usize>,
) {
    let decls = match nominal {
        NominalFields::Enum(_) => return,
        NominalFields::Struct(decls) => decls,
    };
    field_types.extend(decls.iter().map(|decl| decl.ty));
    while let Some(ty) = field_types.pop() {
        match view_type(ty) {
            Type::Bool
            | Type::U8
            | Type::U16
            | Type::U32
            | Type::U64
            | Type::U128
            | Type::U256
            | Type::I8
            | Type::I16
            | Type::I32
            | Type::I64
            | Type::I128
            | Type::I256
            | Type::Address
            | Type::Signer
            | Type::ImmutRef { .. }
            | Type::MutRef { .. }
            | Type::Vector { .. }
            | Type::Function { .. }
            | Type::TypeParam { .. } => {},
            Type::Nominal {
                module_id: owner,
                name,
                ty_args,
            } => {
                if *owner != module_id {
                    continue;
                }
                if let Some(dependency) = definitions.get(name) {
                    let dependency = dependency.0 as usize;
                    // The verifier rejects cycles, so a dependency cannot be open here.
                    // With debug assertions disabled, an open dependency still has its
                    // initial `Never` summary.
                    debug_assert!(
                        visits[dependency] != Visit::Open,
                        "recursive struct definition"
                    );
                    if visits[dependency] == Visit::New {
                        stack.push(dependency);
                    }
                }
                field_types.extend_from_slice(view_type_list(*ty_args));
            },
        }
    }
}

/// Summarizes one definition using the completed summaries of its field dependencies.
fn definition_summary(
    nominal: &NominalFields,
    type_param_count: usize,
    module_id: InternedModuleId,
    definitions: &UnorderedMap<InternedIdentifier, StructDefinitionIndex>,
    summaries: &[BitwiseCopy],
    stored_params: &mut Vec<bool>,
) -> BitwiseCopy {
    let decls = match nominal {
        // Every enum value owns a heap allocation, regardless of its variant.
        NominalFields::Enum(_) => return BitwiseCopy::Never,
        NominalFields::Struct(decls) => decls,
    };
    // Assume each type parameter reached is bitwise-copy and record its index.
    // If all fields pass, those indices are the conditions on an instantiation.
    stored_params.clear();
    stored_params.resize(type_param_count, false);
    let fields_pass = decls.iter().all(|decl| {
        is_bitwise_copy(
            decl.ty,
            module_id,
            definitions,
            summaries,
            |param| match stored_params.get_mut(param as usize) {
                Some(stored) => {
                    *stored = true;
                    true
                },
                None => false,
            },
        )
    });
    if !fields_pass {
        return BitwiseCopy::Never;
    }
    let params: Box<[TypeParameterIndex]> = stored_params
        .iter()
        .enumerate()
        .filter(|(_, stored)| **stored)
        .map(|(param, _)| param as TypeParameterIndex)
        .collect();
    if params.is_empty() {
        BitwiseCopy::Always
    } else {
        BitwiseCopy::DependsOn(params)
    }
}

/// Applies local summaries to check only the type arguments that affect the
/// result. The callback supplies the answer for each type parameter reached.
fn is_bitwise_copy(
    ty: InternedType,
    module_id: InternedModuleId,
    definitions: &UnorderedMap<InternedIdentifier, StructDefinitionIndex>,
    summaries: &[BitwiseCopy],
    mut type_param_is_bitwise_copy: impl FnMut(TypeParameterIndex) -> bool,
) -> bool {
    let mut pending: SmallVec<[InternedType; 8]> = smallvec![ty];
    while let Some(ty) = pending.pop() {
        match view_type(ty) {
            Type::Bool
            | Type::U8
            | Type::U16
            | Type::U32
            | Type::U64
            | Type::U128
            | Type::U256
            | Type::I8
            | Type::I16
            | Type::I32
            | Type::I64
            | Type::I128
            | Type::I256
            | Type::Address
            | Type::Signer
            | Type::ImmutRef { .. }
            | Type::MutRef { .. } => {},

            // Copying the pointer alone would share storage owned by the value.
            Type::Vector { .. } | Type::Function { .. } => return false,

            Type::TypeParam { idx } => {
                if !type_param_is_bitwise_copy(*idx) {
                    return false;
                }
            },

            Type::Nominal {
                module_id: owner,
                name,
                ty_args,
            } => {
                // TODO(perf): Use the defining module's summary for imported structs.
                // The loader must supply it before this module computes its own
                // summaries so the result stays independent of load order.
                if *owner != module_id {
                    return false;
                }
                let Some(def_idx) = definitions.get(name) else {
                    return false;
                };
                match &summaries[def_idx.0 as usize] {
                    BitwiseCopy::Always => {},
                    BitwiseCopy::Never => return false,
                    BitwiseCopy::DependsOn(params) => {
                        let args = view_type_list(*ty_args);
                        for param in params.iter() {
                            let Some(arg) = args.get(*param as usize) else {
                                return false;
                            };
                            pending.push(*arg);
                        }
                    },
                }
            },
        }
    }
    true
}

/// Recursively interns `token` into the global type arena. Composite leaves
/// go through `interner`; struct/enum tokens delegate to `resolver`.
///
/// TODO(metering): non-recursive implementation. Coordinate with the similar TODO on
/// `TypeInternerKey`'s `Hash` impl in `types.rs`.
///
/// TODO(perf): probe-before-allocate for composite tokens.
///
/// Right now, every composite variant (Vector, Reference, MutableReference,
/// Function, and the StructInstantiation path through the resolver) allocates a
/// fresh `Type` node in the arena and then hands it to the interner, which
/// discards the new allocation whenever an equivalent entry already exists. For
/// modules with shared signatures (common: many handles reference the same
/// `SignatureIndex`, and `vector<T>` / `&T` appear repeatedly), this means the
/// fast path pays one arena allocation + a dedup probe per occurrence instead
/// of a single probe.
pub fn intern_sig_token(
    token: &SignatureToken,
    module: &CompiledModule,
    interner: &impl Interner,
) -> InternedType {
    use crate::types as ty;
    match token {
        SignatureToken::Bool => ty::BOOL_TY,
        SignatureToken::U8 => ty::U8_TY,
        SignatureToken::U16 => ty::U16_TY,
        SignatureToken::U32 => ty::U32_TY,
        SignatureToken::U64 => ty::U64_TY,
        SignatureToken::U128 => ty::U128_TY,
        SignatureToken::U256 => ty::U256_TY,
        SignatureToken::I8 => ty::I8_TY,
        SignatureToken::I16 => ty::I16_TY,
        SignatureToken::I32 => ty::I32_TY,
        SignatureToken::I64 => ty::I64_TY,
        SignatureToken::I128 => ty::I128_TY,
        SignatureToken::I256 => ty::I256_TY,
        SignatureToken::Address => ty::ADDRESS_TY,
        SignatureToken::Signer => ty::SIGNER_TY,
        SignatureToken::TypeParameter(idx) => interner.type_param_of(*idx),
        SignatureToken::Vector(inner) => {
            let elem = intern_sig_token(inner, module, interner);
            interner.vector_of(elem)
        },
        SignatureToken::Reference(inner) => {
            let inner = intern_sig_token(inner, module, interner);
            interner.immut_ref_of(inner)
        },
        SignatureToken::MutableReference(inner) => {
            let inner = intern_sig_token(inner, module, interner);
            interner.mut_ref_of(inner)
        },
        SignatureToken::Function(args, results, abilities) => {
            let arg_ptrs = args
                .iter()
                .map(|t| intern_sig_token(t, module, interner))
                .collect::<Vec<_>>();
            let result_ptrs = results
                .iter()
                .map(|t| intern_sig_token(t, module, interner))
                .collect::<Vec<_>>();
            let args = interner.type_list_of(&arg_ptrs);
            let results = interner.type_list_of(&result_ptrs);
            interner.function_of(args, results, *abilities)
        },
        SignatureToken::Struct(sh_idx) => {
            let (module_id, struct_name) = intern_struct_info(*sh_idx, module, interner);
            interner.nominal_of(module_id, struct_name, ty::EMPTY_TYPE_LIST)
        },
        SignatureToken::StructInstantiation(sh_idx, ty_args) => {
            let (module_id, struct_name) = intern_struct_info(*sh_idx, module, interner);
            let ty_args = ty_args
                .iter()
                .map(|t| intern_sig_token(t, module, interner))
                .collect::<Vec<_>>();
            interner.nominal_of(module_id, struct_name, interner.type_list_of(&ty_args))
        },
    }
}

/// Interns a runtime [`TypeTag`] (e.g. a transaction's type argument, or a
/// resource's struct tag).
//
// TODO(metering): decide if this construction requires metering.
pub fn intern_type_tag(
    tag: &TypeTag,
    interner: &(impl Interner + ?Sized),
) -> anyhow::Result<InternedType> {
    use crate::types as ty;
    Ok(match tag {
        TypeTag::Bool => ty::BOOL_TY,
        TypeTag::U8 => ty::U8_TY,
        TypeTag::U16 => ty::U16_TY,
        TypeTag::U32 => ty::U32_TY,
        TypeTag::U64 => ty::U64_TY,
        TypeTag::U128 => ty::U128_TY,
        TypeTag::U256 => ty::U256_TY,
        TypeTag::I8 => ty::I8_TY,
        TypeTag::I16 => ty::I16_TY,
        TypeTag::I32 => ty::I32_TY,
        TypeTag::I64 => ty::I64_TY,
        TypeTag::I128 => ty::I128_TY,
        TypeTag::I256 => ty::I256_TY,
        TypeTag::Address => ty::ADDRESS_TY,
        TypeTag::Signer => ty::SIGNER_TY,
        TypeTag::Vector(elem) => interner.vector_of(intern_type_tag(elem, interner)?),
        TypeTag::Struct(struct_tag) => intern_struct_tag(struct_tag, interner)?,
        TypeTag::Function(function_tag) => {
            // Abilities are interned as-is: resource group decoding interns every stored member
            // tag, and stored tags may predate the v1 VM's validation.
            // TODO(correctness): reject abilities outside copy+drop+store in transaction type
            // arguments after the prologue, as the v1 VM does (CONSTRAINT_NOT_SATISFIED).
            // TODO(cleanup): look up group members by `StructTag` (via `struct_tag_of`) instead of
            // interning stored tags; the rejection can then move here.
            let args = intern_function_param_tags(&function_tag.args, interner)?;
            let results = intern_function_param_tags(&function_tag.results, interner)?;
            interner.function_of(
                interner.type_list_of(&args),
                interner.type_list_of(&results),
                function_tag.abilities,
            )
        },
    })
}

/// Interns a function tag's parameter or return tags, applying each one's
/// reference kind.
fn intern_function_param_tags(
    tags: &[FunctionParamOrReturnTag],
    interner: &(impl Interner + ?Sized),
) -> anyhow::Result<Vec<InternedType>> {
    tags.iter()
        .map(|tag| {
            Ok(match tag {
                FunctionParamOrReturnTag::Value(tag) => intern_type_tag(tag, interner)?,
                FunctionParamOrReturnTag::Reference(tag) => {
                    interner.immut_ref_of(intern_type_tag(tag, interner)?)
                },
                FunctionParamOrReturnTag::MutableReference(tag) => {
                    interner.mut_ref_of(intern_type_tag(tag, interner)?)
                },
            })
        })
        .collect()
}

/// Interns a struct tag into its nominal type.
pub fn intern_struct_tag(
    struct_tag: &StructTag,
    interner: &(impl Interner + ?Sized),
) -> anyhow::Result<InternedType> {
    let module_id = interner.module_id_of(&struct_tag.address, struct_tag.module.as_ident_str());
    let name = interner.identifier_of(struct_tag.name.as_ident_str());
    let args = struct_tag
        .type_args
        .iter()
        .map(|arg| intern_type_tag(arg, interner))
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(interner.nominal_of(module_id, name, interner.type_list_of(&args)))
}

fn intern_struct_info(
    idx: StructHandleIndex,
    module: &CompiledModule,
    interner: &impl Interner,
) -> (InternedModuleId, InternedIdentifier) {
    let struct_handle = module.struct_handle_at(idx);
    intern_struct_handle(struct_handle, module, interner)
}

fn intern_struct_handle(
    struct_handle: &StructHandle,
    module: &CompiledModule,
    interner: &impl Interner,
) -> (InternedModuleId, InternedIdentifier) {
    let module_handle = module.module_handle_at(struct_handle.module);
    let address = module.address_identifier_at(module_handle.address);
    let module_name = module.identifier_at(module_handle.name);
    let struct_name = module.identifier_at(struct_handle.name);

    let module_id = interner.module_id_of(address, module_name);
    let struct_name = interner.identifier_of(struct_name);
    (module_id, struct_name)
}

/// The constant pool of the module a function belongs to.
pub trait ConstantPoolProvider {
    /// Interned type of constant `idx`, or `None` if it is out of range.
    fn constant_type(&self, idx: ConstantPoolIndex) -> Option<InternedType>;
}

impl ConstantPoolProvider for PreparedModule {
    fn constant_type(&self, idx: ConstantPoolIndex) -> Option<InternedType> {
        PreparedModule::constant_type(self, idx)
    }
}

/// A list of constant types, for functions built by hand in tests.
impl ConstantPoolProvider for [InternedType] {
    fn constant_type(&self, idx: ConstantPoolIndex) -> Option<InternedType> {
        self.get(idx.0 as usize).copied()
    }
}
