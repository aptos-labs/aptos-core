// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::chain_id::{ChainId, NamedChain};
use chrono::{DateTime, TimeZone, Timelike, Utc};
use chrono_tz::America::Los_Angeles;
use serde::Serialize;
use strum::{EnumCount, IntoEnumIterator};
use strum_macros::{EnumCount as EnumCountMacro, EnumIter};

/// NOTE: if you add a restriction e.g. for the bytecode verifier and want
/// to test whether testnet/mainnet is effected, you MUST define an override
/// to enable the flag during replay. By default, flags are not enabled in replay.
#[derive(Debug, EnumCountMacro, EnumIter, Clone, Copy, Eq, PartialEq)]
pub enum TimedFeatureFlag {
    // Was always enabled.
    _LimitTypeTagSize,
    // Enabled on mainnet, cannot be disabled.
    _ModuleComplexityCheck,
    EntryCompatibility,
    ChargeBytesForPrints,

    // Fixes the bug of table natives not tracking the memory usage of the global values they create.
    FixMemoryUsageTracking,
    // Was used to disable checking for captured option types. Feature is now permanently enabled.
    _DisabledCaptureOption,

    /// Fixes the bug that table natives double count the memory usage of the global values.
    FixTableNativesMemoryDoubleCounting,

    /// Enables depth checking for captured values when packing closures.
    /// This prevents deeply nested closure chains that could cause stack overflow.
    ClosureDepthCheck,

    /// Fixes handling of results in crypto algebra natives.
    FixCryptoAlgebraNativesResultHandling,

    /// Use the full transaction size (including authenticator) for gas checks
    /// instead of just the raw transaction size.
    UseFullTransactionSizeForGasCheck,

    /// Enables strict bounds in the production verifier config for struct definitions,
    /// struct variants, fields in struct, function definitions, and basic blocks in script.
    EnableStrictBoundsInProdConfig,

    /// Revise some bounds in prod config which have been established by previous configs.
    RevisedBoundsInProdConfig,

    /// If enabled, `bcs::constant_serialized_size` uses local cache to deduplicate traversals
    /// of same struct nodes, counting cache hits as 1 node instead of re-expanding its full
    /// subtree.
    ConstantSerializedSizeLocalCache,

    /// Reject publishing of v5 module bytecode. Publishing only; already-published modules keep
    /// loading and executing at any version.
    RejectV5ModulePublishing,

    /// If enabled, re-resolve a memoized closure when its defining module is
    /// republished within the same transaction, so it binds to the current
    /// module version instead of executing stale pre-upgrade code.
    RevalidateResolvedClosures,

    /// Charge `bcs::to_bytes` and `bcs::serialized_size` per input value node
    /// instead of only per output byte.
    MeterBcsByValueSize,

    /// Charge execution gas for value deserialization proportional to the
    /// produced value size.
    MeterValueNodesOnDeserialize,

    /// Include the cost of a closure's type arguments in its abstract value
    /// size, instead of charging a flat amount for any closure.
    MeterClosureTypeArguments,

    /// Charge closure packing per abstract value unit of the captured values,
    /// which the closure depth check traverses.
    MeterPackClosureCapturedValues,

    /// Requires variant field handles to list distinct variants that declare the field with
    /// the same type, so the verifier checks each borrow against one variant.
    UniformVariantFieldHandles,

    /// Include the serialized size of a closure's captured layouts in its
    /// abstract value size, since serialization writes them in full.
    MeterClosureCapturedLayouts,

    /// Bounds the types the bytecode verifier constructs during type-safety checking by the
    /// runtime's type size limits, checked before the types are materialized.
    BoundVerifierConstructedTypes,

    /// Checks scripts against the binary complexity budget before they are verified and loaded.
    ScriptComplexityCheck,
    /// Charge every struct variant and variant field instantiation in the module complexity
    /// check, not only those referenced from code.
    MeterVariantInstantiationTables,

    /// Linking treats every public function as persistent, as the runtime and the upgrade
    /// compatibility checks do.
    LinkPublicAsPersistent,
}

