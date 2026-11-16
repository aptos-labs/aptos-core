// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    module_traversal::TraversalContext,
    storage::loader::traits::{
        FunctionDefinitionLoader, InstantiatedFunctionLoader, InstantiatedFunctionLoaderHelper,
        LegacyLoaderConfig, Loader, ModuleMetadataLoader, NativeModuleLoader, ScriptLoader,
        StructDefinitionLoader,
    },
    Function, LayoutCacheEntry, LayoutCacheKey, LayoutWithDelayedFields, LoadedFunction, Module,
    ModuleStorage, RuntimeEnvironment, Script, WithRuntimeEnvironment,
};
use move_binary_format::{
    access::ScriptAccess,
    errors::{Location, PartialVMResult, VMResult},
    file_format::CompiledScript,
    CompiledModule,
};
use move_core_types::{
    account_address::AccountAddress,
    gas_algebra::NumBytes,
    identifier::IdentStr,
    language_storage::{ModuleId, TypeTag},
};
use move_vm_types::{
    code::{Code, ScriptCache},
    gas::{DependencyGasMeter, DependencyKind},
    loaded_data::{
        runtime_types::{StructType, Type},
        struct_name_indexing::StructNameIndex,
    },
    sha3_256,
};
use std::sync::Arc;

/// Loader implementation used after lazy loading is enabled. Every module access is metered
/// dynamically (if it is first access to a module with the current [TraversalContext], then gas is
/// charged). Module verification is lazy: there is no loading of transitive closure of module's
/// dependencies and friends when accessing a verified module, a function definition or a struct
/// definition.
pub struct LazyLoader<'a, T> {
    module_storage: &'a T,
}

impl<'a, T> LazyLoader<'a, T>
where
    T: ModuleStorage,
{
    /// Returns a new lazy loader.
    pub fn new(module_storage: &'a T) -> Self {
        Self { module_storage }
    }

    /// Charges gas for the module load if the module has not been loaded already.
    fn charge_module(
        &self,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        module_id: &ModuleId,
    ) -> PartialVMResult<()> {
        if traversal_context.visit_if_not_special_module_id(module_id) {
            let addr = module_id.address();
            let name = module_id.name();

            let size = self
                .module_storage
                .unmetered_get_existing_module_size(addr, name)
                .map_err(|err| err.to_partial())?;
            gas_meter.charge_dependency(
                DependencyKind::Existing,
                addr,
                name,
                NumBytes::new(size as u64),
            )?;
        }
        Ok(())
    }

    /// Loads a module, metering it and performing lazy verification (no loading of transitive
    /// dependencies).
    fn metered_load_module(
        &self,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        module_id: &ModuleId,
    ) -> VMResult<Arc<Module>> {
        self.charge_module(gas_meter, traversal_context, module_id)
            .map_err(|err| err.finish(Location::Undefined))?;
        self.module_storage
            .unmetered_get_existing_lazily_verified_module(module_id)
    }

    /// Converts a type tag into a runtime type, metering any loading of struct definitions.
    fn metered_load_type(
        &self,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        tag: &TypeTag,
    ) -> PartialVMResult<Type> {
        self.runtime_environment()
            .vm_config()
            .ty_builder
            .create_ty(tag, |st| {
                self.metered_load_module(
                    gas_meter,
                    traversal_context,
                    &ModuleId::new(st.address, st.module.to_owned()),
                )
                .and_then(|module| module.get_struct(&st.name))
                .map_err(|err| err.to_partial())
            })
    }
}

