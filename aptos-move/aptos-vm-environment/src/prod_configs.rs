// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

pub use aptos_gas_schedule::LATEST_GAS_FEATURE_VERSION;
use aptos_gas_schedule::{
    gas_feature_versions::{
        RELEASE_V1_15, RELEASE_V1_30, RELEASE_V1_34, RELEASE_V1_38, RELEASE_V1_41, RELEASE_V1_42,
        RELEASE_V1_45, RELEASE_V1_49, RELEASE_V1_50, TESTNET_RESET_OCT_2026,
    },
    AptosGasParameters,
};
use aptos_types::{
    chain_id::ChainId,
    on_chain_config::{
        randomness_api_v0_config::{AllowCustomMaxGasFlag, RequiredGasDeposit},
        FeatureFlag, Features, OnChainConfig, TimedFeatureFlag, TimedFeatureOverride,
        TimedFeatures,
    },
    state_store::StateView,
};
use move_binary_format::deserializer::DeserializerConfig;
use move_bytecode_verifier::{verifier::VerificationScope, VerifierConfig};
use move_vm_runtime::config::VMConfig;
use move_vm_types::{
    loaded_data::runtime_types::TypeBuilder, values::DEFAULT_MAX_VM_VALUE_NESTED_DEPTH,
};
use once_cell::sync::OnceCell;
use std::sync::OnceLock;

static PARANOID_TYPE_CHECKS: OnceCell<bool> = OnceCell::new();
static PARANOID_REF_CHECKS: OnceCell<bool> = OnceCell::new();

/// Controls when additional checks (such as paranoid type checks) are performed. If set to true,
/// the trace may be collected during execution and Block-STM may perform the checks during post
/// commit processing once (instead of for every speculative execution). Note that there are other
/// factors that influence if checks are done async, such as block size, available workers, etc. If
/// not set - always performs the checks in-place at runtime.
static ASYNC_RUNTIME_CHECKS: OnceCell<bool> = OnceCell::new();
static TIMED_FEATURE_OVERRIDE: OnceCell<TimedFeatureOverride> = OnceCell::new();

/// Controls whether debugging is enabled. This is thread safe.
static DEBUGGING_ENABLED: OnceLock<bool> = OnceLock::new();

/// If enabled, types layouts are cached in a global long-living cache. Caches ensure the behavior
/// is the same as without caches, and so, using node config suffices.
static LAYOUT_CACHES: OnceCell<bool> = OnceCell::new();

/// Set the paranoid type check flag.
pub fn set_paranoid_type_checks(enable: bool) {
    PARANOID_TYPE_CHECKS.set(enable).ok();
}

/// Returns the paranoid type check flag if already set, and true otherwise.
pub fn get_paranoid_type_checks() -> bool {
    PARANOID_TYPE_CHECKS.get().cloned().unwrap_or(true)
}

/// Sets the async check flag.
pub fn set_async_runtime_checks(enable: bool) {
    ASYNC_RUNTIME_CHECKS.set(enable).ok();
}

/// Returns the async check flag if already set, and false otherwise.
pub fn get_async_runtime_checks() -> bool {
    ASYNC_RUNTIME_CHECKS.get().cloned().unwrap_or(false)
}

/// Set the paranoid reference check flag.
pub fn set_paranoid_ref_checks(enable: bool) {
    PARANOID_REF_CHECKS.set(enable).ok();
}

/// Returns the paranoid reference check flag if already set, and false otherwise.
pub fn get_paranoid_ref_checks() -> bool {
    PARANOID_REF_CHECKS.get().cloned().unwrap_or(false)
}

/// Set whether debugging is enabled. This can be called from multiple threads. If there
/// are multiple sets, all must have the same value. Notice that enabling debugging can
/// make execution slower.
pub fn set_debugging_enabled(enable: bool) {
    match DEBUGGING_ENABLED.set(enable) {
        Err(old) if old != enable => panic!(
            "tried to set \
        enable_debugging to {}, but was already set to {}",
            enable, old
        ),
        _ => {},
    }
}

/// Returns whether debugging is enabled. Only accessed privately to construct
/// VMConfig.
fn get_debugging_enabled() -> bool {
    DEBUGGING_ENABLED.get().cloned().unwrap_or(false)
}

/// Set the timed feature override.
pub fn set_timed_feature_override(profile: TimedFeatureOverride) {
    TIMED_FEATURE_OVERRIDE.set(profile).ok();
}

/// Returns the timed feature override, and [None] if not set.
pub fn get_timed_feature_override() -> Option<TimedFeatureOverride> {
    TIMED_FEATURE_OVERRIDE.get().cloned()
}

