// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    check_dependencies_and_charge_gas,
    module_traversal::TraversalContext,
    storage::{
        dependencies_gas_charging::check_type_tag_dependencies_and_charge_gas,
        loader::traits::{
            FunctionDefinitionLoader, InstantiatedFunctionLoader, InstantiatedFunctionLoaderHelper,
            LegacyLoaderConfig, Loader, ModuleMetadataLoader, NativeModuleLoader, ScriptLoader,
            StructDefinitionLoader,
        },
    },
    Function, LoadedFunction, Module, ModuleStorage, RuntimeEnvironment, Script,
    WithRuntimeEnvironment,
};
use move_binary_format::{
    access::ScriptAccess,
    errors::{PartialVMError, PartialVMResult, VMResult},
    file_format::CompiledScript,
    CompiledModule,
};
use move_core_types::{
    account_address::AccountAddress,
    identifier::IdentStr,
    language_storage::{ModuleId, TypeTag},
    vm_status::StatusCode,
};
use move_vm_types::{
    code::{Code, ScriptCache},
    gas::DependencyGasMeter,
    loaded_data::{
        runtime_types::{StructType, Type},
        struct_name_indexing::StructNameIndex,
    },
    sha3_256,
};
use std::sync::Arc;

/// Eager loader implementation used prior to lazy loading. It uses eager module verification by
/// loading and verifying the transitive closure of module's dependencies and friends. The gas is
/// metered at "entrypoints" (entry function or a script, dynamic dispatch) for the whole closure
/// at once.
pub struct EagerLoader<'a, T> {
    module_storage: &'a T,
}

impl<'a, T> EagerLoader<'a, T>
where
    T: ModuleStorage,
{
    /// Returns a new eager loader.
    pub fn new(module_storage: &'a T) -> Self {
        Self { module_storage }
    }

    /// Converts a type tag into a runtime type. Can load struct definitions.
    fn unmetered_load_type(&self, tag: &TypeTag) -> PartialVMResult<Type> {
        self.runtime_environment()
            .vm_config()
            .ty_builder
            .create_ty(tag, |st| {
                self.module_storage
                    .unmetered_get_existing_eagerly_verified_module(&st.address, &st.module)
                    .and_then(|module| module.get_struct(&st.name))
                    .map_err(|err| err.to_partial())
            })
    }

    fn unmetered_get_function_definition(
        &self,
        module_id: &ModuleId,
        function_name: &IdentStr,
    ) -> VMResult<(Arc<Module>, Arc<Function>)> {
        self.module_storage
            .unmetered_get_existing_eagerly_verified_module(module_id.address(), module_id.name())
            .and_then(|module| {
                let function = module.get_function(function_name)?;
                Ok((module, function))
            })
    }
}

impl<'a, T> EagerLoader<'a, T>
where
    T: ModuleStorage
        + ScriptCache<Key = [u8; 32], Deserialized = CompiledScript, Verified = Script>,
{
    fn unmetered_verify_script(
        &self,
        deserialized_script: Arc<CompiledScript>,
        script_size: usize,
        hash: &[u8; 32],
        public_implies_persistent: bool,
    ) -> VMResult<Arc<Script>> {
        use Code::*;

        // TODO: remove the per-block script cache (and this gate) once `LinkPublicAsPersistent`
        // is enabled on mainnet. Caching the linked script is only sound once a compatible
        // upgrade can no longer make linking fail; until then, keeping the old behavior here
        // ensures upgrading to this binary does not change outcomes before the flag activates.
        if !public_implies_persistent {
            if let Some(Verified(script)) = self.module_storage.get_script(hash) {
                return Ok(script);
            }
        }

        let locally_verified_script = self.runtime_environment().build_locally_verified_script(
            deserialized_script,
            script_size,
            hash,
        )?;

        let immediate_dependencies = locally_verified_script
            .immediate_dependencies_iter()
            .map(|(addr, name)| {
                self.module_storage
                    .unmetered_get_existing_eagerly_verified_module(addr, name)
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
                .insert_verified_script(*hash, verified_script))
        }
    }
}

impl<'a, T> WithRuntimeEnvironment for EagerLoader<'a, T>
where
    T: ModuleStorage,
{
    fn runtime_environment(&self) -> &RuntimeEnvironment {
        self.module_storage.runtime_environment()
    }
}

impl<'a, T> StructDefinitionLoader for EagerLoader<'a, T>
where
    T: ModuleStorage,
{
    fn is_lazy_loading_enabled(&self) -> bool {
        debug_assert!(!self.runtime_environment().vm_config().enable_lazy_loading);
        false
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
        _gas_meter: &mut impl DependencyGasMeter,
        _traversal_context: &mut TraversalContext,
        idx: &StructNameIndex,
    ) -> PartialVMResult<Arc<StructType>> {
        let struct_name = self
            .runtime_environment()
            .struct_name_index_map()
            .idx_to_struct_name_ref(*idx)?;

        self.module_storage
            .unmetered_get_existing_eagerly_verified_module(
                struct_name.module().address(),
                struct_name.module().name(),
            )
            .and_then(|module| module.get_struct(struct_name.name().as_ident_str()))
            .map_err(|err| err.to_partial())
    }
}

impl<'a, T> FunctionDefinitionLoader for EagerLoader<'a, T>
where
    T: ModuleStorage,
{
    fn load_function_definition(
        &self,
        _gas_meter: &mut impl DependencyGasMeter,
        _traversal_context: &mut TraversalContext,
        module_id: &ModuleId,
        function_name: &IdentStr,
    ) -> VMResult<(Arc<Module>, Arc<Function>)> {
        self.unmetered_get_function_definition(module_id, function_name)
            .map_err(|err| {
                // Note: legacy loader implementation used this error, so we need to remap.
                PartialVMError::new(StatusCode::FUNCTION_RESOLUTION_FAILURE)
                    .with_message(format!(
                        "Module or function do not exist for {}::{}::{}",
                        module_id.address(),
                        module_id.name(),
                        function_name
                    ))
                    .finish(err.location().clone())
            })
    }
}