impl<'a, T> LazyLoader<'a, T>
where
    T: ModuleStorage
        + ScriptCache<Key = [u8; 32], Deserialized = CompiledScript, Verified = Script>,
{
    fn metered_verify_script(
        &self,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        serialized_script: &[u8],
    ) -> VMResult<Arc<Script>> {
        use Code::*;

        let public_implies_persistent = self
            .runtime_environment()
            .vm_config()
            .verifier_config
            .public_implies_persistent;

        let hash = sha3_256(serialized_script);

        // TODO: remove the per-block script cache (and this gate) once `LinkPublicAsPersistent`
        // is enabled on mainnet. Caching the linked script is only sound once a compatible
        // upgrade can no longer make linking fail; until then, keeping the old behavior here
        // ensures upgrading to this binary does not change outcomes before the flag activates.
        let cached_script = if public_implies_persistent {
            None
        } else {
            self.module_storage.get_script(&hash)
        };
        let deserialized_script = match cached_script {
            Some(Verified(script)) => {
                // Before returning early, meter modules because script might have been cached by
                // other thread.
                for (addr, name) in script.immediate_dependencies_iter() {
                    let module_id = ModuleId::new(*addr, name.to_owned());
                    self.charge_module(gas_meter, traversal_context, &module_id)
                        .map_err(|err| err.finish(Location::Undefined))?;
                }
                return Ok(script);
            },
            Some(Deserialized(deserialized_script)) => deserialized_script,
            None => self
                .runtime_environment()
                .deserialize_into_script(serialized_script)
                .map(Arc::new)?,
        };

        let locally_verified_script = self.runtime_environment().build_locally_verified_script(
            deserialized_script,
            serialized_script.len(),
            &hash,
        )?;

        let immediate_dependencies = locally_verified_script
            .immediate_dependencies_iter()
            .map(|(addr, name)| {
                let module_id = ModuleId::new(*addr, name.to_owned());
                self.metered_load_module(gas_meter, traversal_context, &module_id)
            })
            .collect::<VMResult<Vec<_>>>()?;

        let verified_script = self
            .runtime_environment()
            .build_verified_script(locally_verified_script, &immediate_dependencies)?;

        if public_implies_persistent {
            Ok(Arc::new(verified_script))
        } else {
            Ok(self
                .module_storage
                .insert_verified_script(hash, verified_script))
        }
    }
}

impl<'a, T> WithRuntimeEnvironment for LazyLoader<'a, T>
where
    T: ModuleStorage,
{
    fn runtime_environment(&self) -> &RuntimeEnvironment {
        self.module_storage.runtime_environment()
    }
}

impl<'a, T> StructDefinitionLoader for LazyLoader<'a, T>
where
    T: ModuleStorage,
{
    fn is_lazy_loading_enabled(&self) -> bool {
        debug_assert!(self.runtime_environment().vm_config().enable_lazy_loading);
        true
    }

    fn unmetered_get_module_hash_and_size(
        &self,
        address: &AccountAddress,
        module_name: &IdentStr,
    ) -> VMResult<([u8; 32], usize)> {
        self.module_storage
            .unmetered_get_existing_module_hash_and_size(address, module_name)
    }

    fn load_struct_definition(
        &self,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        idx: &StructNameIndex,
    ) -> PartialVMResult<Arc<StructType>> {
        let struct_name = self
            .runtime_environment()
            .struct_name_index_map()
            .idx_to_struct_name_ref(*idx)?;

        self.metered_load_module(gas_meter, traversal_context, struct_name.module())
            .and_then(|module| module.get_struct(struct_name.name()))
            .map_err(|err| err.to_partial())
    }

    fn load_layout_from_cache(
        &self,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        key: &LayoutCacheKey,
    ) -> Option<PartialVMResult<(LayoutWithDelayedFields, u64)>> {
        let entry = self.module_storage.get_struct_layout(key)?;
        let (layout, serialized_size, modules) = entry.unpack();

        let mut module_sizes = Vec::with_capacity(modules.iter().count());
        for (module_id, stored_hash) in modules.iter() {
            // If failed to get the module, treat as a cache miss.
            let (current_module_hash, current_size) = self
                .unmetered_get_module_hash_and_size(module_id.address(), module_id.name())
                .ok()?;

            // Validate that the module has not been republished since this layout was cached.
            if &current_module_hash != stored_hash {
                // Evict the stale entry so that subsequent readers can insert the correct one.
                // Treat as cache miss; caller will recompute with the current module version.
                //
                // Note that this check goes both ways: if the cached layout is new but the
                // reader's modules are still old, the entry will be evicted and the stale
                // layout will be re-inserted. This is no longer a correctness issue (each worker
                // always uses a layout consistent with its own module view) but transactions with
                // old vs new module versions will keep evicting each other's entries until one
                // side finishes. Since module publishing is rare and this only lasts for one
                // validation cycle, the temporary cache slowdown is acceptable.
                self.module_storage.remove_struct_layout(key);
                return None;
            }
            module_sizes.push((module_id, current_size));
        }

        // Gas-charge all defining modules. This is done in a separate loop after hash
        // validation above, so that we never charge gas for a stale cache hit that
        // will be discarded.
        for (module_id, size) in module_sizes {
            // Go over all modules for this layout, charging gas in exactly the same order as
            // they were traversed during layout construction, so gas charging should be exactly
            // the same as on the cache miss.
            if traversal_context.visit_if_not_special_module_id(module_id) {
                if let Err(err) = gas_meter.charge_dependency(
                    DependencyKind::Existing,
                    module_id.address(),
                    module_id.name(),
                    NumBytes::new(size as u64),
                ) {
                    return Some(Err(err));
                }
            }
        }
        Some(Ok((layout, serialized_size)))
    }

    fn store_layout_to_cache(
        &self,
        key: &LayoutCacheKey,
        entry: LayoutCacheEntry,
    ) -> PartialVMResult<()> {
        self.module_storage.store_struct_layout(key, entry)
    }
}

