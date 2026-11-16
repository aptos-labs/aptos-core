// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    config::VMConfig,
    native_functions::{NativeFunction, NativeFunctions},
    storage::{
        ty_tag_converter::{TypeTagCache, TypeTagConverter},
        verified_module_cache::{VerifierCacheKey, VERIFIED_MODULES_CACHE, VERIFIED_SCRIPTS_CACHE},
    },
    Module, Script,
};
use ambassador::delegatable_trait;
use bytes::Bytes;
use move_binary_format::{
    access::{ModuleAccess, ScriptAccess},
    check_complexity::{check_script_complexity, complexity_budget},
    errors::{verification_error, Location, PartialVMError, PartialVMResult, VMResult},
    file_format::{CompiledScript, StructFieldInformation, TableIndex},
    CompiledModule, IndexKind,
};
use move_bytecode_verifier::dependencies;
use move_core_types::{
    account_address::AccountAddress,
    identifier::{IdentStr, Identifier},
    language_storage::{ModuleId, TypeTag, MEM_MODULE_ID, OPTION_MODULE_ID},
    vm_status::{sub_status::unknown_invariant_violation::EPARANOID_FAILURE, StatusCode},
};
use move_vm_metrics::{Timer, VERIFIED_MODULE_CACHE_SIZE, VM_TIMER};
#[cfg(any(test, feature = "testing"))]
use move_vm_types::loaded_data::{
    runtime_types::StructIdentifier, struct_name_indexing::StructNameIndex,
};
use move_vm_types::{
    loaded_data::{runtime_types::Type, struct_name_indexing::StructNameIndexMap},
    module_id_interner::InternedModuleIdPool,
    ty_interner::InternedTypePool,
};
use std::sync::Arc;

const OPTION_MODULE_BYTES: &[u8] = include_bytes!("option.mv");
const MEM_MODULE_BYTES: &[u8] = include_bytes!("mem.mv");

/// [MoveVM] runtime environment encapsulating different configurations. Shared between the VM and
/// the code cache, possibly across multiple threads.
pub struct RuntimeEnvironment {
    /// Configuration for the VM. Contains information about enabled checks, verification,
    /// deserialization, etc.
    vm_config: VMConfig,
    /// All registered native functions in the current context (binary). When a verified [Module]
    /// is constructed, existing native functions are inlined in the module representation, so that
    /// the interpreter can call them directly.
    natives: NativeFunctions,
    /// Hash of the serialized verifier config. Used as part of the verified module cache key so
    /// that modules verified under one config are not treated as verified under a different config.
    verifier_config_hash: [u8; 32],

    /// Map from struct names to indices, to save on unnecessary cloning and reduce memory
    /// consumption. Used by all struct type creations in the VM and in code cache.
    ///
    /// SAFETY:
    ///   By itself, it is fine to index struct names even of non-successful module publishes. If
    ///   we cached some name, which was not published, it will stay in cache and will be used by
    ///   another republish. Since there is no other information other than index, even for structs
    ///   with different layouts it is fine to re-use the index.
    ///   We wrap the index map into an [Arc] so that on republishing these clones are cheap.
    struct_name_index_map: Arc<StructNameIndexMap>,

    /// Caches struct tags for instantiated types. This cache can be used concurrently and
    /// speculatively because type tag information does not change with module publishes.
    ty_tag_cache: Arc<TypeTagCache>,

    /// Pool of interned type representations. Same lifetime as struct index map.
    interned_ty_pool: Arc<InternedTypePool>,

    /// Pool of interned module ids.
    interned_module_id_pool: Arc<InternedModuleIdPool>,
}

impl RuntimeEnvironment {
    /// Creates a new runtime environment with native functions and default VM configurations. If
    /// there are duplicated natives, panics.
    pub fn new(
        natives: impl IntoIterator<Item = (AccountAddress, Identifier, Identifier, NativeFunction)>,
    ) -> Self {
        Self::new_for_move_third_party_tests(natives, true, true)
    }

    /// API to control the enum option feature flag depending on whether the caller is from aptos or not
    pub fn new_for_move_third_party_tests(
        natives: impl IntoIterator<Item = (AccountAddress, Identifier, Identifier, NativeFunction)>,
        enable_enum_option: bool,
        enable_framework_for_option: bool,
    ) -> Self {
        let vm_config = VMConfig {
            // Keep the paranoid mode on as we most likely want this for tests.
            paranoid_type_checks: true,
            enable_enum_option,
            enable_framework_for_option,
            ..VMConfig::default_for_test()
        };
        Self::new_with_config(natives, vm_config)
    }