/// Set the layout cache flag.
pub fn set_layout_caches(enable: bool) {
    LAYOUT_CACHES.set(enable).ok();
}

/// Returns the layout cache flag if already set, and false otherwise.
pub fn get_layout_caches() -> bool {
    LAYOUT_CACHES.get().cloned().unwrap_or(false)
}

/// Returns [TypeBuilder] used by the Aptos blockchain in production.
pub fn aptos_prod_ty_builder(
    gas_feature_version: u64,
    features: &Features,
    gas_params: &AptosGasParameters,
) -> TypeBuilder {
    if gas_feature_version >= RELEASE_V1_15 {
        let max_ty_size = gas_params.vm.txn.max_ty_size;
        let max_ty_depth = gas_params.vm.txn.max_ty_depth;

        ty_builder_for(
            gas_feature_version,
            features,
            max_ty_size.into(),
            max_ty_depth.into(),
        )
    } else {
        aptos_default_ty_builder(gas_feature_version, features)
    }
}

/// Returns default [TypeBuilder], used only when:
///  1. Type size gas parameters are not yet in gas schedule (before 1.15).
///   2. No gas parameters are found on-chain.
pub fn aptos_default_ty_builder(gas_feature_version: u64, features: &Features) -> TypeBuilder {
    ty_builder_for(gas_feature_version, features, 128, 20)
}

/// Applies gas-version and feature gates consistently across production and default builders.
fn ty_builder_for(
    gas_feature_version: u64,
    features: &Features,
    max_ty_size: u64,
    max_ty_depth: u64,
) -> TypeBuilder {
    TypeBuilder::with_limits(
        max_ty_size,
        max_ty_depth,
        gas_feature_version >= RELEASE_V1_42,
        gas_feature_version >= RELEASE_V1_49,
        features.is_enabled(FeatureFlag::CHECK_FUNCTION_TYPE_ABILITIES),
    )
}

/// Returns [DeserializerConfig] used by the Aptos blockchain in production.
pub fn aptos_prod_deserializer_config(features: &Features) -> DeserializerConfig {
    DeserializerConfig::new(
        features.get_max_binary_format_version(),
        features.get_max_identifier_size(),
    )
}

/// Returns [VerifierConfig] used by the Aptos blockchain in production.
pub fn aptos_prod_verifier_config(
    gas_feature_version: u64,
    features: &Features,
    timed_features: &TimedFeatures,
) -> VerifierConfig {
    let sig_checker_v2_fix_script_ty_param_count =
        features.is_enabled(FeatureFlag::SIGNATURE_CHECKER_V2_SCRIPT_FIX);
    let sig_checker_v2_fix_function_signatures = gas_feature_version >= RELEASE_V1_34;
    let check_function_type_abilities =
        features.is_enabled(FeatureFlag::CHECK_FUNCTION_TYPE_ABILITIES);
    let check_phantom_params_behind_references =
        features.is_enabled(FeatureFlag::CHECK_PHANTOM_PARAMS_BEHIND_REFERENCES);
    let check_borrow_field_handle_shape =
        features.is_enabled(FeatureFlag::CHECK_BORROW_FIELD_HANDLE_SHAPE);
    let enable_enum_types = features.is_enabled(FeatureFlag::ENABLE_ENUM_TYPES);
    // Resource access control was never enabled and has been removed. Access specifiers
    // are permanently rejected by the verifier.
    let enable_resource_access_control = false;
    let enable_function_values = features.is_enabled(FeatureFlag::ENABLE_FUNCTION_VALUES);
    // Note: we reuse the `enable_function_values` flag to set various stricter limits on types.

    let strict_bounds = timed_features.is_enabled(TimedFeatureFlag::EnableStrictBoundsInProdConfig);
    let revised_bounds = timed_features.is_enabled(TimedFeatureFlag::RevisedBoundsInProdConfig);
    let uniform_variant_field_handles =
        timed_features.is_enabled(TimedFeatureFlag::UniformVariantFieldHandles);
    let bound_constructed_types =
        timed_features.is_enabled(TimedFeatureFlag::BoundVerifierConstructedTypes);
    let public_implies_persistent =
        timed_features.is_enabled(TimedFeatureFlag::LinkPublicAsPersistent);

    VerifierConfig {
        scope: VerificationScope::Everything,
        max_loop_depth: Some(5),
        max_generic_instantiation_length: Some(32),
        max_function_parameters: Some(128),
        max_basic_blocks: Some(1024),
        max_value_stack_size: 1024,
        max_type_nodes: if enable_function_values {
            Some(128)
        } else {
            Some(256)
        },
        max_push_size: Some(10000),
        max_struct_definitions: if strict_bounds {
            if revised_bounds {
                Some(1100)
            } else {
                Some(200)
            }
        } else {
            None
        },
        max_struct_variants: if strict_bounds {
            if revised_bounds {
                Some(127)
            } else {
                Some(64)
            }
        } else {
            None
        },
        max_fields_in_struct: if strict_bounds { Some(64) } else { None },
        max_function_definitions: if strict_bounds { Some(1000) } else { None },
        max_back_edges_per_function: None,
        max_back_edges_per_module: None,
        max_basic_blocks_in_script: if strict_bounds { Some(1024) } else { None },
        max_per_fun_meter_units: Some(1000 * 80000),
        max_per_mod_meter_units: Some(1000 * 80000),
        _use_signature_checker_v2: true,
        sig_checker_v2_fix_script_ty_param_count,
        sig_checker_v2_fix_function_signatures,
        check_function_type_abilities,
        check_phantom_params_behind_references,
        check_borrow_field_handle_shape,
        enable_enum_types,
        enable_resource_access_control,
        enable_function_values,
        max_function_return_values: if enable_function_values {
            Some(128)
        } else {
            None
        },
        max_type_depth: if enable_function_values {
            Some(20)
        } else {
            None
        },
        uniform_variant_field_handles,
        // Currently equal to the runtime's default type limits. Fixed rather than read from gas
        // parameters, so that changing those parameters does not change which published modules
        // verify.
        max_constructed_type_nodes: bound_constructed_types.then_some(128),
        max_constructed_type_depth: bound_constructed_types.then_some(20),
        public_implies_persistent,
    }
}

