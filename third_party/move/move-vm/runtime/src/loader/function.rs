// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    loader::{Module, Script},
    module_traversal::TraversalContext,
    native_functions::{NativeFunction, NativeFunctions, UnboxedNativeFunction},
    storage::{
        loader::traits::Loader, ty_layout_converter::LayoutConverter,
        ty_tag_converter::ty_tag_pseudo_gas_cost,
    },
    RuntimeEnvironment,
};
use better_any::{Tid, TidAble, TidExt};
use lazy_static::lazy_static;
use move_binary_format::{
    access::ModuleAccess,
    errors::{Location, PartialVMError, PartialVMResult, VMResult},
    file_format::{
        CompiledModule, FunctionAttribute, FunctionDefinitionIndex, FunctionHandleIndex,
        MemberCount, Visibility,
    },
};
use move_core_types::{
    ability::AbilitySet,
    function::ClosureMask,
    identifier::{IdentStr, Identifier},
    language_storage,
    language_storage::{ModuleId, TypeTag},
    value::MoveTypeLayout,
    vm_status::StatusCode,
};
use move_vm_profiler::ProfilerFunction;
use move_vm_types::{
    gas::DependencyGasMeter,
    instr::Instruction,
    loaded_data::runtime_types::{Type, TypeBuilder},
    module_id_interner::InternedModuleId,
    ty_interner::{InternedTypePool, TypeVecId},
    values::{AbstractFunction, SerializedFunctionData},
};
use once_cell::unsync::OnceCell;
use std::{
    cell::RefCell,
    cmp::Ordering,
    collections::BTreeSet,
    fmt::{Debug, Formatter},
    hash::{Hash, Hasher},
    mem,
    rc::Rc,
    sync::Arc,
};
use triomphe::Arc as TriompheArc;

lazy_static! {
    /// List of native functions that perform a dynamic dispatch via reflection. This was a hack
    /// and with function values enabled should be replaced. Keeping the set to make sure one can
    /// statically determine if a native call has dispatched or not.
    static ref DISPATCHABLE_NATIVES: BTreeSet<&'static str> = BTreeSet::from([
        "dispatchable_withdraw",
        "dispatchable_deposit",
        "dispatchable_derived_balance",
        "dispatchable_derived_supply",
        "dispatchable_authenticate",
    ]);
}

/// A runtime function definition representation.
pub struct Function {
    #[allow(unused)]
    pub(crate) file_format_version: u32,
    pub(crate) index: FunctionDefinitionIndex,
    pub(crate) code: Vec<Instruction>,
    pub(crate) ty_param_abilities: Vec<AbilitySet>,
    // TODO: Make `native` and `def_is_native` become an enum.
    pub(crate) native: Option<NativeFunction>,
    pub(crate) is_native: bool,
    /// If true, this is a native function which does native dynamic dispatch (main use cases are
    /// fungible asset and account abstraction).
    pub(crate) is_dispatchable_native: bool,
    pub(crate) visibility: Visibility,
    pub(crate) is_entry: bool,
    pub(crate) name: Identifier,
    pub(crate) return_tys: Vec<Type>,
    // For non-native functions: parameter types first and then local types, if any.
    // For native functions, an empty vector (there are no locals). This is very important because
    // gas is charged based on number of locals which should be 0 for native calls (to be backwards
    // compatible).
    pub(crate) local_tys: Vec<Type>,
    pub(crate) param_tys: Vec<Type>,
    pub(crate) is_persistent: bool,
    pub(crate) has_module_reentrancy_lock: bool,
    pub(crate) is_trusted: bool,
    /// Non-`None` when the function is a compiler-synthesized struct/enum API that requires
    /// special treatment during bytecode validation or execution.  At most one variant can apply
    /// to any given function.
    pub(crate) struct_api: Option<StructApiKind>,
}

/// Classifies the struct/enum API role of a compiler-synthesized function.
///
/// Exactly one of these roles is assigned to a function that carries a struct API attribute;
/// ordinary functions leave `Function::struct_api` as `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StructApiKind {
    /// Function packs a non-private struct or enum variant
    /// (`FunctionAttribute::Pack` / `FunctionAttribute::PackVariant`).
    Pack,
    /// Function mutably borrows a field of a non-private struct or enum
    /// (`FunctionAttribute::BorrowFieldMutable`).
    /// The runtime reference checker skips the destructive write it normally models for a
    /// mutable argument. Any importing handle that declares `BorrowFieldMutable` must
    /// specify this zero-based field offset.
    BorrowFieldMut(MemberCount),
}

/// For loaded function representation, specifies the owner: a script or a module.
#[derive(Clone)]
pub enum LoadedFunctionOwner {
    Script(Arc<Script>),
    Module(Arc<Module>),
}