    /// Creates a new runtime environment with native functions and VM configurations. If there are
    /// duplicated natives, panics.
    pub fn new_with_config(
        natives: impl IntoIterator<Item = (AccountAddress, Identifier, Identifier, NativeFunction)>,
        vm_config: VMConfig,
    ) -> Self {
        let natives = NativeFunctions::new(natives)
            .unwrap_or_else(|e| panic!("Failed to create native functions: {}", e));
        let verifier_config_hash = move_vm_types::sha3_256(
            &bcs::to_bytes(&vm_config.verifier_config)
                .expect("Verifier config must be serializable"),
        );
        Self {
            vm_config,
            natives,
            verifier_config_hash,
            struct_name_index_map: Arc::new(StructNameIndexMap::empty()),
            ty_tag_cache: Arc::new(TypeTagCache::empty()),
            interned_ty_pool: Arc::new(InternedTypePool::new()),
            interned_module_id_pool: Arc::new(InternedModuleIdPool::new()),
        }
    }

    /// Returns the config currently used by this runtime environment.
    pub fn vm_config(&self) -> &VMConfig {
        &self.vm_config
    }

    /// Returns the type pool for interning that is currently used by this runtime environment.
    pub fn ty_pool(&self) -> &InternedTypePool {
        &self.interned_ty_pool
    }

    pub fn module_id_pool(&self) -> &InternedModuleIdPool {
        &self.interned_module_id_pool
    }

    /// Returns the hash of the serialized verifier config. Used as part of the verified module
    /// cache key so that modules verified under one config are not treated as verified under a
    /// different config.
    pub fn verifier_config_hash(&self) -> &[u8; 32] {
        &self.verifier_config_hash
    }

    /// Enables delayed field optimization for this environment.
    pub fn enable_delayed_field_optimization(&mut self) {
        self.vm_config.delayed_field_optimization_enabled = true;
    }

    /// Creates a locally verified compiled script of the given serialized size by running:
    ///   1. Binary complexity check, if enabled,
    ///   2. Move bytecode verifier,
    ///   3. Verifier extension, if provided.
    ///
    /// `serialized_script_sha3_256` must be the SHA3-256 hash of the serialized
    /// script. It is used as the key for caching verification results.
    pub fn build_locally_verified_script(
        &self,
        compiled_script: Arc<CompiledScript>,
        script_size: usize,
        serialized_script_sha3_256: &[u8; 32],
    ) -> VMResult<LocallyVerifiedScript> {
        // Runs outside the verification cache because the cache key does not
        // cover whether the check is enabled.
        if self.vm_config.enable_script_complexity_check {
            check_script_complexity(&compiled_script, complexity_budget(script_size))
                .map_err(|err| err.finish(Location::Script))?;
        }
        let cache_key =
            VerifierCacheKey::new(*serialized_script_sha3_256, self.verifier_config_hash);
        if !VERIFIED_SCRIPTS_CACHE.contains(&cache_key) {
            move_bytecode_verifier::verify_script_with_config(
                &self.vm_config().verifier_config,
                compiled_script.as_ref(),
            )?;
            VERIFIED_SCRIPTS_CACHE.put(cache_key);
        }
        Ok(LocallyVerifiedScript(compiled_script))
    }

    /// Creates a verified script by running dependency verification pass over locally verified
    /// script. The caller must provide verified module dependencies.
    pub fn build_verified_script(
        &self,
        locally_verified_script: LocallyVerifiedScript,
        immediate_dependencies: &[Arc<Module>],
    ) -> VMResult<Script> {
        dependencies::verify_script(
            &self.vm_config.verifier_config,
            locally_verified_script.0.as_ref(),
            immediate_dependencies
                .iter()
                .map(|module| module.as_ref().as_ref()),
        )?;
        Script::new(
            locally_verified_script.0,
            self.struct_name_index_map(),
            self.ty_pool(),
            self.module_id_pool(),
        )
        .map_err(|err| err.finish(Location::Script))
    }