impl<'a, T> FunctionDefinitionLoader for LazyLoader<'a, T>
where
    T: ModuleStorage,
{
    fn load_function_definition(
        &self,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        module_id: &ModuleId,
        function_name: &IdentStr,
    ) -> VMResult<(Arc<Module>, Arc<Function>)> {
        let module = self.metered_load_module(gas_meter, traversal_context, module_id)?;
        let function = module.get_function(function_name)?;
        Ok((module, function))
    }
}

impl<'a, T> NativeModuleLoader for LazyLoader<'a, T>
where
    T: ModuleStorage,
{
    fn charge_native_result_load_module(
        &self,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        module_id: &ModuleId,
    ) -> PartialVMResult<()> {
        self.charge_module(gas_meter, traversal_context, module_id)?;
        Ok(())
    }
}

impl<'a, T> ModuleMetadataLoader for LazyLoader<'a, T>
where
    T: ModuleStorage,
{
    fn load_module_for_metadata(
        &self,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        module_id: &ModuleId,
    ) -> PartialVMResult<Arc<CompiledModule>> {
        self.charge_module(gas_meter, traversal_context, module_id)?;
        self.module_storage
            .unmetered_get_existing_deserialized_module(module_id.address(), module_id.name())
            .map_err(|err| err.to_partial())
    }
}

impl<'a, T> InstantiatedFunctionLoaderHelper for LazyLoader<'a, T>
where
    T: ModuleStorage,
{
    fn load_ty_arg(
        &self,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        ty_arg: &TypeTag,
    ) -> PartialVMResult<Type> {
        self.metered_load_type(gas_meter, traversal_context, ty_arg)
    }
}

impl<'a, T> InstantiatedFunctionLoader for LazyLoader<'a, T>
where
    T: ModuleStorage,
{
    fn load_instantiated_function(
        &self,
        // For lazy loading, not used!
        _config: &LegacyLoaderConfig,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        module_id: &ModuleId,
        function_name: &IdentStr,
        ty_args: &[TypeTag],
    ) -> VMResult<LoadedFunction> {
        let (module, function) =
            self.load_function_definition(gas_meter, traversal_context, module_id, function_name)?;

        self.build_instantiated_function(gas_meter, traversal_context, module, function, ty_args)
    }
}

impl<'a, T> Loader for LazyLoader<'a, T>
where
    T: ModuleStorage,
{
    fn unmetered_module_storage(&self) -> &dyn ModuleStorage {
        self.module_storage
    }
}

impl<'a, T> ScriptLoader for LazyLoader<'a, T>
where
    T: ModuleStorage
        + ScriptCache<Key = [u8; 32], Deserialized = CompiledScript, Verified = Script>,
{
    fn load_script(
        &self,
        // For lazy loading, config is a no-op.
        _config: &LegacyLoaderConfig,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        serialized_script: &[u8],
        ty_args: &[TypeTag],
    ) -> VMResult<LoadedFunction> {
        let script = self.metered_verify_script(gas_meter, traversal_context, serialized_script)?;
        self.build_instantiated_script(gas_meter, traversal_context, script, ty_args)
    }
}