/// Representation of features that are gated by the block timestamps.
#[derive(Debug, Clone)]
enum TimedFeaturesImpl {
    OnNamedChain {
        named_chain: NamedChain,
        // Unix Epoch timestamp in microseconds.
        timestamp_micros: u64,
    },
    EnableAll,
}

#[derive(Debug, Clone, Serialize)]
pub enum TimedFeatureOverride {
    Replay,
    Testing,
    /// Used for comparison testing of Move VM V1 and MonoMove.
    VmComparison,
}

impl TimedFeatureOverride {
    #[allow(unused)]
    const fn get_override(&self, flag: TimedFeatureFlag) -> Option<bool> {
        use TimedFeatureFlag::*;
        use TimedFeatureOverride::*;

        match (self, flag) {
            // Add overrides for replay here.
            (Replay, _LimitTypeTagSize) => Some(true),
            (Replay, _ModuleComplexityCheck) => Some(true),
            // TODO: we may want to remove this before merging, but keep it for replay run.
            (Replay, UniformVariantFieldHandles) => Some(true),
            // Add overrides for testing here.
            (Testing, EntryCompatibility) => Some(true),

            // For both, disables gas metering that was enabled by timed feature
            // flags. For comparison, those charges are enabled by the
            // appropriate gas feature version and can be programmatically set
            // to 0.
            (VmComparison, MeterBcsByValueSize) => Some(false),
            (VmComparison, MeterValueNodesOnDeserialize) => Some(false),

            // Exhaustive over flags so adding a new flag forces a decision.
            (
                _,
                _LimitTypeTagSize
                | _ModuleComplexityCheck
                | EntryCompatibility
                | ChargeBytesForPrints
                | FixMemoryUsageTracking
                | _DisabledCaptureOption
                | FixTableNativesMemoryDoubleCounting
                | ClosureDepthCheck
                | FixCryptoAlgebraNativesResultHandling
                | UseFullTransactionSizeForGasCheck
                | EnableStrictBoundsInProdConfig
                | RevisedBoundsInProdConfig
                | ConstantSerializedSizeLocalCache
                | RejectV5ModulePublishing
                | RevalidateResolvedClosures
                | MeterBcsByValueSize
                | MeterValueNodesOnDeserialize
                | MeterClosureTypeArguments
                | MeterPackClosureCapturedValues
                | UniformVariantFieldHandles
                | MeterClosureCapturedLayouts
                | BoundVerifierConstructedTypes
                | ScriptComplexityCheck
                | MeterVariantInstantiationTables
                | LinkPublicAsPersistent,
            ) => None,
        }
    }
}

const BEGINNING_OF_TIME: DateTime<Utc> = DateTime::UNIX_EPOCH;