    /// Creates a locally verified compiled module by running:
    ///   1. Move bytecode verifier,
    ///   2. Verifier extension, if provided.
    pub fn build_locally_verified_module(
        &self,
        compiled_module: Arc<CompiledModule>,
        module_size: usize,
        module_hash: &[u8; 32],
    ) -> VMResult<LocallyVerifiedModule> {
        // Combine module hash with verifier config hash so that modules verified under one
        // config are not treated as verified under a different config. This prevents a race
        // condition in concurrent replay where threads spanning an epoch boundary with a
        // verifier config change could skip verification.
        let cache_key = VerifierCacheKey::new(*module_hash, self.verifier_config_hash);
        if !VERIFIED_MODULES_CACHE.contains(&cache_key) {
            let _timer =
                VM_TIMER.timer_with_label("move_bytecode_verifier::verify_module_with_config");

            // For regular execution, we cache already verified modules. Note that this even caches
            // verification for the published modules. This should be ok because as long as the
            // hash is the same, the deployed bytecode and any dependencies are the same, and so
            // the cached verification result can be used.
            move_bytecode_verifier::verify_module_with_config(
                &self.vm_config().verifier_config,
                compiled_module.as_ref(),
            )?;
            check_natives(compiled_module.as_ref())?;
            VERIFIED_MODULES_CACHE.put(cache_key);
        }

        Ok(LocallyVerifiedModule(compiled_module, module_size))
    }

    /// Creates a verified module by running dependency verification pass for a locally verified
    /// module. The caller must provide verified module dependencies.
    pub(crate) fn build_verified_module_with_linking_checks(
        &self,
        locally_verified_module: LocallyVerifiedModule,
        immediate_dependencies: &[Arc<Module>],
    ) -> VMResult<Module> {
        dependencies::verify_module(
            &self.vm_config.verifier_config,
            locally_verified_module.0.as_ref(),
            immediate_dependencies
                .iter()
                .map(|module| module.as_ref().as_ref()),
        )?;
        let result = Module::new(
            &self.natives,
            locally_verified_module.1,
            locally_verified_module.0,
            self.struct_name_index_map(),
            self.ty_pool(),
            self.module_id_pool(),
        );

        // Note: loader V1 implementation does not set locations for this error.
        result.map_err(|e| e.finish(Location::Undefined))
    }

    /// Creates a verified module for a locally verified module. Does not perform linking checks
    /// for module's verified dependencies.
    pub(crate) fn build_verified_module_skip_linking_checks(
        &self,
        locally_verified_module: LocallyVerifiedModule,
    ) -> VMResult<Module> {
        Module::new(
            &self.natives,
            locally_verified_module.1,
            locally_verified_module.0,
            self.struct_name_index_map(),
            self.ty_pool(),
            self.module_id_pool(),
        )
        .map_err(|err| err.finish(Location::Undefined))
    }

    /// Deserializes bytes into a compiled module.
    pub fn deserialize_into_compiled_module(&self, bytes: &Bytes) -> VMResult<CompiledModule> {
        CompiledModule::deserialize_with_config(bytes, &self.vm_config().deserializer_config)
            .map_err(|err| {
                let msg = format!("Deserialization error: {:?}", err);
                PartialVMError::new(StatusCode::CODE_DESERIALIZATION_ERROR)
                    .with_message(msg)
                    .finish(Location::Undefined)
            })
    }

    /// Deserializes bytes into a compiled script.
    pub fn deserialize_into_script(&self, serialized_script: &[u8]) -> VMResult<CompiledScript> {
        CompiledScript::deserialize_with_config(
            serialized_script,
            &self.vm_config().deserializer_config,
        )
        .map_err(|err| {
            let msg = format!("[VM] deserializer for script returned error: {:?}", err);
            PartialVMError::new(StatusCode::CODE_DESERIALIZATION_ERROR)
                .with_message(msg)
                .finish(Location::Script)
        })
    }

    /// Returns an error is module's address and name do not match the expected values.
    #[cfg_attr(feature = "force-inline", inline(always))]
    pub fn paranoid_check_module_address_and_name(
        &self,
        module: &CompiledModule,
        expected_address: &AccountAddress,
        expected_module_name: &IdentStr,
    ) -> VMResult<()> {
        if self.vm_config().paranoid_type_checks {
            let actual_address = module.self_addr();
            let actual_module_name = module.self_name();
            if expected_address != actual_address || expected_module_name != actual_module_name {
                let msg = format!(
                    "Expected module {}::{}, but got {}::{}",
                    expected_address, expected_module_name, actual_address, actual_module_name
                );
                return Err(
                    PartialVMError::new(StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR)
                        .with_message(msg)
                        .with_sub_status(EPARANOID_FAILURE)
                        .finish(Location::Undefined),
                );
            }
        }
        Ok(())
    }

    /// Returns native functions available to this runtime.
    #[allow(dead_code)]
    pub(crate) fn natives(&self) -> &NativeFunctions {
        &self.natives
    }

    /// Returns the re-indexing map currently used by this runtime environment to remap struct
    /// identifiers into indices.
    pub fn struct_name_index_map(&self) -> &StructNameIndexMap {
        &self.struct_name_index_map
    }

