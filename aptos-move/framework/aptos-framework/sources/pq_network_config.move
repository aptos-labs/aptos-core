/// Post-quantum networking public key registry for validators and VFNs.
///
/// Stored separately from `stake::ValidatorConfig` and `stake::ValidatorSet` so un-upgraded
/// nodes continue deserializing legacy `Vec<NetworkAddress>` BCS bytes without interruption.
module aptos_framework::pq_network_config {
    use std::error;
    use std::features;
    use std::vector;
    use aptos_std::table::{Self, Table};
    use aptos_framework::event;
    use aptos_framework::stake;
    use aptos_framework::system_addresses;

    friend aptos_framework::genesis;
    friend aptos_framework::reconfiguration;
    friend aptos_framework::reconfiguration_with_dkg;

    /// Cipher suite ID for hybrid X25519 + ML-KEM-768 (`AES-256-GCM`, `SHA-256`).
    const SUITE_X25519_MLKEM768: u16 = 1;
    /// Exact encapsulation key length for ML-KEM-768 (FIPS 203).
    const MLKEM768_PUBLIC_KEY_LEN: u64 = 1184;

    /// Cipher suite ID for hybrid X25519 + ML-KEM-1024 (`AES-256-GCM`, `SHA-256`).
    const SUITE_X25519_MLKEM1024: u16 = 2;
    /// Exact encapsulation key length for ML-KEM-1024 (FIPS 203).
    const MLKEM1024_PUBLIC_KEY_LEN: u64 = 1568;

    /// Maximum number of PQ public keys allowed per role (2 enables zero-downtime rotation).
    const MAX_KEYS_PER_ROLE: u64 = 2;

    /// Maximum total size (in bytes) of the entries in `ValidatorPqNetworkSet`. The set is a single
    /// resource, so it must stay below the 1 MiB limit per write op (with some slack for the vector
    /// lengths and the state key). Exceeding that limit would make epoch changes fail.
    const MAX_PQ_NETWORK_SET_BYTES: u64 = 1_040_000;
    /// Serialized size of a `ValidatorPqInfo` without keys (the address and two vector lengths).
    const PQ_INFO_BASE_BYTES: u64 = 34;
    /// Serialized size of a `PqNetworkPublicKey` besides the key (suite ID and vector length).
    const PQ_KEY_BASE_BYTES: u64 = 4;

    /// Feature flag `PQ_NETWORK_CONFIG` is not enabled.
    const EFEATURE_NOT_ENABLED: u64 = 1;
    /// `suite_ids` and `public_keys` vectors have mismatched lengths.
    const EMISMATCHED_VECTOR_LENGTHS: u64 = 2;
    /// More than `MAX_KEYS_PER_ROLE` keys provided for a single role.
    const ETOO_MANY_KEYS: u64 = 3;
    /// Unsupported post-quantum cipher suite ID.
    const EINVALID_SUITE_ID: u64 = 4;
    /// Public key byte length does not match the specified cipher suite.
    const EINVALID_KEY_LENGTH: u64 = 5;
    /// Duplicate `(suite_id, public_key)` entry within a role's key list.
    const EDUPLICATE_KEY: u64 = 6;
    /// Module has not been initialized at `@aptos_framework`.
    const ENOT_INITIALIZED: u64 = 7;

    /// Tagged post-quantum network public key (matches Rust `OnChainPqNetworkPublicKey`).
    struct PqNetworkPublicKey has copy, drop, store {
        suite_id: u16,
        public_key: vector<u8>,
    }

    /// Per-validator PQ public keys for validator and fullnode networks.
    struct ValidatorPqNetworkConfig has copy, drop, store {
        validator_pq_keys: vector<PqNetworkPublicKey>,
        fullnode_pq_keys: vector<PqNetworkPublicKey>,
    }

    /// Entry pairing a validator pool address with its PQ network config.
    struct ValidatorPqInfo has copy, drop, store {
        addr: address,
        config: ValidatorPqNetworkConfig,
    }

    /// Framework-owned table storing staged operator updates until the next epoch boundary.
    struct PendingValidatorPqConfigs has key {
        configs: Table<address, ValidatorPqNetworkConfig>,
    }

    /// Epoch-synchronized OnChainConfig stored at `@aptos_framework`.
    /// Read optionally by upgraded nodes alongside `stake::ValidatorSet`.
    struct ValidatorPqNetworkSet has key, copy, drop, store {
        active_validators: vector<ValidatorPqInfo>,
        pending_inactive: vector<ValidatorPqInfo>,
        pending_active: vector<ValidatorPqInfo>,
    }

    #[event]
    struct UpdatePqNetworkKeys has drop, store {
        pool_address: address,
        validator_pq_keys: vector<PqNetworkPublicKey>,
        fullnode_pq_keys: vector<PqNetworkPublicKey>,
    }