impl<'a, T> NativeModuleLoader for EagerLoader<'a, T>
where
    T: ModuleStorage,
{
    fn charge_native_result_load_module(
        &self,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        module_id: &ModuleId,
    ) -> PartialVMResult<()> {
        let arena_id = traversal_context
            .referenced_module_ids
            .alloc(module_id.clone());
        check_dependencies_and_charge_gas(self.module_storage, gas_meter, traversal_context, [(
            arena_id.address(),
            arena_id.name(),
        )])
        .map_err(|err| {
            err.to_partial().append_message_with_separator(
                '.',
                format!(
                    "Failed to charge transitive dependency for {}. Does this module exist?",
                    module_id
                ),
            )
        })?;
        Ok(())
    }
}

impl<'a, T> ModuleMetadataLoader for EagerLoader<'a, T>
where
    T: ModuleStorage,
{
    fn load_module_for_metadata(
        &self,
        _gas_meter: &mut impl DependencyGasMeter,
        _traversal_context: &mut TraversalContext,
        module_id: &ModuleId,
    ) -> PartialVMResult<Arc<CompiledModule>> {
        // Note:
        //   For backwards compatibility, metadata accesses were never metered.
        self.module_storage
            .unmetered_get_existing_deserialized_module(module_id.address(), module_id.name())
            .map_err(|err| err.to_partial())
    }
}

impl<'a, T> InstantiatedFunctionLoaderHelper for EagerLoader<'a, T>
where
    T: ModuleStorage,
{
    fn load_ty_arg(
        &self,
        _gas_meter: &mut impl DependencyGasMeter,
        _traversal_context: &mut TraversalContext,
        ty_arg: &TypeTag,
    ) -> PartialVMResult<Type> {
        self.unmetered_load_type(ty_arg)
    }
}

impl<'a, T> InstantiatedFunctionLoader for EagerLoader<'a, T>
where
    T: ModuleStorage,
{
    fn load_instantiated_function(
        &self,
        config: &LegacyLoaderConfig,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        module_id: &ModuleId,
        function_name: &IdentStr,
        ty_args: &[TypeTag],
    ) -> VMResult<LoadedFunction> {
        if config.charge_for_dependencies {
            // Charge gas for function code loading.
            let arena_id = traversal_context
                .referenced_module_ids
                .alloc(module_id.clone());
            check_dependencies_and_charge_gas(
                self.module_storage,
                gas_meter,
                traversal_context,
                [(arena_id.address(), arena_id.name())],
            )?;
        }

        if config.charge_for_ty_tag_dependencies {
            // Charge gas for code loading of modules used by type arguments.
            check_type_tag_dependencies_and_charge_gas(
                self.module_storage,
                gas_meter,
                traversal_context,
                ty_args,
            )?;
        }

        let (module, function) =
            self.unmetered_get_function_definition(module_id, function_name)?;

        self.build_instantiated_function(gas_meter, traversal_context, module, function, ty_args)
    }
}

impl<'a, T> Loader for EagerLoader<'a, T>
where
    T: ModuleStorage,
{
    fn unmetered_module_storage(&self) -> &dyn ModuleStorage {
        self.module_storage
    }
}

impl<'a, T> ScriptLoader for EagerLoader<'a, T>
where
    T: ModuleStorage
        + ScriptCache<Key = [u8; 32], Deserialized = CompiledScript, Verified = Script>,
{
    fn load_script(
        &self,
        config: &LegacyLoaderConfig,
        gas_meter: &mut impl DependencyGasMeter,
        traversal_context: &mut TraversalContext,
        serialized_script: &[u8],
        ty_args: &[TypeTag],
    ) -> VMResult<LoadedFunction> {
        let public_implies_persistent = self
            .runtime_environment()
            .vm_config()
            .verifier_config
            .public_implies_persistent;

        let hash = sha3_256(serialized_script);

        // TODO: remove the per-block script cache (and this gate) once `LinkPublicAsPersistent`
        // is enabled on mainnet.
        let cached_script = if public_implies_persistent {
            None
        } else {
            self.module_storage.get_script(&hash)
        };
        let deserialized_script = match cached_script {
            Some(script) => script.deserialized().clone(),
            None => {
                let deserialized_script = self
                    .runtime_environment()
                    .deserialize_into_script(serialized_script)?;
                if public_implies_persistent {
                    Arc::new(deserialized_script)
                } else {
                    self.module_storage
                        .insert_deserialized_script(hash, deserialized_script)
                }
            },
        };

        if config.charge_for_dependencies {
            let compiled_script = traversal_context
                .referenced_scripts
                .alloc(deserialized_script.clone());

            // TODO(Gas): Should we charge dependency gas for the script itself?
            check_dependencies_and_charge_gas(
                self.module_storage,
                gas_meter,
                traversal_context,
                compiled_script.immediate_dependencies_iter(),
            )?;
        }

        if config.charge_for_ty_tag_dependencies {
            check_type_tag_dependencies_and_charge_gas(
                self.module_storage,
                gas_meter,
                traversal_context,
                ty_args,
            )?;
        }

        let script = self.unmetered_verify_script(
            deserialized_script,
            serialized_script.len(),
            &hash,
            public_implies_persistent,
        )?;
        self.build_instantiated_script(gas_meter, traversal_context, script, ty_args)
    }
}