    /// Returns the type tag cache used by this environment to store already constructed struct
    /// tags.
    pub fn ty_tag_cache(&self) -> &TypeTagCache {
        &self.ty_tag_cache
    }

    /// Returns the type tag for the given type. Construction of the tag can fail if it is too
    /// "complex": i.e., too deeply nested, or has large struct identifiers.
    pub fn ty_to_ty_tag(&self, ty: &Type) -> PartialVMResult<TypeTag> {
        let ty_tag_builder = TypeTagConverter::new(self);
        ty_tag_builder.ty_to_ty_tag(ty)
    }

    /// Canonical string of the type's tag. Deliberately not cached: `type_name` feeds
    /// `any::unpack`, so a wrong name would let bytes of one type be decoded as another. Callers
    /// charge per byte of the result, which covers the rendering.
    pub fn ty_to_canonical_string(&self, ty: &Type) -> PartialVMResult<String> {
        Ok(self.ty_to_ty_tag(ty)?.to_canonical_string())
    }

    /// If type is a (generic or non-generic) struct or enum, returns its name. Otherwise, returns
    /// [None].
    pub fn get_struct_name(&self, ty: &Type) -> PartialVMResult<Option<(ModuleId, Identifier)>> {
        use Type::*;

        let idx = match ty {
            Struct { idx, .. } => *idx,
            StructInstantiation(node) => node.idx(),
            Bool
            | U8
            | U16
            | U32
            | U64
            | U128
            | U256
            | I8
            | I16
            | I32
            | I64
            | I128
            | I256
            | Address
            | Signer
            | TyParam(_)
            | Vector(_)
            | Reference(_)
            | MutableReference(_)
            | Function { .. } => return Ok(None),
        };
        let struct_identifier = self.struct_name_index_map().idx_to_struct_name(idx)?;
        let (module, name) = struct_identifier.into_module_and_name();
        Ok(Some((module, name)))
    }

    /// Returns the size of the struct name re-indexing cache. Can be used to bound the size of the
    /// cache at block boundaries.
    pub fn struct_name_index_map_size(&self) -> PartialVMResult<usize> {
        self.struct_name_index_map.checked_len()
    }

    /// Flushes the struct name, type and type tag caches. Loaded modules hold struct name
    /// indices and interned type ids, so the module cache must be flushed with this, and never
    /// during execution (callers hold the module cache manager).
    pub fn flush_all_caches(&self) {
        self.ty_tag_cache.flush();
        self.struct_name_index_map.flush();
        self.interned_ty_pool.flush();
        self.interned_module_id_pool.flush();
    }

    /// Flushes the global verified module cache. Should be used when verifier configuration has
    /// changed.
    pub fn flush_verified_module_cache() {
        VERIFIED_MODULES_CACHE.flush();
    }

    /// Flushes the global verified script cache. Should be used when verifier configuration has
    /// changed.
    pub fn flush_verified_script_cache() {
        VERIFIED_SCRIPTS_CACHE.flush();
    }

    /// Logs the size of the verified module cache.
    pub fn log_verified_cache_size() {
        let size = VERIFIED_MODULES_CACHE.size();
        VERIFIED_MODULE_CACHE_SIZE.set(size as i64);
    }

    /// Test-only function to be able to populate [StructNameIndexMap] outside of this crate.
    #[cfg(any(test, feature = "testing"))]
    pub fn struct_name_to_idx_for_test(
        &self,
        struct_name: StructIdentifier,
    ) -> PartialVMResult<StructNameIndex> {
        self.struct_name_index_map.struct_name_to_idx(&struct_name)
    }

    /// Test-only function to be able to check cached struct names.
    #[cfg(any(test, feature = "testing"))]
    pub fn idx_to_struct_name_for_test(
        &self,
        idx: StructNameIndex,
    ) -> PartialVMResult<StructIdentifier> {
        self.struct_name_index_map.idx_to_struct_name(idx)
    }

    pub fn get_option_module_bytes(&self) -> Bytes {
        Bytes::from(OPTION_MODULE_BYTES.to_vec())
    }

    pub fn get_mem_module_bytes(&self) -> Bytes {
        Bytes::from(MEM_MODULE_BYTES.to_vec())
    }

    pub fn get_module_bytes_override(
        &self,
        addr: &AccountAddress,
        name: &IdentStr,
    ) -> Option<Bytes> {
        let enable_enum_option = self.vm_config().enable_enum_option;
        let enable_framework_for_option = self.vm_config().enable_framework_for_option;
        if !enable_framework_for_option && enable_enum_option {
            if addr == OPTION_MODULE_ID.address() && *name == *OPTION_MODULE_ID.name() {
                return Some(self.get_option_module_bytes());
            }
            if addr == MEM_MODULE_ID.address() && *name == *MEM_MODULE_ID.name() {
                return Some(self.get_mem_module_bytes());
            }
        }
        None
    }
}