impl Debug for LoadedFunctionOwner {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadedFunctionOwner::Script(_) => f.write_str("script"),
            LoadedFunctionOwner::Module(m) => {
                write!(
                    f,
                    "{}::{}",
                    m.module.address().to_hex_literal(),
                    m.module.name()
                )
            },
        }
    }
}

impl LoadedFunctionOwner {
    #[cfg_attr(feature = "force-inline", inline(always))]
    pub fn module_or_script_id(&self) -> &ModuleId {
        match self {
            LoadedFunctionOwner::Module(m) => Module::self_id(m),
            LoadedFunctionOwner::Script(_) => language_storage::pseudo_script_module_id(),
        }
    }

    #[cfg_attr(feature = "force-inline", inline(always))]
    pub fn interned_module_or_script_id(&self) -> InternedModuleId {
        match self {
            LoadedFunctionOwner::Module(m) => m.interned_id,
            LoadedFunctionOwner::Script(s) => s.interned_id,
        }
    }
}

/// A loaded runtime function representation along with type arguments used to instantiate it.
#[derive(Clone)]
pub struct LoadedFunction {
    pub owner: LoadedFunctionOwner,
    // A set of verified type arguments provided for this definition. If
    // function is not generic, an empty vector. Private: the instantiated parameter and return
    // types below are derived from it, so it must not change after construction.
    ty_args: Vec<Type>,
    // Unique identifier for type arguments.
    pub ty_args_id: TypeVecId,
    // Definition of the loaded function.
    pub function: Arc<Function>,
    // Parameter/return types with `ty_args` applied, computed once so call checks never
    // re-substitute.
    cached_instantiated_param_tys: OnceCell<TriompheArc<[Type]>>,
    cached_instantiated_return_tys: OnceCell<TriompheArc<[Type]>>,
}

impl LoadedFunction {
    /// Creates a loaded function, interning `ty_args` in `ty_pool`.
    pub fn new(
        owner: LoadedFunctionOwner,
        ty_args: Vec<Type>,
        function: Arc<Function>,
        ty_pool: &InternedTypePool,
    ) -> PartialVMResult<Self> {
        let ty_args_id = ty_pool.intern_ty_args(&ty_args)?;
        Ok(Self::new_with_ty_args_id(
            owner, ty_args, ty_args_id, function,
        ))
    }

    /// Creates a loaded function whose `ty_args` are already interned as `ty_args_id`.
    pub(crate) fn new_with_ty_args_id(
        owner: LoadedFunctionOwner,
        ty_args: Vec<Type>,
        ty_args_id: TypeVecId,
        function: Arc<Function>,
    ) -> Self {
        Self {
            owner,
            ty_args,
            ty_args_id,
            function,
            cached_instantiated_param_tys: OnceCell::new(),
            cached_instantiated_return_tys: OnceCell::new(),
        }
    }

    pub(crate) fn owner(&self) -> &LoadedFunctionOwner {
        &self.owner
    }
}

impl ProfilerFunction for LoadedFunction {
    #[inline]
    fn name(&self) -> String {
        self.name_as_pretty_string()
    }
}

impl LoadedFunction {
    /// Returns a reference to parent [Script] owning the script's entrypoint function. Returns an
    /// invariant violation error if the function comes from a module.
    pub fn owner_as_script(&self) -> VMResult<&Script> {
        match &self.owner {
            LoadedFunctionOwner::Script(script) => Ok(script.as_ref()),
            LoadedFunctionOwner::Module(_) => {
                let msg = "Expected function from script, got module instead".to_string();
                let err = PartialVMError::new(StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR)
                    .with_message(msg)
                    .finish(Location::Undefined);
                Err(err)
            },
        }
    }

    /// Returns a reference to parent [Module] owning the function. Returns an invariant violation
    /// error if the function comes from a script.
    #[cfg_attr(feature = "force-inline", inline(always))]
    pub fn owner_as_module(&self) -> VMResult<&Module> {
        match &self.owner {
            LoadedFunctionOwner::Module(module) => Ok(module.as_ref()),
            LoadedFunctionOwner::Script(_) => {
                let msg = "Expected function from module, but got script instead".to_string();
                let err = PartialVMError::new(StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR)
                    .with_message(msg)
                    .finish(Location::Undefined);
                Err(err)
            },
        }
    }
}

/// Stable pointer identity for a non-generic [Function] within a single interpreter invocation.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(crate) struct FunctionPtr(*const Function);

impl FunctionPtr {
    pub(crate) fn from_loaded_function(function: &LoadedFunction) -> Self {
        // Pointer identity can be used since the loader guarantees that any loaded function has
        // exactly one `Arc<Function>`.
        Self(Arc::as_ptr(&function.function))
    }
}

impl Hash for FunctionPtr {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_usize(self.0 as usize);
    }
}

/// Stable pointer identity for a generic [Function] within a single interpreter invocation.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub(crate) struct GenericFunctionPtr(FunctionPtr, TypeVecId);

