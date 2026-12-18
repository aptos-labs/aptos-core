// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

/// Integer representing the latest gas feature version.
/// The general rule is that this should bumped exactly once after each release, provided there
/// exists some gas related changes. Such changes include:
///   - New gas parameters being added, removed or renamed
///   - Changing how gas is calculated in any way
///
/// Change log:
/// - V57 (`RELEASE_V1_51`):
///   - New `reflect.resolve_per_byte` parameter: `reflect::resolve` charges per byte of the
///     module and function names, and rejects names over the identifier size limit
///   - New `reflect.resolve_not_found` parameter: `reflect::resolve` charges it when the module
///     or function does not exist
///   - New `ml_dsa_44.base` and `ml_dsa_44.per_msg_byte_hashing` parameters for the
///     `ml_dsa_44::signature_verify_internal` native
/// - V56 (`RELEASE_V1_50_2_SLH_DSA`):
///   - Charge the new `txn.slh_dsa_sha2_128s.surcharge` parameter outside the execution limit
/// - V55 (`RELEASE_V1_50`):
///   - New `txn.high_limit_txn_excess_price_multiplier` parameter: transactions with a
///     staking-backed limits request pay this multiple of the gas price for execution and IO gas
///     used above the base limits
///   - New `txn.min_module_bytecode_version` parameter gating module publishing on a minimum
///     bytecode version
///   - Gas parameters for value graph traversal
///   - Charge closure packing per abstract value unit of the captured values
///   - Include the serialized size of a closure's captured layouts in its abstract value size
/// - V54 (`TESTNET_RESET_OCT_2026`; live on testnet since 2026-10-06, frozen):
///   - Raise the abstract value size of a closure from 40 to 200
///   - Include the cost of a closure's type arguments in its abstract value size
///   - Per-byte charges for `string::index_of` and `string::is_char_boundary`
///   - Gas for `transaction_context::is_orderless_txn` and `is_multisig_payload_txn`
///   - Gas for `init::get_caller_address_and_module_id` (lazy module initialization)
/// - V49:
///   - Count the closure function-type node towards type size and depth limits
/// - V48:
///   - TBA
/// - V47:
///   - TBA
/// - V46:
///    - Correct value for gas param `algebra.ark_bn254_fr_one`.
///    - Fix BN254 `Fr::one()` native to charge `algebra.ark_bn254_fr_one`.
/// - V45:
///    - New minimum price per gas unit parameter for higher-limit transactions
///    - Gas charging for encrypted transaction decryption
///    - Minimum gas unit price for encrypted transactions
/// - V41:
///    - Gas charging for SLH-DSA-SHA2-128s signature verification
/// - V31:
///    - Gas charging for modules used in type tags
/// - V22
///    - Gas parameters for enums
///    - Gas parameters for new native function `bcs::serialized_size`
/// - V21
///   - Fix type to type tag conversion in MoveVM
/// - V20
///   - Limits for bounding MoveVM type sizes
/// - V19
///   - Gas for aggregator_v2::is_at_least native function
/// - V18
///   - Separate limits for governance scripts
///   - Function info & dispatchable token gas params
/// - V17
///   - Gas for keyless
/// - V16
///   - IO Gas for the transaction itself and events in the transaction output
/// - V15
///   - Gas & limits for dependencies
/// - V14
///   - Gas for type creation
///   - Storage Fee: Make state bytes refundable and remove the per slot free quota, gated by flag REFUNDABLE_BYTES
/// - V13
///   (skipped due to testnet mis-operation)
/// - V12
///   - Added BN254 operations.
///   - IO gas change: 1. read bytes charged at 4KB intervals; 2. ignore free_write_bytes_quota
///   - aggregator v2 gas charges
/// - V11
///   - Ristretto255 natives (point cloning & double-scalar multiplication) and Bulletproofs natives
///   - Hard limit on the number of write ops per transaction
/// - V10
///   - Added generate_unique_address and get_txn_hash native functions
///   - Storage gas charges (excluding "storage fees") stop respecting the storage gas curves
/// - V9
///   - Accurate tracking of the cost of loading resource groups
/// - V8
///   - Added BLS12-381 operations.
/// - V7
///   - Native support for `exists<T>`
///   - New formulae for storage fees based on fixed APT costs
///   - Lower gas price (other than the newly introduced storage fees) by upping the scaling factor
/// - V6
///   - Added a new native function - blake2b_256.
/// - V5
///   - u16, u32, u256
///   - free_write_bytes_quota
///   - configurable ChangeSetConfigs
/// - V4
///   - Consider memory leaked for event natives
/// - V3
///   - Add memory quota
///   - Storage charges:
///     - Distinguish between new and existing resources
///     - One item write comes with 1K free bytes
///     - abort with STORAGE_WRITE_LIMIT_REACHED if WriteOps or Events are too large
/// - V2
///   - Table
///     - Fix the gas formula for loading resources so that they are consistent with other
///       global operations.
/// - V1
///   - TBA
pub const LATEST_GAS_FEATURE_VERSION: u64 = gas_feature_versions::RELEASE_V1_51;