impl Clone for RuntimeEnvironment {
    fn clone(&self) -> Self {
        Self {
            vm_config: self.vm_config.clone(),
            natives: self.natives.clone(),
            verifier_config_hash: self.verifier_config_hash,
            struct_name_index_map: Arc::clone(&self.struct_name_index_map),
            ty_tag_cache: Arc::clone(&self.ty_tag_cache),
            interned_ty_pool: Arc::clone(&self.interned_ty_pool),
            interned_module_id_pool: Arc::clone(&self.interned_module_id_pool),
        }
    }
}

/// Represents any type that contains a [RuntimeEnvironment].
#[delegatable_trait]
pub trait WithRuntimeEnvironment {
    fn runtime_environment(&self) -> &RuntimeEnvironment;
}

impl WithRuntimeEnvironment for RuntimeEnvironment {
    fn runtime_environment(&self) -> &RuntimeEnvironment {
        self
    }
}

///Compiled module that passed local bytecode verification, but not the linking checks yet for its
/// dependencies. Also carries module size in bytes.
pub struct LocallyVerifiedModule(Arc<CompiledModule>, usize);

impl LocallyVerifiedModule {
    pub fn immediate_dependencies_iter(
        &self,
    ) -> impl DoubleEndedIterator<Item = (&AccountAddress, &IdentStr)> {
        self.0.immediate_dependencies_iter()
    }
}

/// Compiled script that passed local bytecode verification, but not the linking checks.
pub struct LocallyVerifiedScript(Arc<CompiledScript>);

impl LocallyVerifiedScript {
    pub fn immediate_dependencies_iter(
        &self,
    ) -> impl DoubleEndedIterator<Item = (&AccountAddress, &IdentStr)> {
        self.0.immediate_dependencies_iter()
    }
}

fn check_natives(module: &CompiledModule) -> VMResult<()> {
    // TODO: fix check and error code if we leave something around for native structs.
    // For now this generates the only error test cases care about...
    for (idx, struct_def) in module.struct_defs().iter().enumerate() {
        if struct_def.field_information == StructFieldInformation::Native {
            return Err(verification_error(
                StatusCode::MISSING_DEPENDENCY,
                IndexKind::FunctionHandle,
                idx as TableIndex,
            )
            .finish(Location::Module(module.self_id())));
        }
    }
    Ok(())
}

// The verifier cache is always empty if disabled, e.g., when features are unified with the
// integration tests.
#[cfg(all(test, not(feature = "disable_verifier_cache")))]
mod test {
    use super::*;
    use move_binary_format::file_format::{empty_script, Bytecode};
    use move_bytecode_verifier::VerifierConfig;

    #[test]
    fn test_verified_scripts_cache() {
        // Unique hash so that no other test uses the same cache entry.
        let hash = [0xAB; 32];
        let environment = RuntimeEnvironment::new(vec![]);
        let key = VerifierCacheKey::new(hash, *environment.verifier_config_hash());
        assert!(!VERIFIED_SCRIPTS_CACHE.contains(&key));

        // The base complexity budget covers the scripts below, so their size does not matter.
        let size = 0;
        let script = Arc::new(empty_script());
        assert!(environment
            .build_locally_verified_script(script, size, &hash)
            .is_ok());
        assert!(VERIFIED_SCRIPTS_CACHE.contains(&key));

        // Verification is skipped for a cached hash, even if the script itself does not verify.
        let mut invalid_script = empty_script();
        invalid_script.code.code = vec![Bytecode::Pop, Bytecode::Ret];
        assert!(environment
            .build_locally_verified_script(Arc::new(invalid_script.clone()), size, &[0xCD; 32])
            .is_err());
        assert!(environment
            .build_locally_verified_script(Arc::new(invalid_script), size, &hash)
            .is_ok());

        // Scripts verified under a different config are not treated as verified.
        let other_environment = RuntimeEnvironment::new_with_config(vec![], VMConfig {
            verifier_config: VerifierConfig {
                max_loop_depth: Some(1),
                ..VerifierConfig::default()
            },
            ..VMConfig::default()
        });
        let other_key = VerifierCacheKey::new(hash, *other_environment.verifier_config_hash());
        assert!(!VERIFIED_SCRIPTS_CACHE.contains(&other_key));

        RuntimeEnvironment::flush_verified_script_cache();
        assert!(!VERIFIED_SCRIPTS_CACHE.contains(&key));
    }
}