impl GenericFunctionPtr {
    pub(crate) fn from_loaded_function(function: &LoadedFunction) -> Self {
        Self(
            FunctionPtr::from_loaded_function(function),
            function.ty_args_id,
        )
    }
}

/// A lazy loaded function, which can either be unresolved (as resulting
/// from deserialization) or resolved, and then forwarding to a
/// `LoadedFunction`. This is wrapped into a Rc so one can clone the
/// function while sharing the loading state.
#[derive(Clone, Tid)]
pub(crate) struct LazyLoadedFunction {
    pub(crate) state: Rc<RefCell<LazyLoadedFunctionState>>,
    /// Pseudo-gas cost of the function's type arguments. Kept outside the `RefCell` so that
    /// reading it never takes a borrow: values are visited while `as_resolved` may hold a mutable
    /// one. Re-resolution reuses the same type argument tags, so the memo stays valid.
    pub(crate) ty_args_pseudo_gas_cost: u64,
    /// Number of bytes the captured layouts serialize to, or 0 if not metered. Kept outside the
    /// `RefCell` for the same reason. Resolution keeps the captured layouts, so it stays valid.
    pub(crate) captured_layouts_size: u64,
}

#[derive(Clone)]
pub(crate) enum LazyLoadedFunctionState {
    Unresolved {
        // Note: this contains layouts from storage, which may be out-dated (e.g., storing only old
        // enum variant layouts even when enum has been upgraded to contain more variants).
        data: SerializedFunctionData,
    },
    Resolved {
        fun: Rc<LoadedFunction>,
        // For a resolved function, we need to store the type argument tags,
        // even though we have the resolved `Type` for the arguments in `fun.ty_args`.
        // This is needed so we can compare with deterministic results an unresolved and
        // resolved function context free (i.e. wo/ converter from Type to TypeTag). For the
        // unresolved case, the type argument tags are stored with the serialized data.
        ty_args: Vec<TypeTag>,
        mask: ClosureMask,
        // Layouts for captured arguments. The invariant is that these are always set for storable
        // closures at construction time. Non-storable closures just have None as they will not be
        // serialized anyway.
        captured_layouts: Option<Vec<MoveTypeLayout>>,
        // Hash of the defining module when resolved; a mismatch with the module's current hash
        // triggers re-resolution so a stored closure never binds to pre-upgrade code. Recorded
        // only for persistent functions (the only closures that are storable and can thus observe
        // a republish); [None] otherwise (including scripts, which cannot be captured), which
        // forces one re-resolution on the next call.
        module_hash: Option<[u8; 32]>,
    },
}

impl LazyLoadedFunction {
    pub(crate) fn compute_ty_args_pseudo_gas_cost(
        runtime_environment: &RuntimeEnvironment,
        ty_args: &[TypeTag],
    ) -> u64 {
        let vm_config = runtime_environment.vm_config();
        if !vm_config.meter_closure_ty_args {
            return 0;
        }
        ty_args.iter().fold(0, |cost, ty_arg| {
            cost.saturating_add(ty_tag_pseudo_gas_cost(ty_arg, vm_config))
        })
    }

    pub(crate) fn new_unresolved(
        data: SerializedFunctionData,
        ty_args_pseudo_gas_cost: u64,
        captured_layouts_size: u64,
    ) -> Self {
        Self {
            state: Rc::new(RefCell::new(LazyLoadedFunctionState::Unresolved { data })),
            ty_args_pseudo_gas_cost,
            captured_layouts_size,
        }
    }

    pub(crate) fn new_resolved(
        layout_converter: &LayoutConverter<impl Loader>,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        fun: Rc<LoadedFunction>,
        mask: ClosureMask,
    ) -> PartialVMResult<Self> {
        let runtime_environment = layout_converter.runtime_environment();
        let ty_args = fun
            .ty_args
            .iter()
            .map(|t| runtime_environment.ty_to_ty_tag(t))
            .collect::<PartialVMResult<Vec<_>>>()?;

        // When building a closure, if it captures arguments, and it is persistent (i.e., it may
        // be stored to storage), pre-compute layouts which will be stored alongside the captured
        // arguments. This way layouts always exist for storable closures and there is no need to
        // construct them at serialization time. This makes loading and metering logic much simpler
        // while adding layout construction overhead only for storable closures.
        let captured = fun
            .function
            .is_persistent()
            .then(|| {
                // In case there are delayed fields when constructing captured layouts, we need to
                // fail early to not allow their capturing altogether.
                Self::construct_captured_layouts(
                    layout_converter,
                    gas_meter,
                    traversal_context,
                    &fun,
                    mask,
                )?
                .ok_or_else(|| {
                    PartialVMError::new(StatusCode::UNABLE_TO_CAPTURE_DELAYED_FIELDS)
                        .with_message("Function values cannot capture delayed fields".to_string())
                })
            })
            .transpose()?;
        let (captured_layouts, captured_layouts_size) = match captured {
            Some((layouts, size)) => (Some(layouts), size),
            None => (None, 0),
        };

        // Record the version (hash) of the defining module so that later calls can detect if the
        // module was republished within the same transaction, and re-resolve. Only needed for
        // persistent functions: non-persistent closures always keep their pack-time binding.
        let module_hash = match fun.module_id() {
            Some(module_id)
                if fun.function.is_persistent()
                    && runtime_environment.vm_config().revalidate_resolved_closures =>
            {
                let (hash, _) = layout_converter.unmetered_get_module_hash_and_size(module_id)?;
                Some(hash)
            },
            _ => None,
        };

        let ty_args_pseudo_gas_cost =
            Self::compute_ty_args_pseudo_gas_cost(runtime_environment, &ty_args);
        Ok(Self {
            state: Rc::new(RefCell::new(LazyLoadedFunctionState::Resolved {
                fun,
                ty_args,
                mask,
                captured_layouts,
                module_hash,
            })),
            ty_args_pseudo_gas_cost,
            captured_layouts_size,
        })
    }