/// Returns [VMConfig] used by the Aptos blockchain in production, based on the set of feature
/// flags.
pub fn aptos_prod_vm_config(
    chain_id: ChainId,
    gas_feature_version: u64,
    features: &Features,
    timed_features: &TimedFeatures,
    ty_builder: TypeBuilder,
) -> VMConfig {
    let paranoid_type_checks = get_paranoid_type_checks();
    let paranoid_ref_checks = get_paranoid_ref_checks();
    let enable_layout_caches = get_layout_caches();
    let enable_debugging = get_debugging_enabled();

    let deserializer_config = aptos_prod_deserializer_config(features);
    let verifier_config = aptos_prod_verifier_config(gas_feature_version, features, timed_features);
    let enable_enum_option = features.is_enabled(FeatureFlag::ENABLE_ENUM_OPTION);
    let enable_framework_for_option = features.is_enabled(FeatureFlag::ENABLE_FRAMEWORK_FOR_OPTION);

    let layout_max_size = if gas_feature_version >= RELEASE_V1_30 {
        512
    } else {
        256
    };

    // Value runtime depth checks have been introduced together with function values and are only
    // enabled when the function values are enabled. Previously, checks were performed over types
    // to bound the value depth (checking the size of a packed struct type bounds the value), but
    // this no longer applies once function values are enabled. With function values, types can be
    // shallow while the value can be deeply nested, thanks to captured arguments not visible in a
    // type. Hence, depth checks have been adjusted to operate on values.
    let enable_depth_checks = features.is_enabled(FeatureFlag::ENABLE_FUNCTION_VALUES);
    let enable_closure_depth_check = timed_features.is_enabled(TimedFeatureFlag::ClosureDepthCheck);

    // Some feature gating was missed, so for native dynamic dispatch the feature is always on for
    // testnet after 1.38 release.
    let enable_function_caches = features.is_call_tree_and_instruction_vm_cache_enabled();
    let enable_function_caches_for_native_dynamic_dispatch =
        enable_function_caches || (chain_id.is_testnet() && gas_feature_version >= RELEASE_V1_38);

    let config = VMConfig {
        verifier_config,
        deserializer_config,
        paranoid_type_checks,
        legacy_check_invariant_in_swap_loc: false,
        // Note: if updating, make sure the constant is in-sync.
        max_value_nest_depth: Some(DEFAULT_MAX_VM_VALUE_NESTED_DEPTH),
        layout_max_size,
        layout_max_depth: 128,
        // 5000 limits type tag total size < 5000 bytes and < 50 nodes.
        type_max_cost: 5000,
        type_base_cost: 100,
        type_byte_cost: 1,
        // By default, do not use delayed field optimization. Instead, clients should enable it
        // manually where applicable.
        delayed_field_optimization_enabled: false,
        ty_builder,
        enable_function_caches,
        enable_lazy_loading: features.is_lazy_loading_enabled(),
        enable_depth_checks,
        optimize_trusted_code: features.is_trusted_code_enabled(),
        paranoid_ref_checks,
        enable_enum_option,
        enable_layout_caches,
        propagate_dependency_limit_error: gas_feature_version >= RELEASE_V1_38,
        enable_framework_for_option,
        enable_function_caches_for_native_dynamic_dispatch,
        enable_debugging,
        enable_closure_depth_check,
        enable_struct_layout_local_cache: gas_feature_version >= RELEASE_V1_41,
        check_depth_on_type_counts: gas_feature_version >= RELEASE_V1_41,
        enable_public_struct_args: features.is_enabled(FeatureFlag::PUBLIC_STRUCT_ENUM_ARGS),
        include_closure_mask_in_cmp: gas_feature_version >= RELEASE_V1_45,
        revalidate_resolved_closures: timed_features
            .is_enabled(TimedFeatureFlag::RevalidateResolvedClosures),
        // The gas version checks keep the on-chain parameters meaningful on a
        // chain where the timed feature never activated. Type-argument metering
        // went live with the testnet-reset version (54); captured-layout
        // metering is a 1.50 (55) parameter.
        meter_closure_ty_args: timed_features
            .is_enabled(TimedFeatureFlag::MeterClosureTypeArguments)
            || gas_feature_version >= TESTNET_RESET_OCT_2026,
        meter_closure_captured_layouts: timed_features
            .is_enabled(TimedFeatureFlag::MeterClosureCapturedLayouts)
            || gas_feature_version >= RELEASE_V1_50,
        enable_script_complexity_check: timed_features
            .is_enabled(TimedFeatureFlag::ScriptComplexityCheck),
    };

    // Note: if max_value_nest_depth changed, make sure the constant is in-sync. Do not remove this
    // assertion as it ensures the constant value is set correctly.
    assert_eq!(
        config.max_value_nest_depth,
        Some(DEFAULT_MAX_VM_VALUE_NESTED_DEPTH)
    );

    config
}