    /// Initialize `PendingValidatorPqConfigs` and `ValidatorPqNetworkSet` at `@aptos_framework`
    /// if not already present. Idempotent; called during genesis and epoch reconfiguration.
    public(friend) fun initialize_if_needed(framework: &signer) {
        system_addresses::assert_aptos_framework(framework);
        if (!exists<PendingValidatorPqConfigs>(@aptos_framework)) {
            move_to(
                framework,
                PendingValidatorPqConfigs {
                    configs: table::new(),
                },
            );
        };
        if (!exists<ValidatorPqNetworkSet>(@aptos_framework)) {
            move_to(
                framework,
                ValidatorPqNetworkSet {
                    active_validators: vector::empty(),
                    pending_inactive: vector::empty(),
                    pending_active: vector::empty(),
                },
            );
        };
    }

    /// Public initializer for governance proposals enabling `PQ_NETWORK_CONFIG` on existing chains.
    public fun initialize(framework: &signer) {
        initialize_if_needed(framework);
    }

    /// Update the post-quantum network public keys for `pool_address`.
    /// Takes effect on the next epoch boundary when `on_new_epoch` snapshots `ValidatorPqNetworkSet`.
    /// Passing empty vectors clears the validator's published PQ keys (clean rollback path).
    public entry fun update_pq_network_keys(
        operator: &signer,
        pool_address: address,
        validator_suite_ids: vector<u16>,
        validator_public_keys: vector<vector<u8>>,
        fullnode_suite_ids: vector<u16>,
        fullnode_public_keys: vector<vector<u8>>,
    ) acquires PendingValidatorPqConfigs {
        assert!(
            features::is_pq_network_config_enabled(),
            error::invalid_state(EFEATURE_NOT_ENABLED)
        );
        assert!(
            exists<PendingValidatorPqConfigs>(@aptos_framework),
            error::not_found(ENOT_INITIALIZED)
        );
        stake::assert_operator_and_validator_config(operator, pool_address);

        let validator_pq_keys = build_and_validate_keys(validator_suite_ids, validator_public_keys);
        let fullnode_pq_keys = build_and_validate_keys(fullnode_suite_ids, fullnode_public_keys);

        let pending = borrow_global_mut<PendingValidatorPqConfigs>(@aptos_framework);
        let config = ValidatorPqNetworkConfig {
            validator_pq_keys,
            fullnode_pq_keys,
        };
        if (pending.configs.contains(pool_address)) {
            *pending.configs.borrow_mut(pool_address) = config;
        } else {
            pending.configs.add(pool_address, config);
        };

        event::emit(UpdatePqNetworkKeys {
            pool_address,
            validator_pq_keys: config.validator_pq_keys,
            fullnode_pq_keys: config.fullnode_pq_keys,
        });
    }

    /// Snapshot published validator PQ configs into `ValidatorPqNetworkSet` at epoch boundary.
    /// If `PQ_NETWORK_CONFIG` is disabled via governance, clears `ValidatorPqNetworkSet` so
    /// disabling the feature flag acts as a one-epoch rollback kill switch.
    ///
    /// WARNING: nodes using the `require_hybrid` policy can't establish new connections once the set
    /// is cleared. They must be moved to `prefer_hybrid` or `classical_only` before the feature flag
    /// is disabled.
    ///
    /// Validators whose keys don't fit in `MAX_PQ_NETWORK_SET_BYTES` are left out of the set, and
    /// continue to use classical handshakes.
    public(friend) fun on_new_epoch() acquires PendingValidatorPqConfigs, ValidatorPqNetworkSet {
        if (!exists<ValidatorPqNetworkSet>(@aptos_framework)) {
            return
        };
        if (!features::is_pq_network_config_enabled()) {
            let pq_set = borrow_global_mut<ValidatorPqNetworkSet>(@aptos_framework);
            if (!pq_set.active_validators.is_empty()
                || !pq_set.pending_inactive.is_empty()
                || !pq_set.pending_active.is_empty()) {
                pq_set.active_validators = vector::empty();
                pq_set.pending_inactive = vector::empty();
                pq_set.pending_active = vector::empty();
            };
            return
        };
        if (!exists<PendingValidatorPqConfigs>(@aptos_framework)) {
            return
        };

        let (active_addrs, pending_inactive_addrs, pending_active_addrs) =
            stake::get_validator_set_addresses();
        let pending = borrow_global<PendingValidatorPqConfigs>(@aptos_framework);
        let pq_set = borrow_global_mut<ValidatorPqNetworkSet>(@aptos_framework);

        let (active, remaining_bytes) =
            collect_infos(&pending.configs, &active_addrs, MAX_PQ_NETWORK_SET_BYTES);
        let (pending_inactive, remaining_bytes) =
            collect_infos(&pending.configs, &pending_inactive_addrs, remaining_bytes);
        let (pending_active, _) =
            collect_infos(&pending.configs, &pending_active_addrs, remaining_bytes);
        pq_set.active_validators = active;
        pq_set.pending_inactive = pending_inactive;
        pq_set.pending_active = pending_active;
    }

    /// Returns the serialized size of the given keys (excluding the vector length).
    fun keys_size(keys: &vector<PqNetworkPublicKey>): u64 {
        let size = 0;
        keys.for_each_ref(|key| {
            size += PQ_KEY_BASE_BYTES + key.public_key.length();
        });
        size
    }