    pub(crate) fn new_resolved_not_capturing(
        runtime_environment: &RuntimeEnvironment,
        fun: Rc<LoadedFunction>,
        // Hash of the defining module at resolution time, or [None] if the caller could not
        // compute it (which forces one re-resolution on the first call).
        module_hash: Option<[u8; 32]>,
    ) -> PartialVMResult<Self> {
        let ty_args = fun
            .ty_args
            .iter()
            .map(|t| runtime_environment.ty_to_ty_tag(t))
            .collect::<PartialVMResult<Vec<_>>>()?;
        let ty_args_pseudo_gas_cost =
            Self::compute_ty_args_pseudo_gas_cost(runtime_environment, &ty_args);
        Ok(Self {
            state: Rc::new(RefCell::new(LazyLoadedFunctionState::Resolved {
                fun,
                ty_args,
                mask: ClosureMask::empty(),
                captured_layouts: Some(vec![]),
                module_hash,
            })),
            ty_args_pseudo_gas_cost,
            captured_layouts_size: 0,
        })
    }

    /// For a given function and a mask, constructs a vector of layouts for the captured arguments,
    /// together with the number of bytes they serialize to if closures are metered by it (0
    /// otherwise). Returns [None] if there are any captured delayed fields in the layouts (i.e.,
    /// the captured values are not serializable not "displayable"). For all other failures, an
    /// error is returned.
    pub(crate) fn construct_captured_layouts(
        layout_converter: &LayoutConverter<impl Loader>,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        fun: &LoadedFunction,
        mask: ClosureMask,
    ) -> PartialVMResult<Option<(Vec<MoveTypeLayout>, u64)>> {
        let vm_config = layout_converter.runtime_environment().vm_config();
        let ty_builder = &vm_config.ty_builder;
        let mut layouts = vec![];
        let mut size = 0u64;
        for ty in mask.extract(fun.param_tys(), true) {
            let (layout, layout_size) = if fun.ty_args.is_empty() {
                layout_converter.type_to_type_layout_with_delayed_fields_and_size(
                    gas_meter,
                    traversal_context,
                    ty,
                )?
            } else {
                let ty = ty_builder.create_ty_with_subst(ty, &fun.ty_args)?;
                layout_converter.type_to_type_layout_with_delayed_fields_and_size(
                    gas_meter,
                    traversal_context,
                    &ty,
                )?
            };
            if vm_config.meter_closure_captured_layouts {
                size = size.saturating_add(layout_size);
            }

            // Do not allow delayed fields to be serialized.
            // TODO(layouts): consider not cloning layouts for captured arguments.
            match layout.into_layout_when_has_no_delayed_fields() {
                Some(layout) => layouts.push(layout.as_ref().clone()),
                None => return Ok(None),
            }
        }
        Ok(Some((layouts, size)))
    }

    pub(crate) fn expect_this_impl(
        fun: &dyn AbstractFunction,
    ) -> PartialVMResult<&LazyLoadedFunction> {
        fun.downcast_ref::<LazyLoadedFunction>().ok_or_else(|| {
            PartialVMError::new_invariant_violation("unexpected abstract function implementation")
        })
    }

    /// Access name components independent of resolution state. Since RefCell is in the play,
    /// the accessor is passed in as a function.
    ///
    /// Notice if no module id is given to the action, the function being processed stems from
    /// a script.
    pub(crate) fn with_name_and_ty_args<T>(
        &self,
        action: impl FnOnce(Option<&ModuleId>, &IdentStr, &[TypeTag]) -> T,
    ) -> T {
        match &*self.state.borrow() {
            LazyLoadedFunctionState::Unresolved {
                data:
                    SerializedFunctionData {
                        module_id,
                        fun_id,
                        ty_args,
                        ..
                    },
                ..
            } => action(Some(module_id), fun_id, ty_args),
            LazyLoadedFunctionState::Resolved { fun, ty_args, .. } => {
                action(fun.module_id(), fun.name_id(), ty_args)
            },
        }
    }