impl TimedFeatureFlag {
    /// Returns the activation time of the feature on the given chain.
    pub fn activation_time_on(&self, chain_id: &NamedChain) -> DateTime<Utc> {
        use NamedChain::*;
        use TimedFeatureFlag::*;

        match (self, chain_id) {
            // Note: These have been enabled since the start due to a bug.
            (_LimitTypeTagSize, TESTNET) => BEGINNING_OF_TIME,
            (_LimitTypeTagSize, MAINNET) => BEGINNING_OF_TIME,

            (_ModuleComplexityCheck, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2024, 6, 25, 16, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (_ModuleComplexityCheck, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2024, 7, 3, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            (EntryCompatibility, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2024, 11, 6, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (EntryCompatibility, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2024, 11, 12, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // Note: Activation time set to 1 hour after the beginning of time
            //       so we can test the old and new behaviors in tests.
            (FixMemoryUsageTracking, TESTING) => BEGINNING_OF_TIME.with_hour(1).unwrap(),
            (FixMemoryUsageTracking, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2025, 3, 7, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (FixMemoryUsageTracking, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2025, 3, 11, 17, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            (ChargeBytesForPrints, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2025, 3, 7, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (ChargeBytesForPrints, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2025, 3, 11, 17, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (_DisabledCaptureOption, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2025, 9, 15, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            // For testing, time set to 1 hour after the beginning of time to test the old and new behaviors in tests.
            (_DisabledCaptureOption, TESTING) => BEGINNING_OF_TIME.with_hour(1).unwrap(),
            // For mainnet, always enable this feature.
            (_DisabledCaptureOption, MAINNET) => BEGINNING_OF_TIME,

            (FixTableNativesMemoryDoubleCounting, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2025, 10, 16, 17, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (FixTableNativesMemoryDoubleCounting, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2025, 10, 21, 10, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // Security fix: check depth of captured values when packing closures.
            (ClosureDepthCheck, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 2, 2, 22, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (ClosureDepthCheck, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 2, 9, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // For testing, time set to 1 hour after the beginning of time to test the old and new behaviors in tests.
            (FixCryptoAlgebraNativesResultHandling, TESTING) => {
                BEGINNING_OF_TIME.with_hour(1).unwrap()
            },
            (FixCryptoAlgebraNativesResultHandling, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 2, 2, 22, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (FixCryptoAlgebraNativesResultHandling, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 2, 9, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // Note: This is needed to allow forge to undergo a gated transition as well.
            (UseFullTransactionSizeForGasCheck, TESTING) => Los_Angeles
                .with_ymd_and_hms(2026, 2, 16, 10, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (UseFullTransactionSizeForGasCheck, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 2, 2, 22, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (UseFullTransactionSizeForGasCheck, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 2, 9, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            (EnableStrictBoundsInProdConfig, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 2, 25, 10, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (EnableStrictBoundsInProdConfig, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 2, 27, 10, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            (RevisedBoundsInProdConfig, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 3, 3, 21, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (RevisedBoundsInProdConfig, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 3, 5, 10, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            (ConstantSerializedSizeLocalCache, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 3, 11, 21, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (ConstantSerializedSizeLocalCache, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 3, 13, 10, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // Security hardening: ban publishing of v5 module bytecode.
            (RejectV5ModulePublishing, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 7, 24, 17, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (RejectV5ModulePublishing, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 7, 29, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            (RevalidateResolvedClosures, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 7, 22, 10, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (RevalidateResolvedClosures, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 7, 24, 10, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            (MeterBcsByValueSize, TESTING) => BEGINNING_OF_TIME.with_hour(1).unwrap(),
            (MeterBcsByValueSize, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 8, 4, 14, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (MeterBcsByValueSize, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 8, 6, 14, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // Note: Set to a future date so forge's framework-upgrade compat test runs
            // with this feature off, matching the pre-feature old image and avoiding a
            // fork (see UseFullTransactionSizeForGasCheck).
            (MeterValueNodesOnDeserialize, TESTING) => Los_Angeles
                .with_ymd_and_hms(2026, 8, 26, 14, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (MeterValueNodesOnDeserialize, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 8, 19, 14, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (MeterValueNodesOnDeserialize, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 8, 21, 14, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // Note: Set to a future date so forge's framework-upgrade compat test runs
            // with this feature off, matching the pre-feature old image and avoiding a
            // fork (see UseFullTransactionSizeForGasCheck).
            (MeterClosureTypeArguments, TESTING) => Los_Angeles
                .with_ymd_and_hms(2026, 9, 21, 23, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (MeterClosureTypeArguments, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 9, 16, 14, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (MeterClosureTypeArguments, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 9, 18, 14, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // Note: Set to a future date so forge's framework-upgrade compat test runs
            // with this feature off (see MeterClosureTypeArguments).
            (MeterPackClosureCapturedValues, TESTING) => Los_Angeles
                .with_ymd_and_hms(2026, 11, 9, 14, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (MeterPackClosureCapturedValues, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 10, 28, 18, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (MeterPackClosureCapturedValues, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 10, 31, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            (UniformVariantFieldHandles, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 10, 28, 18, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (UniformVariantFieldHandles, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 10, 31, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // Rolls out with MeterPackClosureCapturedValues.
            (MeterClosureCapturedLayouts, TESTING) => Los_Angeles
                .with_ymd_and_hms(2026, 11, 9, 14, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (MeterClosureCapturedLayouts, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 10, 28, 18, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (MeterClosureCapturedLayouts, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 10, 31, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // Note: Set to a future date so forge's framework-upgrade compat test runs
            // with this feature off (see MeterClosureTypeArguments).
            (BoundVerifierConstructedTypes, TESTING) => Los_Angeles
                .with_ymd_and_hms(2026, 12, 31, 10, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (BoundVerifierConstructedTypes, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 12, 17, 18, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (BoundVerifierConstructedTypes, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 12, 22, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // Without a date, TESTING enables this from genesis. On a network where only some
            // validators run a release with the check, they would then disagree on scripts over
            // the budget.
            (ScriptComplexityCheck, TESTING) => Los_Angeles
                .with_ymd_and_hms(2026, 12, 31, 14, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (ScriptComplexityCheck, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 12, 17, 18, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (ScriptComplexityCheck, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 12, 22, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // Without a date, TESTING enables this from genesis. On a network where only some
            // validators run a release with the check, they would then disagree on modules over
            // the budget.
            (MeterVariantInstantiationTables, TESTING) => Los_Angeles
                .with_ymd_and_hms(2026, 12, 31, 14, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (MeterVariantInstantiationTables, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 12, 17, 18, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (MeterVariantInstantiationTables, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 12, 22, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // For testing, time set to 1 hour after the beginning of time to test the old and new behaviors in tests.
            (LinkPublicAsPersistent, TESTING) => BEGINNING_OF_TIME.with_hour(1).unwrap(),
            (LinkPublicAsPersistent, TESTNET) => Los_Angeles
                .with_ymd_and_hms(2026, 12, 17, 18, 0, 0)
                .unwrap()
                .with_timezone(&Utc),
            (LinkPublicAsPersistent, MAINNET) => Los_Angeles
                .with_ymd_and_hms(2026, 12, 22, 12, 0, 0)
                .unwrap()
                .with_timezone(&Utc),

            // For chains other than testnet and mainnet, a timed feature is considered enabled from
            // the very beginning, if left unspecified.
            (_, TESTING | DEVNET | PREMAINNET) => BEGINNING_OF_TIME,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TimedFeaturesBuilder {
    inner: TimedFeaturesImpl,
    override_: Option<TimedFeatureOverride>,
}

impl TimedFeaturesBuilder {
    /// `timestamp_micros` is a Unix Epoch timestamp in microseconds.
    pub fn new(chain_id: ChainId, timestamp_micros: u64) -> Self {
        let inner = match NamedChain::from_chain_id(&chain_id) {
            Ok(named_chain) => TimedFeaturesImpl::OnNamedChain {
                named_chain,
                timestamp_micros,
            },
            Err(_) => TimedFeaturesImpl::EnableAll, // Unknown chain => enable all features by default.
        };
        Self {
            inner,
            override_: None,
        }
    }

    pub fn enable_all() -> Self {
        Self {
            inner: TimedFeaturesImpl::EnableAll,
            override_: None,
        }
    }

    pub fn with_override_profile(self, profile: TimedFeatureOverride) -> Self {
        Self {
            inner: self.inner,
            override_: Some(profile),
        }
    }

    /// Determine whether the given feature should be enabled or not.
    fn is_enabled(&self, flag: TimedFeatureFlag) -> bool {
        use TimedFeaturesImpl::*;

        if let Some(override_) = &self.override_ {
            if let Some(enabled) = override_.get_override(flag) {
                return enabled;
            }
        }

        match &self.inner {
            OnNamedChain {
                named_chain,
                timestamp_micros,
            } => {
                *timestamp_micros >= flag.activation_time_on(named_chain).timestamp_micros() as u64
            },
            EnableAll => true,
        }
    }

    pub fn build(self) -> TimedFeatures {
        let mut enabled = [false; TimedFeatureFlag::COUNT];
        for flag in TimedFeatureFlag::iter() {
            enabled[flag as usize] = self.is_enabled(flag)
        }

        TimedFeatures(enabled)
    }
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub struct TimedFeatures([bool; TimedFeatureFlag::COUNT]);

impl TimedFeatures {
    pub fn is_enabled(&self, flag: TimedFeatureFlag) -> bool {
        self.0[flag as usize]
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use claims::assert_ok;

    #[test]
    fn timed_features_override_is_serializable() {
        fn assert_index(value: TimedFeatureOverride, index: u8) {
            assert_eq!(assert_ok!(bcs::to_bytes(&value)), [index]);
        }

        assert_index(TimedFeatureOverride::Replay, 0);
        assert_index(TimedFeatureOverride::Testing, 1);
        assert_index(TimedFeatureOverride::VmComparison, 2);
    }

    #[test]
    fn test_micros_conversion() {
        use NamedChain::*;

        assert_eq!(
            Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0)
                .unwrap()
                .timestamp_micros(),
            1_704_067_200_000_000
        );

        assert_eq!(
            Utc.with_ymd_and_hms(2024, 11, 15, 0, 0, 0)
                .unwrap()
                .timestamp_micros(),
            1_731_628_800_000_000
        );

        assert_eq!(
            TimedFeatureFlag::_ModuleComplexityCheck
                .activation_time_on(&TESTNET)
                .timestamp_micros(),
            1_719_356_400_000_000
        );
        assert_eq!(
            TimedFeatureFlag::_ModuleComplexityCheck
                .activation_time_on(&MAINNET)
                .timestamp_micros(),
            1_720_033_200_000_000
        );

        assert_eq!(
            TimedFeatureFlag::EntryCompatibility
                .activation_time_on(&TESTNET)
                .timestamp_micros(),
            1_730_923_200_000_000
        );
        assert_eq!(
            TimedFeatureFlag::EntryCompatibility
                .activation_time_on(&MAINNET)
                .timestamp_micros(),
            1_731_441_600_000_000
        );
    }

    #[test]
    fn test_timed_features_activation() {
        use TimedFeatureFlag::*;
        let jan_1_2024_micros = Utc
            .with_ymd_and_hms(2024, 1, 1, 0, 0, 0)
            .unwrap()
            .timestamp_micros() as u64;
        let nov_15_2024_micros = Utc
            .with_ymd_and_hms(2024, 11, 15, 0, 0, 0)
            .unwrap()
            .timestamp_micros() as u64;

        // Check testnet on Jan 1, 2024.
        let testnet_jan_1_2024 = TimedFeaturesBuilder::new(ChainId::testnet(), jan_1_2024_micros);
        assert!(
            testnet_jan_1_2024.is_enabled(_LimitTypeTagSize),
            "LimitTypeTagSize should always be enabled"
        );
        assert!(
            !testnet_jan_1_2024.is_enabled(_ModuleComplexityCheck),
            "ModuleComplexityCheck should be disabled on Jan 1, 2024 on testnet"
        );
        assert!(
            !testnet_jan_1_2024.is_enabled(EntryCompatibility),
            "EntryCompatibility should be disabled on Jan 1, 2024 on testnet"
        );
        // Check testnet on Nov 15, 2024.
        let testnet_nov_15_2024 = TimedFeaturesBuilder::new(ChainId::testnet(), nov_15_2024_micros);
        assert!(
            testnet_nov_15_2024.is_enabled(_LimitTypeTagSize),
            "LimitTypeTagSize should always be enabled"
        );
        assert!(
            testnet_nov_15_2024.is_enabled(_ModuleComplexityCheck),
            "ModuleComplexityCheck should be enabled on Nov 15, 2024 on testnet"
        );
        assert!(
            testnet_nov_15_2024.is_enabled(EntryCompatibility),
            "EntryCompatibility should be enabled on Nov 15, 2024 on testnet"
        );
        // Check mainnet on Jan 1, 2024.
        let mainnet_jan_1_2024 = TimedFeaturesBuilder::new(ChainId::mainnet(), jan_1_2024_micros);
        assert!(
            mainnet_jan_1_2024.is_enabled(_LimitTypeTagSize),
            "LimitTypeTagSize should always be enabled"
        );
        assert!(
            !mainnet_jan_1_2024.is_enabled(_ModuleComplexityCheck),
            "ModuleComplexityCheck should be disabled on Jan 1, 2024 on mainnet"
        );
        assert!(
            !mainnet_jan_1_2024.is_enabled(EntryCompatibility),
            "EntryCompatibility should be disabled on Jan 1, 2024 on mainnet"
        );
        // Check mainnet on Nov 15, 2024.
        let mainnet_nov_15_2024 = TimedFeaturesBuilder::new(ChainId::mainnet(), nov_15_2024_micros);
        assert!(
            mainnet_nov_15_2024.is_enabled(_LimitTypeTagSize),
            "LimitTypeTagSize should always be enabled"
        );
        assert!(
            mainnet_nov_15_2024.is_enabled(_ModuleComplexityCheck),
            "ModuleComplexityCheck should be enabled on Nov 15, 2024 on mainnet"
        );
        assert!(
            mainnet_nov_15_2024.is_enabled(EntryCompatibility),
            "EntryCompatibility should be enabled on Nov 15, 2024 on mainnet"
        );
    }

    #[test]
    fn test_v1_49_hotfix_activation_times() {
        use TimedFeatureFlag::*;

        let flags = [
            MeterPackClosureCapturedValues,
            UniformVariantFieldHandles,
            MeterClosureCapturedLayouts,
        ];
        for (chain_id, activation_time) in [
            (ChainId::testnet(), (2026, 10, 28, 18)),
            (ChainId::mainnet(), (2026, 10, 31, 12)),
        ] {
            let activation_micros = Los_Angeles
                .with_ymd_and_hms(
                    activation_time.0,
                    activation_time.1,
                    activation_time.2,
                    activation_time.3,
                    0,
                    0,
                )
                .unwrap()
                .timestamp_micros() as u64;
            let before = TimedFeaturesBuilder::new(chain_id, activation_micros - 1);
            let at = TimedFeaturesBuilder::new(chain_id, activation_micros);

            for flag in flags {
                assert!(!before.is_enabled(flag), "{flag:?} activated early");
                assert!(at.is_enabled(flag), "{flag:?} did not activate on time");
            }
        }
    }

    #[test]
    fn test_v1_50_hotfix_activation_times() {
        use TimedFeatureFlag::*;

        let flags = [
            BoundVerifierConstructedTypes,
            ScriptComplexityCheck,
            MeterVariantInstantiationTables,
            LinkPublicAsPersistent,
        ];
        for (chain_id, activation_time) in [
            (ChainId::testnet(), (2026, 12, 17, 18)),
            (ChainId::mainnet(), (2026, 12, 22, 12)),
        ] {
            let activation_micros = Los_Angeles
                .with_ymd_and_hms(
                    activation_time.0,
                    activation_time.1,
                    activation_time.2,
                    activation_time.3,
                    0,
                    0,
                )
                .unwrap()
                .timestamp_micros() as u64;
            let before = TimedFeaturesBuilder::new(chain_id, activation_micros - 1);
            let at = TimedFeaturesBuilder::new(chain_id, activation_micros);

            for flag in flags {
                assert!(!before.is_enabled(flag), "{flag:?} activated early");
                assert!(at.is_enabled(flag), "{flag:?} did not activate on time");
            }
        }
    }

    #[test]
    fn test_v1_50_hotfix_flags_follow_chain_time_in_replay() {
        use TimedFeatureFlag::*;

        for flag in [
            BoundVerifierConstructedTypes,
            ScriptComplexityCheck,
            MeterVariantInstantiationTables,
            LinkPublicAsPersistent,
        ] {
            assert_eq!(TimedFeatureOverride::Replay.get_override(flag), None);
        }
    }
}