    /// Returns the published infos for the given validators, skipping those that don't fit in
    /// `remaining_bytes`, along with the number of bytes that are left.
    fun collect_infos(
        configs: &Table<address, ValidatorPqNetworkConfig>,
        addrs: &vector<address>,
        remaining_bytes: u64,
    ): (vector<ValidatorPqInfo>, u64) {
        let out = vector::empty<ValidatorPqInfo>();
        let len = addrs.length();
        let i = 0;
        while (i < len) {
            let addr = *addrs.borrow(i);
            if (configs.contains(addr)) {
                let cfg = *configs.borrow(addr);
                if (!cfg.validator_pq_keys.is_empty() || !cfg.fullnode_pq_keys.is_empty()) {
                    let size = PQ_INFO_BASE_BYTES
                        + keys_size(&cfg.validator_pq_keys)
                        + keys_size(&cfg.fullnode_pq_keys);
                    if (size <= remaining_bytes) {
                        remaining_bytes -= size;
                        out.push_back(ValidatorPqInfo { addr, config: cfg });
                    };
                };
            };
            i += 1;
        };
        (out, remaining_bytes)
    }

    fun build_and_validate_keys(
        suite_ids: vector<u16>,
        public_keys: vector<vector<u8>>,
    ): vector<PqNetworkPublicKey> {
        let len = suite_ids.length();
        assert!(
            len == public_keys.length(),
            error::invalid_argument(EMISMATCHED_VECTOR_LENGTHS)
        );
        assert!(len <= MAX_KEYS_PER_ROLE, error::invalid_argument(ETOO_MANY_KEYS));

        let keys = vector::empty<PqNetworkPublicKey>();
        let i = 0;
        while (i < len) {
            let suite_id = *suite_ids.borrow(i);
            let pk = *public_keys.borrow(i);
            let expected_len = expected_key_len(suite_id);
            assert!(
                pk.length() == expected_len,
                error::invalid_argument(EINVALID_KEY_LENGTH)
            );

            let entry = PqNetworkPublicKey {
                suite_id,
                public_key: pk,
            };
            // Reject duplicate entries within the same role.
            let j = 0;
            while (j < keys.length()) {
                assert!(
                    keys.borrow(j) != &entry,
                    error::invalid_argument(EDUPLICATE_KEY)
                );
                j += 1;
            };
            keys.push_back(entry);
            i += 1;
        };
        keys
    }

    fun expected_key_len(suite_id: u16): u64 {
        if (suite_id == SUITE_X25519_MLKEM768) {
            MLKEM768_PUBLIC_KEY_LEN
        } else if (suite_id == SUITE_X25519_MLKEM1024) {
            MLKEM1024_PUBLIC_KEY_LEN
        } else {
            abort error::invalid_argument(EINVALID_SUITE_ID)
        }
    }

    #[view]
    /// Return the current epoch's `ValidatorPqNetworkSet`.
    public fun get_validator_pq_network_set(): ValidatorPqNetworkSet acquires ValidatorPqNetworkSet {
        *borrow_global<ValidatorPqNetworkSet>(@aptos_framework)
    }

    #[test_only]
    public fun on_new_epoch_for_test() acquires PendingValidatorPqConfigs, ValidatorPqNetworkSet {
        on_new_epoch();
    }

    #[test_only]
    /// Returns the number of validators whose infos fit in `max_bytes`, and the remaining bytes.
    public fun collect_infos_for_test(
        addrs: vector<address>, max_bytes: u64
    ): (u64, u64) acquires PendingValidatorPqConfigs {
        let pending = borrow_global<PendingValidatorPqConfigs>(@aptos_framework);
        let (infos, remaining_bytes) = collect_infos(&pending.configs, &addrs, max_bytes);
        // The size accounting must match the actual serialized size (minus the outer vector length)
        assert!(std::bcs::to_bytes(&infos).length() == 1 + max_bytes - remaining_bytes, 0);
        (infos.length(), remaining_bytes)
    }

    #[test_only]
    public fun get_active_validator_count(): u64 acquires ValidatorPqNetworkSet {
        borrow_global<ValidatorPqNetworkSet>(@aptos_framework).active_validators.length()
    }

    #[test_only]
    public fun get_active_validator_info(idx: u64): (address, u64, u64) acquires ValidatorPqNetworkSet {
        let info = borrow_global<ValidatorPqNetworkSet>(@aptos_framework).active_validators.borrow(idx);
        (info.addr, info.config.validator_pq_keys.length(), info.config.fullnode_pq_keys.length())
    }

    #[test_only]
    public fun get_active_validator_suite_id(val_idx: u64, key_idx: u64): u16 acquires ValidatorPqNetworkSet {
        borrow_global<ValidatorPqNetworkSet>(@aptos_framework)
            .active_validators
            .borrow(val_idx)
            .config
            .validator_pq_keys
            .borrow(key_idx)
            .suite_id
    }
}