/// A collection of on-chain randomness API configs that VM needs to be aware of.
pub struct RandomnessConfig {
    pub randomness_api_v0_required_deposit: Option<u64>,
    pub allow_rand_contract_custom_max_gas: bool,
}

impl RandomnessConfig {
    /// Returns randomness config based on the current state.
    pub fn fetch(state_view: &impl StateView) -> Self {
        let randomness_api_v0_required_deposit = RequiredGasDeposit::fetch_config(state_view)
            .ok()
            .flatten()
            .unwrap_or_else(RequiredGasDeposit::default_if_missing)
            .gas_amount;
        let allow_rand_contract_custom_max_gas = AllowCustomMaxGasFlag::fetch_config(state_view)
            .ok()
            .flatten()
            .unwrap_or_else(AllowCustomMaxGasFlag::default_if_missing)
            .value;
        Self {
            randomness_api_v0_required_deposit,
            allow_rand_contract_custom_max_gas,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_gas_schedule::InitialGasSchedule;
    use aptos_types::on_chain_config::TimedFeaturesBuilder;

    /// Builds the production verifier config with runtime type limits that differ from the
    /// verifier's own.
    fn verifier_config_with(timed_features: &TimedFeatures) -> VerifierConfig {
        let features = Features::default();
        let ty_builder = ty_builder_for(LATEST_GAS_FEATURE_VERSION, &features, 64, 10);
        aptos_prod_vm_config(
            ChainId::mainnet(),
            LATEST_GAS_FEATURE_VERSION,
            &features,
            timed_features,
            ty_builder,
        )
        .verifier_config
    }

    #[test]
    fn constructed_type_bounds_follow_flag_not_runtime_limits() {
        let before_activation = TimedFeaturesBuilder::new(ChainId::mainnet(), 0).build();
        let config = verifier_config_with(&before_activation);
        assert_eq!(config.max_constructed_type_nodes, None);
        assert_eq!(config.max_constructed_type_depth, None);

        let after_activation = TimedFeaturesBuilder::enable_all().build();
        let config = verifier_config_with(&after_activation);
        assert_eq!(config.max_constructed_type_nodes, Some(128));
        assert_eq!(config.max_constructed_type_depth, Some(20));
    }

    /// Fails if the default runtime type limits change, so that the verifier's fixed limits are
    /// revisited with them.
    #[test]
    fn constructed_type_bounds_match_default_runtime_limits() {
        let txn_params = AptosGasParameters::initial().vm.txn;
        let to_usize = |limit: u64| usize::try_from(limit).expect("type limit fits in usize");

        let config = verifier_config_with(&TimedFeaturesBuilder::enable_all().build());
        assert_eq!(
            config.max_constructed_type_nodes,
            Some(to_usize(txn_params.max_ty_size.into()))
        );
        assert_eq!(
            config.max_constructed_type_depth,
            Some(to_usize(txn_params.max_ty_depth.into()))
        );
    }
}