    /// If the function hasn't been resolved (loaded) yet, loads it. The gas is also charged for
    /// function loading and any other module accesses. If the function has been resolved before,
    /// but its defining module was republished since (i.e., upgraded within the same transaction),
    /// it is re-resolved so that it binds to the module version currently visible to the loader.
    pub(crate) fn as_resolved(
        &self,
        loader: &impl Loader,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
    ) -> PartialVMResult<Rc<LoadedFunction>> {
        let mut state = self.state.borrow_mut();

        if let LazyLoadedFunctionState::Resolved {
            fun, module_hash, ..
        } = &*state
        {
            // The memoized resolution is stale if the defining module was republished since the
            // function was resolved. Only persistent functions are revalidated:
            //   - closures over non-persistent functions are not storable,
            //   - script-owned functions cannot be republished.
            let is_stale = loader
                .runtime_environment()
                .vm_config()
                .revalidate_resolved_closures
                && fun.function.is_persistent()
                && match (fun.module_id(), module_hash) {
                    (None, _) => false,
                    // Resolution version unknown: re-resolve to be safe.
                    (Some(_), None) => true,
                    (Some(module_id), Some(resolved_hash)) => {
                        let (current_hash, _) = loader
                            .unmetered_get_module_hash_and_size(
                                module_id.address(),
                                module_id.name(),
                            )
                            .map_err(|err| err.to_partial())?;
                        &current_hash != resolved_hash
                    },
                };
            if !is_stale {
                return Ok(fun.clone());
            }
        }

        // First resolution, or the memoized resolution is stale: load the function from the
        // module version currently visible to the loader. Note that the state is not modified
        // until all fallible operations have succeeded.
        let (fun, module_hash) = {
            let (module_id, fun_id, ty_args) = match &*state {
                LazyLoadedFunctionState::Unresolved { data } => (
                    &data.module_id,
                    data.fun_id.as_ident_str(),
                    data.ty_args.as_slice(),
                ),
                LazyLoadedFunctionState::Resolved { fun, ty_args, .. } => {
                    let module_id = fun.module_id().ok_or_else(|| {
                        PartialVMError::new_invariant_violation(
                            "Script functions cannot be re-resolved",
                        )
                    })?;
                    (module_id, fun.name_id(), ty_args.as_slice())
                },
            };

            let fun =
                loader.load_closure(gas_meter, traversal_context, module_id, fun_id, ty_args)?;

            // A closure can only be stored if its function is persistent (public
            // or has #[persistent] attribute). Persistent functions have their
            // signatures frozen by the upgrade compatibility check, so captured
            // argument types are guaranteed to match across different upgraded
            // module versions.
            // Here, we check that loaded function is indeed persistent. It might not
            // be the case for `init_module` that stores a closure:
            //   1. Function `foo` is private in original module A.
            //   2. Module B is published which calls now public `foo`.
            // As a result, there is a speculative resource write which resolves
            // to older (still private) function because Block-STM makes module
            // upgrades visible only at commit. Such behavior should be caught
            // immediately because private function can change signature, so there
            // is some room for type confusion via captured arguments.
            if !fun.function.is_persistent() {
                return Err(PartialVMError::new_invariant_violation(format!(
                    "Stored closure references non-persistent function `{}::{}`",
                    module_id.short_str_lossless(),
                    fun_id
                )));
            }

            let module_hash = if loader
                .runtime_environment()
                .vm_config()
                .revalidate_resolved_closures
            {
                let (hash, _) = loader
                    .unmetered_get_module_hash_and_size(module_id.address(), module_id.name())
                    .map_err(|err| err.to_partial())?;
                Some(hash)
            } else {
                None
            };
            (fun, module_hash)
        };

        let (ty_args, mask, captured_layouts) = match &mut *state {
            LazyLoadedFunctionState::Unresolved { data } => (
                mem::take(&mut data.ty_args),
                data.mask,
                Some(mem::take(&mut data.captured_layouts)),
            ),
            LazyLoadedFunctionState::Resolved {
                ty_args,
                mask,
                captured_layouts,
                ..
            } => (
                mem::take(ty_args),
                *mask,
                // Persistent function signatures are frozen by the upgrade compatibility check, so
                // the captured-argument layouts stay compatible with the values they hold across
                // upgrades. They may be out of date (e.g. missing enum variants added later) but
                // remain valid for the already-captured data, so reusing them is sound.
                captured_layouts.take(),
            ),
        };
        *state = LazyLoadedFunctionState::Resolved {
            fun: fun.clone(),
            ty_args,
            mask,
            captured_layouts,
            module_hash,
        };
        Ok(fun)
    }
}