pub mod gas_feature_versions {
    pub const RELEASE_V1_8: u64 = 11;
    pub const RELEASE_V1_9_SKIPPED: u64 = 12;
    pub const RELEASE_V1_9: u64 = 13;
    pub const RELEASE_V1_10: u64 = 15;
    pub const RELEASE_V1_11: u64 = 16;
    pub const RELEASE_V1_12: u64 = 17;
    pub const RELEASE_V1_13: u64 = 18;
    pub const RELEASE_V1_14: u64 = 19;
    pub const RELEASE_V1_15: u64 = 20;
    pub const RELEASE_V1_16: u64 = 21;
    pub const RELEASE_V1_18: u64 = 22;
    pub const RELEASE_V1_19: u64 = 23;
    pub const RELEASE_V1_20: u64 = 24;
    pub const RELEASE_V1_21: u64 = 25;
    pub const RELEASE_V1_22: u64 = 26;
    pub const RELEASE_V1_23: u64 = 27;
    pub const RELEASE_V1_24: u64 = 28;
    pub const RELEASE_V1_26: u64 = 30;
    pub const RELEASE_V1_27: u64 = 31;
    pub const RELEASE_V1_28: u64 = 32;
    pub const RELEASE_V1_29: u64 = 33;
    pub const RELEASE_V1_30: u64 = 34;
    pub const RELEASE_V1_31: u64 = 35;
    pub const RELEASE_V1_32: u64 = 36;
    pub const RELEASE_V1_33: u64 = 37;
    pub const RELEASE_V1_34: u64 = 38;
    pub const RELEASE_V1_35: u64 = 39;
    pub const RELEASE_V1_36: u64 = 40;
    pub const RELEASE_V1_37: u64 = 41;
    pub const RELEASE_V1_38: u64 = 42;
    pub const RELEASE_V1_39: u64 = 43;
    pub const RELEASE_V1_40: u64 = 44;
    pub const RELEASE_V1_41: u64 = 45;
    pub const RELEASE_V1_42: u64 = 46;
    pub const RELEASE_V1_43: u64 = 47;
    pub const RELEASE_V1_44: u64 = 48;
    pub const RELEASE_V1_45: u64 = 49;
    pub const RELEASE_V1_46: u64 = 50;
    pub const RELEASE_V1_47: u64 = 51;
    pub const RELEASE_V1_48: u64 = 52;
    pub const RELEASE_V1_49: u64 = 53;
    /// Version 54 was meant to be 1.50 but went live on testnet on 2026-10-06: the reset genesis
    /// (`aptos-networks/testnet-v2/genesis.blob`) was generated with a main-based CLI whose
    /// `LATEST_GAS_FEATURE_VERSION` was 54, while the framework came from the 1.49 branch. Testnet
    /// has executed at version 54 since, so it is a released version: the set of keys gated at
    /// `TESTNET_RESET_OCT_2026..` and the code paths behind it are frozen. Anything newer goes
    /// under `RELEASE_V1_50`.
    pub const TESTNET_RESET_OCT_2026: u64 = 54;
    pub const RELEASE_V1_50: u64 = 55;
    pub const RELEASE_V1_50_2_SLH_DSA: u64 = 56;
    pub const RELEASE_V1_51: u64 = 57;
}