impl AbstractFunction for LazyLoadedFunction {
    fn closure_mask(&self) -> ClosureMask {
        let state = self.state.borrow();
        match &*state {
            LazyLoadedFunctionState::Resolved { mask, .. } => *mask,
            LazyLoadedFunctionState::Unresolved {
                data: SerializedFunctionData { mask, .. },
                ..
            } => *mask,
        }
    }

    fn cmp_dyn(&self, other: &dyn AbstractFunction) -> PartialVMResult<Ordering> {
        let other = LazyLoadedFunction::expect_this_impl(other)?;
        self.with_name_and_ty_args(|mid1, fid1, inst1| {
            other.with_name_and_ty_args(|mid2, fid2, inst2| {
                Ok(mid1
                    .cmp(&mid2)
                    .then_with(|| fid1.cmp(fid2))
                    .then_with(|| inst1.cmp(inst2)))
            })
        })
    }

    fn clone_dyn(&self) -> PartialVMResult<Box<dyn AbstractFunction>> {
        Ok(Box::new(self.clone()))
    }

    fn ty_args_pseudo_gas_cost(&self) -> u64 {
        self.ty_args_pseudo_gas_cost
    }

    fn captured_layouts_size(&self) -> u64 {
        self.captured_layouts_size
    }

    fn to_canonical_string(&self) -> String {
        self.with_name_and_ty_args(|module_id, fun_id, ty_args| {
            let prefix = if let Some(m) = module_id {
                format!("{}::{}", m.address(), m.name())
            } else {
                "".to_string()
            };
            let ty_args_str = if ty_args.is_empty() {
                "".to_string()
            } else {
                format!(
                    "<{}>",
                    ty_args
                        .iter()
                        .map(|t| t.to_canonical_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            format!("{}::{}{}", prefix, fun_id, ty_args_str)
        })
    }
}

impl LoadedFunction {
    /// Returns type arguments used to instantiate the loaded function.
    pub fn ty_args(&self) -> &[Type] {
        &self.ty_args
    }

    /// Returns the corresponding module id of this function, i.e., its address and module name.
    pub fn module_id(&self) -> Option<&ModuleId> {
        match &self.owner {
            LoadedFunctionOwner::Module(m) => Some(Module::self_id(m)),
            LoadedFunctionOwner::Script(_) => None,
        }
    }

    /// Returns the module id or, if it is a script, the pseudo module id for scripts.
    #[cfg_attr(feature = "force-inline", inline(always))]
    pub fn module_or_script_id(&self) -> &ModuleId {
        self.owner.module_or_script_id()
    }

    /// Returns the name of this function.
    pub fn name(&self) -> &str {
        self.function.name()
    }

    /// Returns the id of this function's name.
    pub fn name_id(&self) -> &IdentStr {
        self.function.name_id()
    }

    /// Returns true if the loaded function has friend or private visibility.
    pub fn is_friend_or_private(&self) -> bool {
        self.is_friend() || self.is_private()
    }

    /// Returns true if the loaded function has public visibility.
    pub fn is_public(&self) -> bool {
        self.function.is_public()
    }

    /// Returns true if the loaded function has friend visibility.
    pub fn is_friend(&self) -> bool {
        self.function.is_friend()
    }

    /// Returns true if the loaded function has private visibility.
    pub fn is_private(&self) -> bool {
        self.function.is_private()
    }

    /// Returns an error if the loaded function is **NOT** an entry function.
    pub fn is_entry_or_err(&self) -> VMResult<()> {
        if !self.function.is_entry() {
            let module_id = self.owner_as_module()?.self_id().clone();
            let err = PartialVMError::new(
                StatusCode::EXECUTE_ENTRY_FUNCTION_CALLED_ON_NON_ENTRY_FUNCTION,
            );
            return Err(err.finish(Location::Module(module_id)));
        }
        Ok(())
    }

    /// Returns parameter types from the function's definition signature.
    pub fn param_tys(&self) -> &[Type] {
        self.function.param_tys()
    }

    /// Returns return types from the function's definition signature.
    pub fn return_tys(&self) -> &[Type] {
        self.function.return_tys()
    }

    /// The parameter types with `ty_args` applied, for checking arguments.
    pub(crate) fn instantiated_param_tys(
        &self,
        ty_builder: &TypeBuilder,
    ) -> PartialVMResult<&[Type]> {
        if self.ty_args.is_empty() {
            return Ok(self.function.param_tys());
        }
        Ok(self
            .cached_instantiated_param_tys
            .get_or_try_init(|| self.instantiate(ty_builder, self.function.param_tys()))?)
    }

    /// The return types with `ty_args` applied, for checking results.
    pub(crate) fn instantiated_return_tys(
        &self,
        ty_builder: &TypeBuilder,
    ) -> PartialVMResult<&[Type]> {
        if self.ty_args.is_empty() {
            return Ok(self.function.return_tys());
        }
        Ok(self
            .cached_instantiated_return_tys
            .get_or_try_init(|| self.instantiate(ty_builder, self.function.return_tys()))?)
    }

    fn instantiate(
        &self,
        ty_builder: &TypeBuilder,
        tys: &[Type],
    ) -> PartialVMResult<TriompheArc<[Type]>> {
        tys.iter()
            .map(|ty| ty_builder.create_ty_with_subst(ty, &self.ty_args))
            .collect::<PartialVMResult<Vec<_>>>()
            .map(TriompheArc::from)
    }

    /// Returns abilities of type parameters from the function's definition signature.
    pub fn ty_param_abilities(&self) -> &[AbilitySet] {
        self.function.ty_param_abilities()
    }

    /// Returns types of locals, defined by this function.
    pub fn local_tys(&self) -> &[Type] {
        self.function.local_tys()
    }

    /// Returns true if this function is a native function, i.e. which does not contain
    /// code and instead using the Rust implementation.
    pub fn is_native(&self) -> bool {
        self.function.is_native()
    }

    #[cfg_attr(feature = "force-inline", inline(always))]
    pub fn get_native(&self) -> PartialVMResult<&UnboxedNativeFunction> {
        self.function.get_native()
    }

    pub fn index(&self) -> FunctionDefinitionIndex {
        self.function.index
    }

    pub(crate) fn code(&self) -> &[Instruction] {
        &self.function.code
    }

    pub(crate) fn code_size(&self) -> usize {
        self.function.code.len()
    }

    pub(crate) fn name_as_pretty_string(&self) -> String {
        match &self.owner {
            LoadedFunctionOwner::Script(_) => "script::main".into(),
            LoadedFunctionOwner::Module(m) => format!(
                "0x{}::{}::{}",
                m.self_addr().to_hex(),
                m.self_name().as_str(),
                self.function.name()
            ),
        }
    }
}

impl Debug for Function {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> Result<(), std::fmt::Error> {
        f.debug_struct("Function")
            .field("name", &self.name)
            .finish()
    }
}

impl Function {
    fn load_struct_api_kind(
        handle: &move_binary_format::file_format::FunctionHandle,
    ) -> Option<StructApiKind> {
        for attr in &handle.attributes {
            match attr {
                FunctionAttribute::Pack | FunctionAttribute::PackVariant(_) => {
                    return Some(StructApiKind::Pack)
                },
                FunctionAttribute::BorrowFieldMutable(offset) => {
                    return Some(StructApiKind::BorrowFieldMut(*offset))
                },
                _ => {},
            }
        }
        None
    }

    pub(crate) fn new(
        natives: &NativeFunctions,
        index: FunctionDefinitionIndex,
        module: &CompiledModule,
        signature_table: &[Arc<[Type]>],
    ) -> PartialVMResult<Self> {
        let def = module.function_def_at(index);
        let handle = module.function_handle_at(def.function);
        let name = module.identifier_at(handle.name).to_owned();
        let module_id = module.self_id();

        // For now, just framework code considered trusted, but this could be expanded.
        let is_trusted = module.address().is_special();

        let (native, is_native) = if def.is_native() {
            let native = natives.resolve(
                module_id.address(),
                module_id.name().as_str(),
                name.as_str(),
            );
            (native, true)
        } else {
            (None, false)
        };
        let is_dispatchable_native =
            is_native && native.is_some() && DISPATCHABLE_NATIVES.contains(name.as_str());

        // Native functions do not have a code unit
        let code = match &def.code {
            Some(code) => code
                .code
                .iter()
                .map(|b| Instruction::try_from(b.clone()))
                .collect::<PartialVMResult<Vec<_>>>()?,
            None => vec![],
        };
        let ty_param_abilities = handle.type_parameters.clone();

        let return_tys = signature_table[handle.return_.0 as usize].to_vec();
        let local_tys = if let Some(code) = &def.code {
            let param_tys = &signature_table[handle.parameters.0 as usize];
            let declared_tys = &signature_table[code.locals.0 as usize];
            let mut local_tys = Vec::with_capacity(param_tys.len() + declared_tys.len());
            local_tys.extend_from_slice(param_tys);
            local_tys.extend_from_slice(declared_tys);
            local_tys
        } else {
            vec![]
        };
        let param_tys = signature_table[handle.parameters.0 as usize].to_vec();

        Ok(Self {
            file_format_version: module.version(),
            index,
            code,
            ty_param_abilities,
            native,
            is_native,
            is_dispatchable_native,
            visibility: def.visibility,
            is_entry: def.is_entry,
            name,
            local_tys,
            return_tys,
            param_tys,
            is_persistent: handle.attributes.contains(&FunctionAttribute::Persistent),
            has_module_reentrancy_lock: handle.attributes.contains(&FunctionAttribute::ModuleLock),
            is_trusted,
            struct_api: Self::load_struct_api_kind(handle),
        })
    }

    #[allow(unused)]
    pub(crate) fn file_format_version(&self) -> u32 {
        self.file_format_version
    }

    pub fn param_count(&self) -> usize {
        self.param_tys.len()
    }

    pub(crate) fn name(&self) -> &str {
        self.name.as_str()
    }

    pub(crate) fn name_id(&self) -> &IdentStr {
        &self.name
    }

    pub fn ty_param_abilities(&self) -> &[AbilitySet] {
        &self.ty_param_abilities
    }

    /// Returns the number of type parameters this function has.
    pub fn ty_params_count(&self) -> usize {
        self.ty_param_abilities.len()
    }

    /// Returns local types, including parameters and local variables.
    pub(crate) fn local_tys(&self) -> &[Type] {
        &self.local_tys
    }

    pub fn return_tys(&self) -> &[Type] {
        &self.return_tys
    }

    pub fn param_tys(&self) -> &[Type] {
        &self.param_tys
    }

    pub fn is_persistent(&self) -> bool {
        self.is_persistent || self.is_public()
    }

    pub fn borrow_field_mut_api_at_offset(&self) -> Option<MemberCount> {
        match self.struct_api {
            Some(StructApiKind::BorrowFieldMut(offset)) => Some(offset),
            _ => None,
        }
    }

    /// If the caller expects a mutable field accessor, the resolved callee must declare the
    /// same field offset. The bytecode verifier's reference-safety analysis uses that offset
    /// to decide whether mutable borrows overlap.
    pub(crate) fn check_borrow_field_mut_expectation(
        &self,
        expected_offset: Option<MemberCount>,
    ) -> PartialVMResult<()> {
        match expected_offset {
            Some(offset) if self.borrow_field_mut_api_at_offset() != Some(offset) => Err(
                PartialVMError::new(StatusCode::LINKER_ERROR).with_message(format!(
                    "imported function `{}` missing expected attributes",
                    self.name
                )),
            ),
            Some(_) | None => Ok(()),
        }
    }

    pub fn has_module_lock(&self) -> bool {
        self.has_module_reentrancy_lock
    }

    pub fn is_native(&self) -> bool {
        self.is_native
    }

    pub fn is_public(&self) -> bool {
        matches!(self.visibility, Visibility::Public)
    }

    pub fn is_pack_or_pack_variant(&self) -> bool {
        matches!(self.struct_api, Some(StructApiKind::Pack))
    }

    pub fn is_friend(&self) -> bool {
        matches!(self.visibility, Visibility::Friend)
    }

    pub fn is_private(&self) -> bool {
        matches!(self.visibility, Visibility::Private)
    }

    pub(crate) fn is_entry(&self) -> bool {
        self.is_entry
    }

    pub(crate) fn get_native(&self) -> PartialVMResult<&UnboxedNativeFunction> {
        self.native.as_deref().ok_or_else(|| {
            PartialVMError::new(StatusCode::MISSING_DEPENDENCY)
                .with_message(format!("Missing Native Function `{}`", self.name))
        })
    }
}

// A function instantiation. Refers to its handle by index, and type arguments are shared so that
// entries with the same signature do not each own a copy.
#[derive(Clone, Debug)]
pub(crate) struct FunctionInstantiation {
    pub(crate) handle: FunctionHandleIndex,
    pub(crate) instantiation: Arc<[Type]>,
    // Unique ID for type arg instantiation. If type arguments are non-generic, is set. For generic
    // type arguments kept not set.
    pub(crate) ty_args_id: Option<TypeVecId>,
}

#[derive(Clone, Debug)]
pub(crate) enum FunctionHandle {
    Local(Arc<Function>),
    Remote {
        module: ModuleId,
        name: Identifier,
        /// Field offset the bytecode verifier used to model a mutable field borrow, if any.
        /// Only `BorrowFieldMutable` relaxes reference safety in the caller, so the loader keeps
        /// the offset and the runtime checks it against the resolved callee at bind time.
        borrow_field_mut: Option<MemberCount>,
    },
}

impl FunctionHandle {
    pub(crate) fn new_remote(
        module: ModuleId,
        name: Identifier,
        attributes: &[FunctionAttribute],
    ) -> Self {
        // Use the first `BorrowFieldMutable` attribute to match reference safety analysis.
        let borrow_field_mut = attributes.iter().find_map(|attribute| match attribute {
            FunctionAttribute::BorrowFieldMutable(offset) => Some(*offset),
            FunctionAttribute::Persistent
            | FunctionAttribute::ModuleLock
            | FunctionAttribute::Pack
            | FunctionAttribute::PackVariant(_)
            | FunctionAttribute::Unpack
            | FunctionAttribute::UnpackVariant(_)
            | FunctionAttribute::TestVariant(_)
            | FunctionAttribute::BorrowFieldImmutable(_) => None,
        });
        Self::Remote {
            module,
            name,
            borrow_field_mut,
        }
    }
}
