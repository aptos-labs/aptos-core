spec aptos_framework::stake {
    /// <high-level-req>
    /// No.: 1
    /// Requirement: The validator set resource stores consensus information for each validator. The consensus scheme
    /// remains consistent across all validators within the set.
    /// Criticality: Low
    /// Implementation: The consensus_scheme attribute within ValidatorSet initializes with the value zero during the
    /// module's initialization and its value remains unchanged afterward.
    /// Enforcement: Formally verified by the data invariant of [high-level-req-1](ValidatorSet).
    ///
    /// No.: 2
    /// Requirement: The owner of a validator is immutable.
    /// Criticality: Low
    /// Implementation: During the initialization of a validator, the owner attribute becomes the signer's address. This
    /// assignment establishes the signer as the owner and controller of the validator entity. Subsequently, the owner
    /// attribute remains unchanged throughout the validator's lifespan, maintaining its assigned value without any
    /// modifications.
    /// Enforcement: Formally verified in the schema [high-level-req-2](ValidatorOwnerNoChange).
    ///
    /// No.: 3
    /// Requirement: The total staked value in the stake pool should remain constant, excluding operations related to
    /// adding and withdrawing.
    /// Criticality: Low
    /// Implementation: The total staked value (AptosCoin) of a stake pool is grouped by: active, inactive,
    /// pending_active, and pending_inactive. The stake value remains constant except during the execution of the
    /// add_stake_with_cap or withdraw_with_cap functions or on_new_epoch (which distributes the reward).
    /// Enforcement: Formally verified via the schema [high-level-req-3](StakedValueNochange) for unlock_with_cap,
    /// increase_lockup_with_cap, reactivate_stake_with_cap, set_operator_with_cap, set_delegated_voter_with_cap,
    /// rotate_consensus_key and update_network_and_fullnode_addresses, which include it. Audited for the other
    /// functions.
    ///
    /// No.: 4
    /// Requirement: During each epoch, the following operations should be consistently performed without aborting: rewards
    /// distribution, validator activation/deactivation, updates to validator sets and voting power, and renewal of
    /// lockups.
    /// Criticality: Low
    /// Implementation: The on_new_epoch function is triggered at each epoch boundary to perform distribution of the
    /// transaction fee, updates to active/inactive stakes, updates to pending active/inactive validators and adjusts
    /// voting power of the validators without aborting.
    /// Enforcement: Specified in [high-level-req-4](on_new_epoch), whose specification is not verified. Audited,
    /// including the state updates of the stake pool.
    /// </high-level-req>
    ///
    // -----------------
    // Global invariants
    // -----------------
    spec module {
        pragma verify = true;
        // The validator set should satisfy its desired invariant.
        invariant [suspendable] exists<ValidatorSet>(@aptos_framework) ==>
            validator_set_is_valid();
        // After genesis, `AptosCoinCapabilities`, `ValidatorPerformance` and `ValidatorSet` exist.
        invariant [suspendable] chain_status::is_operating() ==>
            exists<AptosCoinCapabilities>(@aptos_framework);
        invariant [suspendable] chain_status::is_operating() ==>
            exists<ValidatorPerformance>(@aptos_framework);
        invariant [suspendable] chain_status::is_operating() ==>
            exists<ValidatorSet>(@aptos_framework);

        // property 2: The owner of a validator remains immutable.
        apply ValidatorOwnerNoChange to *;

        apply ValidatorNotChangeDuringReconfig to * except on_new_epoch;
        apply StakePoolNotChangeDuringReconfig to * except on_new_epoch, update_stake_pool;

        // ghost variable
        global ghost_valid_perf: ValidatorPerformance;
        global ghost_proposer_idx: Option<u64>;
        global ghost_active_num: u64;
        global ghost_pending_inactive_num: u64;
    }

    // property 1: the validator set resource stores consensus information for each validator.
    // the consensus scheme remains consistent across all validators within the set.
    spec ValidatorSet {
        /// [high-level-req-1]
        invariant consensus_scheme == 0;
    }

    spec schema ValidatorNotChangeDuringReconfig {
        ensures (
            reconfiguration_state::spec_is_in_progress()
                && old(exists<ValidatorSet>(@aptos_framework))
        ) ==>
            old(global<ValidatorSet>(@aptos_framework))
                == global<ValidatorSet>(@aptos_framework);
    }

    spec schema StakePoolNotChangeDuringReconfig {
        // Explicit trigger: an inferred one matches every address term.
        ensures forall a: address {old(exists<StakePool>(a))} where old(exists<StakePool>(a)):
            reconfiguration_state::spec_is_in_progress() ==>
                (
                    old(global<StakePool>(a).pending_inactive)
                        == global<StakePool>(a).pending_inactive
                        && old(global<StakePool>(a).pending_active)
                            == global<StakePool>(a).pending_active
                        && old(global<StakePool>(a).inactive)
                            == global<StakePool>(a).inactive
                        && old(global<StakePool>(a).active)
                            == global<StakePool>(a).active
                );
    }

    spec schema ValidatorOwnerNoChange {
        /// [high-level-req-2]
        ensures forall addr: address where old(exists<OwnerCapability>(addr)):
            old(global<OwnerCapability>(addr)).pool_address
                == global<OwnerCapability>(addr).pool_address;
    }

    // property 3: The total staked value in the stake pool should be constant (excluding adding and withdrawing operations).
    spec schema StakedValueNochange {
        pool_address: address;
        let stake_pool = global<StakePool>(pool_address);
        let post post_stake_pool = global<StakePool>(pool_address);
        /// [high-level-req-3]
        ensures stake_pool.active.value + stake_pool.inactive.value
            + stake_pool.pending_active.value + stake_pool.pending_inactive.value
            == post_stake_pool.active.value + post_stake_pool.inactive.value
                + post_stake_pool.pending_active.value
                + post_stake_pool.pending_inactive.value;
    }

    // A desired invariant for the validator set.
    spec fun validator_set_is_valid(): bool {
        let validator_set = global<ValidatorSet>(@aptos_framework);
        validator_set_is_valid_impl(validator_set)
    }

    spec fun validator_set_is_valid_impl(validator_set: ValidatorSet): bool {
        spec_validators_are_initialized(validator_set.active_validators)
            && spec_validators_are_initialized(validator_set.pending_inactive)
            && spec_validators_are_initialized(validator_set.pending_active)
            && spec_validator_indices_are_valid(validator_set.active_validators)
            && spec_validator_indices_are_valid(validator_set.pending_inactive)
            && spec_validator_indices_active_pending_inactive(validator_set)
    }

    // -----------------------
    // Function specifications
    // -----------------------

    spec initialize_validator(
        account: &signer,
        consensus_pubkey: vector<u8>,
        proof_of_possession: vector<u8>,
        network_addresses: vector<u8>,
        fullnode_addresses: vector<u8>
    ) {
        let pubkey_from_pop = bls12381::spec_public_key_from_bytes_with_pop(
            consensus_pubkey,
            proof_of_possession_from_bytes(proof_of_possession)
        );
        let addr = signer::address_of(account);
        aborts_if !option::is_some(pubkey_from_pop);
        include InitializeOwnerAbortsIfAndEnsures { owner: account };
        aborts_if exists<ValidatorConfig>(addr);
        ensures exists<ValidatorConfig>(addr);
        ensures global<ValidatorConfig>(addr)
            == ValidatorConfig {
                consensus_pubkey,
                network_addresses,
                fullnode_addresses,
                validator_index: 0
            };
    }

    // `Validator` is initialized once.
    spec initialize(aptos_framework: &signer) {
        pragma disable_invariants_in_body;
        let aptos_addr = signer::address_of(aptos_framework);
        aborts_if !system_addresses::is_aptos_framework_address(aptos_addr);
        aborts_if exists<ValidatorSet>(aptos_addr);
        aborts_if exists<ValidatorPerformance>(aptos_addr);
        ensures exists<ValidatorSet>(aptos_addr);
        ensures global<ValidatorSet>(aptos_addr).consensus_scheme == 0;
        ensures exists<ValidatorPerformance>(aptos_addr);
    }

    spec join_validator_set(operator: &signer, pool_address: address) {
        pragma disable_invariants_in_body;
        aborts_if !exists<StakingConfig>(@aptos_framework);
        aborts_if !staking_config::get_allow_validator_set_change(staking_config::get());
        include JoinValidatorSetAbortsIf;

        let stake_pool = global<StakePool>(pool_address);
        let validator_set = global<ValidatorSet>(@aptos_framework);
        let post p_validator_set = global<ValidatorSet>(@aptos_framework);
        let merge_expired_pending_inactive = stake_pool.locked_until_secs > 0
            && timestamp::spec_now_seconds() >= stake_pool.locked_until_secs;
        let effective_pending_inactive = if (merge_expired_pending_inactive) {
            0
        } else {
            stake_pool.pending_inactive.value
        };
        let voting_power = stake_pool.active.value
            + stake_pool.pending_active.value
            + effective_pending_inactive;
        let validator_config = global<ValidatorConfig>(pool_address);
        let post p_validator_info = ValidatorInfo {
            addr: pool_address,
            voting_power,
            config: validator_config
        };

        ensures validator_set.total_joining_power + voting_power
            == p_validator_set.total_joining_power;
        ensures vector::spec_contains(p_validator_set.pending_active, p_validator_info);
    }

    spec join_validator_set_internal(operator: &signer, pool_address: address) {
        let stake_pool = global<StakePool>(pool_address);
        let validator_set = global<ValidatorSet>(@aptos_framework);
        let validator_config = global<ValidatorConfig>(pool_address);
        let post post_stake_pool = global<StakePool>(pool_address);
        let post post_validator_set = global<ValidatorSet>(@aptos_framework);
        // Expired pending_inactive stake is settled into inactive before the voting power is computed.
        let settle = stake_pool.locked_until_secs > 0
            && timestamp::spec_now_seconds() >= stake_pool.locked_until_secs;
        let voting_power = stake_pool.active.value + stake_pool.pending_active.value
            + if (settle) { 0 } else { stake_pool.pending_inactive.value };
        let total_joining_power = validator_set.total_joining_power + voting_power;

        include JoinValidatorSetAbortsIf;

        modifies global<StakePool>(pool_address);
        modifies global<ValidatorSet>(@aptos_framework);
        // Only the inactive and pending_inactive stake change, by settling.
        ensures update_field(update_field(post_stake_pool, inactive, stake_pool.inactive),
            pending_inactive, stake_pool.pending_inactive) == stake_pool;
        ensures post_stake_pool.inactive.value == stake_pool.inactive.value
            + if (settle) { stake_pool.pending_inactive.value } else { 0 };
        ensures post_stake_pool.pending_inactive.value
            == if (settle) { 0 } else { stake_pool.pending_inactive.value };
        // The validator is queued in pending_active with its voting power counted as joining power.
        ensures post_validator_set == update_field(
            update_field(validator_set, total_joining_power, total_joining_power),
            pending_active,
            concat(validator_set.pending_active,
                vec(ValidatorInfo { addr: pool_address, voting_power, config: validator_config })));
        emits JoinValidatorSet { pool_address };
    }

    /// The operator of an existing stake pool with enough stake queues it to join the validator set.
    spec schema JoinValidatorSetAbortsIf {
        operator: signer;
        pool_address: address;
        include JoinValidatorSetStakeAbortsIf { operator_address: signer::address_of(operator) };
        aborts_if !exists<ValidatorConfig>(pool_address);
        aborts_if vector::is_empty(global<ValidatorConfig>(pool_address).consensus_pubkey);
    }

    /// The aborts of joining the validator set other than those of the validator config.
    spec schema JoinValidatorSetStakeAbortsIf {
        operator_address: address;
        pool_address: address;
        let config = global<StakingConfig>(@aptos_framework);
        let stake_pool = global<StakePool>(pool_address);
        let validator_set = global<ValidatorSet>(@aptos_framework);
        let settle = stake_pool.locked_until_secs > 0
            && timestamp::spec_now_seconds() >= stake_pool.locked_until_secs;
        let voting_power = stake_pool.active.value + stake_pool.pending_active.value
            + if (settle) { 0 } else { stake_pool.pending_inactive.value };
        let limit = config.voting_power_increase_limit;
        let total_voting_power = validator_set.total_voting_power;
        let total_joining_power = validator_set.total_joining_power + voting_power;
        aborts_if reconfiguration_state::spec_is_in_progress();
        aborts_if !exists<StakePool>(pool_address);
        aborts_if operator_address != stake_pool.operator_address;
        aborts_if !exists<ValidatorSet>(@aptos_framework);
        aborts_if spec_contains(validator_set.pending_active, pool_address)
            || spec_contains(validator_set.active_validators, pool_address)
            || spec_contains(validator_set.pending_inactive, pool_address);
        aborts_if !exists<StakingConfig>(@aptos_framework);
        aborts_if stake_pool.locked_until_secs > 0
            && !exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);
        aborts_if settle && stake_pool.inactive.value + stake_pool.pending_inactive.value > MAX_U64;
        aborts_if voting_power < config.minimum_stake;
        aborts_if voting_power > config.maximum_stake;
        aborts_if total_joining_power > MAX_U128;
        aborts_if total_voting_power > 0 && total_voting_power * limit > MAX_U128;
        aborts_if total_voting_power > 0 && total_joining_power > total_voting_power * limit / 100;
        aborts_if len(validator_set.active_validators) + len(validator_set.pending_active) + 1
            > MAX_VALIDATOR_SET_SIZE;
    }

    spec withdraw(owner: &signer, withdraw_amount: u64) {
        use aptos_framework::fungible_asset;
        pragma opaque;
        pragma aborts_if_is_partial;
        // Partial: the abort conditions of `coin::deposit` beyond its summary are not specified.
        let owner_address = signer::address_of(owner);
        let owner_cap = global<OwnerCapability>(owner_address);
        let stake_pool = global<StakePool>(owner_cap.pool_address);
        let post post_stake_pool = global<StakePool>(owner_cap.pool_address);
        let store_addr = spec_apt_paired_store_address(owner_address);
        let existing = spec_has_apt_paired_store(owner_address);
        aborts_if !exists<OwnerCapability>(owner_address);
        include WithdrawWithCapAbortsIfAndEnsures;
        aborts_if !exists<coin::CoinConversionMap>(@aptos_framework);
        aborts_if existing && global<fungible_asset::FungibleStore>(store_addr).frozen;
        // What left the pool arrives in the owner's paired store, which is created if missing.
        include coin::PairedDepositBalance<AptosCoin> {
            owner: owner_address,
            amount: stake_pool.inactive.value + stake_pool.pending_inactive.value
                - post_stake_pool.inactive.value - post_stake_pool.pending_inactive.value
        };
        include OwnerStakeFrame { owner_address, pool_address: owner_cap.pool_address };
        // Of the state a dispatch hook cannot write, only the stake pool and the coin state of the deposit change.
        modifies global<StakePool>(owner_cap.pool_address);
        include coin::DepositModifies<AptosCoin>;
    }

    /// Among the stake pools, only the one at `pool_address` changes, and it keeps its lockup, operator and voter;
    /// an existing pairing of APT with its fungible asset never changes.
    spec schema OwnerStakeFrame {
        owner_address: address;
        pool_address: address;
        let paired = coin::spec_paired_metadata(aptos_std::type_info::type_of<AptosCoin>());
        let post post_paired = coin::spec_paired_metadata(aptos_std::type_info::type_of<AptosCoin>());
        ensures option::is_some(paired) ==> post_paired == paired;
        let stake_pool = global<StakePool>(pool_address);
        let post post_stake_pool = global<StakePool>(pool_address);
        ensures exists<StakePool>(pool_address);
        ensures post_stake_pool.locked_until_secs == stake_pool.locked_until_secs;
        ensures post_stake_pool.operator_address == stake_pool.operator_address;
        ensures post_stake_pool.delegated_voter == stake_pool.delegated_voter;
        ensures forall addr: address {exists<StakePool>(addr)}: addr != pool_address ==>
            exists<StakePool>(addr) == old(exists<StakePool>(addr));
        ensures forall addr: address {global<StakePool>(addr)}: addr != pool_address ==>
            global<StakePool>(addr) == old(global<StakePool>(addr));
    }

    /// Only the stake pool of the owner's capability is written.
    spec unlock(owner: &signer, amount: u64) {
        modifies global<StakePool>(global<OwnerCapability>(signer::address_of(owner)).pool_address);
    }

    /// Only the stake pool of the owner's capability is written.
    spec reactivate_stake(owner: &signer, amount: u64) {
        modifies global<StakePool>(global<OwnerCapability>(signer::address_of(owner)).pool_address);
    }

    spec withdraw_with_cap(owner_cap: &OwnerCapability, withdraw_amount: u64): Coin<AptosCoin> {
        include WithdrawWithCapAbortsIfAndEnsures;
        modifies global<StakePool>(owner_cap.pool_address);
        let pool_address = owner_cap.pool_address;
        let stake_pool = global<StakePool>(pool_address);
        let post post_stake_pool = global<StakePool>(pool_address);
        // The returned coins are exactly what left the pool.
        ensures result.value + post_stake_pool.inactive.value + post_stake_pool.pending_inactive.value
            == stake_pool.inactive.value + stake_pool.pending_inactive.value;
        emits WithdrawStake { pool_address, amount_withdrawn: result.value } if result.value != 0;
    }

    spec leave_validator_set(operator: &signer, pool_address: address) {
        pragma disable_invariants_in_body;
        aborts_if reconfiguration_state::spec_is_in_progress();
        let config = staking_config::get();
        aborts_if !staking_config::get_allow_validator_set_change(config);
        aborts_if !exists<StakePool>(pool_address);
        aborts_if !exists<ValidatorSet>(@aptos_framework);
        aborts_if !exists<staking_config::StakingConfig>(@aptos_framework);
        let stake_pool = global<StakePool>(pool_address);
        aborts_if signer::address_of(operator) != stake_pool.operator_address;

        let validator_set = global<ValidatorSet>(@aptos_framework);
        let validator_find_bool = option::is_some(
            spec_find_validator(validator_set.pending_active, pool_address)
        );
        let active_validators = validator_set.active_validators;
        let pending_active = validator_set.pending_active;

        let post post_validator_set = global<ValidatorSet>(@aptos_framework);
        let post post_active_validators = post_validator_set.active_validators;
        let pending_inactive_validators = validator_set.pending_inactive;
        let post post_pending_inactive_validators = post_validator_set.pending_inactive;
        ensures len(active_validators) + len(pending_inactive_validators)
            == len(post_active_validators) + len(post_pending_inactive_validators);

        aborts_if !validator_find_bool
            && !option::is_some(spec_find_validator(active_validators, pool_address));
        aborts_if !validator_find_bool
            && vector::length(validator_set.active_validators)
                <= option::borrow(spec_find_validator(active_validators, pool_address));
        aborts_if !validator_find_bool
            && vector::length(validator_set.active_validators) < 2;
        aborts_if validator_find_bool
            && vector::length(validator_set.pending_active)
                <= option::borrow(spec_find_validator(pending_active, pool_address));
        let post p_validator_set = global<ValidatorSet>(@aptos_framework);
        let validator_stake = (get_voting_power(stake_pool) as u128);
        ensures validator_find_bool
            && validator_set.total_joining_power > validator_stake ==>
            p_validator_set.total_joining_power
                == validator_set.total_joining_power - validator_stake;
        ensures !validator_find_bool ==>
            !option::is_some(
                spec_find_validator(p_validator_set.pending_active, pool_address)
            );
        emits LeaveValidatorSet { pool_address } if !validator_find_bool;
    }

    spec initialize_owner(owner: &signer) {
        include InitializeOwnerAbortsIfAndEnsures;
    }

    spec extract_owner_cap(owner: &signer): OwnerCapability {
        pragma opaque;
        let owner_address = signer::address_of(owner);
        aborts_if !exists<OwnerCapability>(owner_address);
        modifies global<OwnerCapability>(owner_address);
        ensures !exists<OwnerCapability>(owner_address);
        ensures result == old(global<OwnerCapability>(owner_address));
    }

    spec deposit_owner_cap(owner: &signer, owner_cap: OwnerCapability) {
        pragma opaque;
        let owner_address = signer::address_of(owner);
        aborts_if exists<OwnerCapability>(owner_address);
        modifies global<OwnerCapability>(owner_address);
        ensures exists<OwnerCapability>(owner_address);
        ensures global<OwnerCapability>(owner_address) == owner_cap;
    }

    spec unlock_with_cap(amount: u64, owner_cap: &OwnerCapability) {
        pragma opaque;
        let pool_address = owner_cap.pool_address;
        let pre_stake_pool = global<StakePool>(pool_address);
        let post stake_pool = global<StakePool>(pool_address);
        aborts_if reconfiguration_state::spec_is_in_progress();
        aborts_if amount != 0 && !exists<StakePool>(pool_address);
        modifies global<StakePool>(pool_address);
        include StakedValueNochange;
        let min_amount = aptos_std::math64::min(amount, pre_stake_pool.active.value);
        aborts_if amount != 0
            && pre_stake_pool.pending_inactive.value + min_amount > MAX_U64;

        ensures exists<StakePool>(pool_address) == old(exists<StakePool>(pool_address));
        ensures stake_pool.active.value == pre_stake_pool.active.value - min_amount;
        ensures stake_pool.pending_inactive.value
            == pre_stake_pool.pending_inactive.value + min_amount;
        // Only the active and pending_inactive stake change.
        ensures stake_pool == update_field(
            update_field(pre_stake_pool, active, stake_pool.active),
            pending_inactive, stake_pool.pending_inactive);
        emits UnlockStake { pool_address, amount_unlocked: min_amount } if amount != 0;
    }

    // Only active validator can update locked_until_secs.
    spec increase_lockup_with_cap(owner_cap: &OwnerCapability) {
        pragma opaque;
        let config = global<staking_config::StakingConfig>(@aptos_framework);
        let pool_address = owner_cap.pool_address;
        let pre_stake_pool = global<StakePool>(pool_address);
        let post stake_pool = global<StakePool>(pool_address);
        let now_seconds = timestamp::spec_now_seconds();
        let lockup = config.recurring_lockup_duration_secs;
        modifies global<StakePool>(pool_address);
        include StakedValueNochange;

        aborts_if !exists<StakePool>(pool_address);
        aborts_if pre_stake_pool.locked_until_secs >= lockup + now_seconds;
        aborts_if lockup + now_seconds > MAX_U64;
        aborts_if !exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);
        aborts_if !exists<staking_config::StakingConfig>(@aptos_framework);

        ensures exists<StakePool>(pool_address);
        ensures stake_pool.locked_until_secs == lockup + now_seconds;
        // The stake amounts, the operator and the voter are unchanged.
        ensures stake_pool.active == pre_stake_pool.active;
        ensures stake_pool.inactive == pre_stake_pool.inactive;
        ensures stake_pool.pending_active == pre_stake_pool.pending_active;
        ensures stake_pool.pending_inactive == pre_stake_pool.pending_inactive;
        ensures stake_pool.operator_address == pre_stake_pool.operator_address;
        ensures stake_pool.delegated_voter == pre_stake_pool.delegated_voter;
        emits IncreaseLockup {
            pool_address,
            old_locked_until_secs: pre_stake_pool.locked_until_secs,
            new_locked_until_secs: lockup + now_seconds
        };
    }

    spec update_network_and_fullnode_addresses(
        operator: &signer,
        pool_address: address,
        new_network_addresses: vector<u8>,
        new_fullnode_addresses: vector<u8>
    ) {
        let pre_stake_pool = global<StakePool>(pool_address);
        let post validator_info = global<ValidatorConfig>(pool_address);
        modifies global<ValidatorConfig>(pool_address);
        include StakedValueNochange;

        aborts_if reconfiguration_state::spec_is_in_progress();
        // Only the true operator address can update the network and full node addresses of the validator.
        aborts_if !exists<StakePool>(pool_address);
        aborts_if !exists<ValidatorConfig>(pool_address);
        aborts_if signer::address_of(operator) != pre_stake_pool.operator_address;

        ensures validator_info.network_addresses == new_network_addresses;
        ensures validator_info.fullnode_addresses == new_fullnode_addresses;
        emits UpdateNetworkAndFullnodeAddresses {
            pool_address,
            old_network_addresses: old(global<ValidatorConfig>(pool_address).network_addresses),
            new_network_addresses,
            old_fullnode_addresses: old(global<ValidatorConfig>(pool_address).fullnode_addresses),
            new_fullnode_addresses
        };
    }

    spec set_operator_with_cap(owner_cap: &OwnerCapability, new_operator: address) {
        pragma opaque;
        let pool_address = owner_cap.pool_address;
        let post post_stake_pool = global<StakePool>(pool_address);
        modifies global<StakePool>(pool_address);
        include StakedValueNochange;
        aborts_if !stake_pool_exists(pool_address);

        ensures exists<StakePool>(pool_address);
        ensures post_stake_pool == update_field(
            old(global<StakePool>(pool_address)), operator_address, new_operator);
        emits SetOperator { pool_address, old_operator: old(global<StakePool>(pool_address).operator_address), new_operator };
    }

    spec reactivate_stake_with_cap(owner_cap: &OwnerCapability, amount: u64) {
        pragma opaque;
        let pool_address = owner_cap.pool_address;
        include StakedValueNochange;

        aborts_if reconfiguration_state::spec_is_in_progress();
        aborts_if !stake_pool_exists(pool_address);

        let pre_stake_pool = global<StakePool>(pool_address);
        let post stake_pool = global<StakePool>(pool_address);
        modifies global<StakePool>(pool_address);
        let min_amount = aptos_std::math64::min(
            amount, pre_stake_pool.pending_inactive.value
        );
        aborts_if pre_stake_pool.active.value + min_amount > MAX_U64;

        ensures exists<StakePool>(pool_address);
        ensures stake_pool.pending_inactive.value
            == pre_stake_pool.pending_inactive.value - min_amount;
        ensures stake_pool.active.value == pre_stake_pool.active.value + min_amount;
        // Only the active and pending_inactive stake change.
        ensures stake_pool == update_field(
            update_field(pre_stake_pool, active, stake_pool.active),
            pending_inactive, stake_pool.pending_inactive);
        emits ReactivateStake { pool_address, amount: min_amount };
    }

    spec rotate_consensus_key(
        operator: &signer,
        pool_address: address,
        new_consensus_pubkey: vector<u8>,
        proof_of_possession: vector<u8>
    ) {
        let pre_stake_pool = global<StakePool>(pool_address);
        let post validator_info = global<ValidatorConfig>(pool_address);
        aborts_if reconfiguration_state::spec_is_in_progress();
        aborts_if !exists<StakePool>(pool_address);
        aborts_if signer::address_of(operator) != pre_stake_pool.operator_address;
        aborts_if !exists<ValidatorConfig>(pool_address);
        let pubkey_from_pop = bls12381::spec_public_key_from_bytes_with_pop(
            new_consensus_pubkey,
            proof_of_possession_from_bytes(proof_of_possession)
        );
        aborts_if !option::is_some(pubkey_from_pop);
        modifies global<ValidatorConfig>(pool_address);
        include StakedValueNochange;

        ensures validator_info.consensus_pubkey == new_consensus_pubkey;
        emits RotateConsensusKey {
            pool_address,
            old_consensus_pubkey: old(global<ValidatorConfig>(pool_address).consensus_pubkey),
            new_consensus_pubkey
        };
    }

    spec set_delegated_voter_with_cap(owner_cap: &OwnerCapability, new_voter: address) {
        pragma opaque;
        let pool_address = owner_cap.pool_address;
        let post post_stake_pool = global<StakePool>(pool_address);
        include StakedValueNochange;
        aborts_if !exists<StakePool>(pool_address);
        modifies global<StakePool>(pool_address);
        ensures exists<StakePool>(pool_address);
        ensures post_stake_pool.delegated_voter == new_voter;
        ensures post_stake_pool == update_field(
            old(global<StakePool>(pool_address)), delegated_voter, new_voter);
    }

    spec store_aptos_coin_mint_cap(aptos_framework: &signer, mint_cap: MintCapability<AptosCoin>) {
        let addr = signer::address_of(aptos_framework);
        aborts_if !system_addresses::is_aptos_framework_address(addr);
        aborts_if exists<AptosCoinCapabilities>(addr);
        modifies global<AptosCoinCapabilities>(addr);
        ensures global<AptosCoinCapabilities>(addr) == AptosCoinCapabilities { mint_cap };
    }

    spec initialize_pending_transaction_fee {
        aborts_if !system_addresses::is_aptos_framework_address(signer::address_of(framework));
        modifies global<PendingTransactionFee>(@aptos_framework);
        ensures exists<PendingTransactionFee>(@aptos_framework);
    }

    spec set_transaction_fee_config(framework: &signer, config: TransactionFeeConfig) {
        aborts_if !system_addresses::is_aptos_framework_address(signer::address_of(framework));
        ensures global<TransactionFeeConfig>(@aptos_framework) == config;
    }

    spec set_transaction_fee_limit_per_epoch_per_pool(framework: &signer, limit_octa: u64) {
        aborts_if !system_addresses::is_aptos_framework_address(signer::address_of(framework));
        ensures global<TransactionFeeConfig>(@aptos_framework)
            == TransactionFeeConfig::V0 { max_fee_octa_allowed_per_epoch_per_pool: limit_octa };
    }

    spec record_fee(
        vm: &signer,
        fee_distribution_validator_indices: vector<u64>,
        fee_amounts_octa: vector<u64>
    ) {
        pragma aborts_if_is_partial;
        // Partial: the abort conditions of updating the per-validator fees are not specified.
        aborts_if !system_addresses::is_vm(vm);
        aborts_if len(fee_distribution_validator_indices) != len(fee_amounts_octa);
        aborts_if !exists<PendingTransactionFee>(@aptos_framework);
        modifies global<PendingTransactionFee>(@aptos_framework);
    }

    spec on_new_epoch {
        pragma aborts_if_is_partial;
        pragma verify = false; // TODO: set because of timeout (property proved).
        pragma disable_invariants_in_body;
        // The following resource requirement cannot be discharged by the global
        // invariants because this function is called during genesis.
        include ResourceRequirement;
        include GetReconfigStartTimeRequirement;
        include staking_config::StakingRewardsConfigRequirement;
        include aptos_framework::aptos_coin::ExistsAptosCoin;
        // This function should never abort.
        /// [high-level-req-4]
        aborts_if false;
        // Invariant: the precomputed cache is consumed (resource destroyed) so the next epoch starts fresh.
        ensures !exists<PrecomputedValidatorSet>(@aptos_framework);
        // Invariant: if a precomputed validator set was present, it becomes the active set.
        ensures old(exists<PrecomputedValidatorSet>(@aptos_framework)) ==>
            global<ValidatorSet>(@aptos_framework).active_validators
                == old(global<PrecomputedValidatorSet>(@aptos_framework)).validator_set.active_validators;
    }

    spec update_performance_statistics {
        pragma aborts_if_is_partial;
        // This function is expected to be used after genesis.
        requires chain_status::is_operating();
        // This function should never abort.
        aborts_if false;
        modifies global<ValidatorPerformance>(@aptos_framework);

        let validator_perf = global<ValidatorPerformance>(@aptos_framework);
        let post post_validator_perf = global<ValidatorPerformance>(@aptos_framework);
        let validator_len = len(validator_perf.validators);
        ensures (
            option::is_some(ghost_proposer_idx)
                && option::borrow(ghost_proposer_idx) < validator_len
        ) ==>
            (
                post_validator_perf.validators[option::borrow(ghost_proposer_idx)].successful_proposals ==
                validator_perf.validators[option::borrow(ghost_proposer_idx)].successful_proposals
                + 1
            );
    }

    spec compute_simulated_validator_info(
        candidate: &ValidatorInfo,
        validator_perf: &ValidatorPerformance,
        rewards_rate: u64,
        rewards_rate_denominator: u64,
        validator_index: u64,
        include_rewards: bool
    ): (u64, ValidatorInfo) {
        pragma aborts_if_is_partial;
        include GetReconfigStartTimeRequirement;
        requires rewards_rate <= staking_config::MAX_REWARDS_RATE;
        requires rewards_rate_denominator > 0;
        requires rewards_rate <= rewards_rate_denominator;
        requires include_rewards ==>
            candidate.config.validator_index < len(validator_perf.validators);
        aborts_if !exists<StakePool>(candidate.addr);
        aborts_if !exists<ValidatorConfig>(candidate.addr);
        ensures result_2.addr == candidate.addr;
        ensures result_2.config.validator_index == validator_index;
        ensures result_2.voting_power == result_1;
    }

    spec next_validator_consensus_infos_v2 {
        pragma aborts_if_is_partial;
        // Summarized for callers; the body simulates the whole next epoch.
        pragma opaque;
        aborts_if false;
        include ResourceRequirement;
        include GetReconfigStartTimeRequirement;
        include features::spec_periodical_reward_rate_decrease_enabled() ==>
            staking_config::StakingRewardsConfigEnabledRequirement;
        modifies global<PrecomputedValidatorSet>(@aptos_framework);
        // Proof support for I2 in `reconfiguration_with_dkg::try_start*`:
        // the cache is created on first call and preserved on subsequent ones.
        ensures exists<PrecomputedValidatorSet>(@aptos_framework);
        ensures result == global<PrecomputedValidatorSet>(@aptos_framework).validator_set;
        ensures old(exists<PrecomputedValidatorSet>(@aptos_framework)) ==>
            global<PrecomputedValidatorSet>(@aptos_framework)
                == old(global<PrecomputedValidatorSet>(@aptos_framework));
        // The returned set is ready for `validator_consensus_infos_from_validator_set`.
        ensures len(result.pending_inactive) == 0;
        ensures spec_validator_indices_are_valid_config(
            result.active_validators, len(result.active_validators)
        );
    }

    spec PrecomputedValidatorSet {
        // The precomputed set only has active validators, indexed by position.
        invariant len(validator_set.pending_inactive) == 0;
        invariant len(validator_set.pending_active) == 0;
        invariant forall i in 0..len(validator_set.active_validators):
            validator_set.active_validators[i].config.validator_index == i;
    }

    spec update_stake_pool {
        pragma aborts_if_is_partial;
        modifies global<StakePool>(pool_address);
        modifies global<PendingTransactionFee>(@aptos_framework);
        modifies global<coin::CoinInfo<AptosCoin>>(
            aptos_std::type_info::type_of<AptosCoin>().account_address
        );
        ensures exists<StakePool>(pool_address);
        include ResourceRequirement;
        include GetReconfigStartTimeRequirement;
        include staking_config::StakingRewardsConfigRequirement;

        include UpdateStakePoolAbortsIf;

        let stake_pool = global<StakePool>(pool_address);
        let validator_config = global<ValidatorConfig>(pool_address);
        let cur_validator_perf = validator_perf.validators[validator_config.validator_index];
        let num_successful_proposals = cur_validator_perf.successful_proposals;
        let num_total_proposals = cur_validator_perf.successful_proposals
            + cur_validator_perf.failed_proposals;
        let rewards_rate = spec_get_reward_rate_1(staking_config);
        let rewards_rate_denominator = spec_get_reward_rate_2(staking_config);
        let rewards_amount_1 = if (stake_pool.active.value > 0) {
            spec_rewards_amount(
                stake_pool.active.value,
                num_successful_proposals,
                num_total_proposals,
                rewards_rate,
                rewards_rate_denominator
            )
        } else { 0 };
        let rewards_amount_2 = if (stake_pool.pending_inactive.value > 0) {
            spec_rewards_amount(
                stake_pool.pending_inactive.value,
                num_successful_proposals,
                num_total_proposals,
                rewards_rate,
                rewards_rate_denominator
            )
        } else { 0 };
        let post post_stake_pool = global<StakePool>(pool_address);
        let post post_active_value = post_stake_pool.active.value;
        let post post_pending_inactive_value = post_stake_pool.pending_inactive.value;
        let post post_inactive_value = post_stake_pool.inactive.value;
        ensures post_stake_pool.pending_active.value == 0;
        // Besides rewards, active and pending_inactive stake can only grow by the
        // distributed transaction fees.
        let no_fee = !exists<PendingTransactionFee>(@aptos_framework);
        let expired = spec_get_reconfig_start_time_secs() >= stake_pool.locked_until_secs;
        ensures post_active_value
            >= stake_pool.active.value + rewards_amount_1
                + stake_pool.pending_active.value;
        ensures no_fee ==> post_active_value
            == stake_pool.active.value + rewards_amount_1
                + stake_pool.pending_active.value;
        // when current lockup cycle has expired, pending inactive should be fully unlocked and moved into inactive
        ensures expired ==> post_pending_inactive_value == 0
            && post_inactive_value
                >= stake_pool.inactive.value + stake_pool.pending_inactive.value
                    + rewards_amount_2;
        ensures expired && no_fee ==> post_inactive_value
            == stake_pool.inactive.value + stake_pool.pending_inactive.value
                + rewards_amount_2;
        ensures !expired ==> post_inactive_value == stake_pool.inactive.value
            && post_pending_inactive_value
                >= stake_pool.pending_inactive.value + rewards_amount_2;
        ensures !expired && no_fee ==> post_pending_inactive_value
            == stake_pool.pending_inactive.value + rewards_amount_2;
        let validator_index = validator_config.validator_index;
        let pending_fees = global<PendingTransactionFee>(@aptos_framework).pending_fee_by_validator;
        let fee_limit = if (exists<TransactionFeeConfig>(@aptos_framework)) {
            global<TransactionFeeConfig>(@aptos_framework).max_fee_octa_allowed_per_epoch_per_pool
        } else { MAX_U64 };
        let fee_amount = if (!no_fee && big_ordered_map::spec_contains_key(pending_fees, validator_index)) {
            aptos_std::math64::min(
                aggregator_v2::read(big_ordered_map::spec_get(pending_fees, validator_index)), fee_limit)
        } else { 0 };
        emits DistributeTransactionFee { pool_address, fee_amount }
            if features::spec_is_enabled(features::DISTRIBUTE_TRANSACTION_FEE) && fee_amount > 0;
        emits DistributeRewards { pool_address, rewards_amount: rewards_amount_1 + rewards_amount_2 };
    }

    spec schema UpdateStakePoolAbortsIf {
        pool_address: address;
        validator_perf: ValidatorPerformance;

        aborts_if !exists<StakePool>(pool_address);
        aborts_if !exists<ValidatorConfig>(pool_address);
        aborts_if global<ValidatorConfig>(pool_address).validator_index
            >= len(validator_perf.validators);
    }

    spec distribute_rewards {
        pragma aborts_if_is_partial;
        pragma opaque;
        include ResourceRequirement;
        requires rewards_rate <= MAX_REWARDS_RATE;
        requires rewards_rate_denominator > 0;
        requires rewards_rate <= rewards_rate_denominator;
        requires num_successful_proposals <= num_total_proposals;

        include DistributeRewardsAbortsIf;

        ensures old(stake.value) > 0 ==>
            result
                == spec_rewards_amount(
                    old(stake.value),
                    num_successful_proposals,
                    num_total_proposals,
                    rewards_rate,
                    rewards_rate_denominator
                );
        ensures old(stake.value) > 0 ==>
            stake.value
                == old(stake.value)
                    + spec_rewards_amount(
                        old(stake.value),
                        num_successful_proposals,
                        num_total_proposals,
                        rewards_rate,
                        rewards_rate_denominator
                    );
        ensures old(stake.value) == 0 ==> result == 0;
        let coin_addr = aptos_std::type_info::type_of<AptosCoin>().account_address;
        ensures exists<coin::CoinInfo<AptosCoin>>(coin_addr)
            == old(exists<coin::CoinInfo<AptosCoin>>(coin_addr));
        ensures old(stake.value) == 0 ==>
            stake.value == old(stake.value);
    }

    spec schema DistributeRewardsAbortsIf {
        use aptos_std::type_info;

        stake: Coin<AptosCoin>;
        num_successful_proposals: num;
        num_total_proposals: num;
        rewards_rate: num;
        rewards_rate_denominator: num;

        let stake_amount = coin::value(stake);
        let rewards_amount = if (stake_amount > 0) {
            spec_rewards_amount(
                stake_amount,
                num_successful_proposals,
                num_total_proposals,
                rewards_rate,
                rewards_rate_denominator
            )
        } else { 0 };
        let addr = type_info::type_of<AptosCoin>().account_address;
        aborts_if (rewards_amount > 0) && !exists<coin::CoinInfo<AptosCoin>>(addr);
        aborts_if (rewards_amount > 0) && (stake.value + rewards_amount > MAX_U64);
        modifies global<coin::CoinInfo<AptosCoin>>(addr);
    }

    spec get_reconfig_start_time_secs(): u64 {
        pragma opaque;
        include GetReconfigStartTimeRequirement;
        aborts_if false;
        ensures result == spec_get_reconfig_start_time_secs();
    }

    spec schema GetReconfigStartTimeRequirement {
        requires exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);
        include reconfiguration_state::spec_is_in_progress() ==>
            reconfiguration_state::StartTimeSecsRequirement;
    }

    spec fun spec_get_reconfig_start_time_secs(): u64 {
        if (reconfiguration_state::spec_is_in_progress()) {
            reconfiguration_state::spec_start_time_secs()
        } else {
            timestamp::spec_now_seconds()
        }
    }

    spec fun spec_get_lockup_secs(pool_address: address): u64 {
        global<StakePool>(pool_address).locked_until_secs
    }

    spec calculate_rewards_amount {
        pragma aborts_if_is_partial;
        pragma opaque;
        // TODO: set because of timeout (property proved)
        pragma verify_duration_estimate = 300;
        pragma verify = false;
        requires rewards_rate <= MAX_REWARDS_RATE;
        requires rewards_rate_denominator > 0;
        requires rewards_rate <= rewards_rate_denominator;
        requires num_successful_proposals <= num_total_proposals;
        ensures [concrete](rewards_rate_denominator * num_total_proposals == 0) ==> result ==
            0;
        ensures [concrete](rewards_rate_denominator * num_total_proposals > 0) ==>
            {
                let amount =
                    ((stake_amount * rewards_rate * num_successful_proposals)
                        / (rewards_rate_denominator * num_total_proposals));
                result == amount
            };
        aborts_if false;

        // Used an uninterpreted spec function to avoid dealing with the arithmetic overflow and non-linear arithmetic.
        ensures [abstract] result
            == spec_rewards_amount(
                stake_amount,
                num_successful_proposals,
                num_total_proposals,
                rewards_rate,
                rewards_rate_denominator
            );
    }

    spec find_validator {
        pragma opaque;
        aborts_if false;
        ensures option::is_none(result) ==>
            (forall i in 0..len(v): v[i].addr != addr);
        ensures option::is_some(result) ==>
            v[option::borrow(result)].addr == addr;
        // Additional postcondition to help the quantifier instantiation.
        ensures option::is_some(result) ==>
            spec_contains(v, addr);
        ensures [abstract] result == spec_find_validator(v, addr);
    }

    spec append {
        pragma aborts_if_is_partial;
        pragma opaque, verify = false;
        aborts_if false;
        ensures len(v1) == old(len(v1) + len(v2));
        ensures len(v2) == 0;
        // The prefix of the new `v1` is the same as the old `v1`.
        ensures (forall i in 0..old(len(v1)): v1[i] == old(v1[i]));
        // The suffix of the new `v1` is the same as the reverse of the old `v2`.
        ensures (
            forall i in old(len(v1))..len(v1):
                v1[i] == old(v2[len(v2) - (i - len(v1)) - 1])
        );
    }

    spec remove_validators {
        // Partial: an abort inside the loop is not ruled out by its invariants.
        pragma aborts_if_is_partial;
        requires chain_status::is_operating();
        aborts_if reconfiguration_state::spec_is_in_progress();
        aborts_if !system_addresses::is_aptos_framework_address(signer::address_of(aptos_framework));
        aborts_if !exists<ValidatorSet>(@aptos_framework);
        let validator_set = global<ValidatorSet>(@aptos_framework);
        let post post_validator_set = global<ValidatorSet>(@aptos_framework);
        let active_validators = validator_set.active_validators;
        let post post_active_validators = post_validator_set.active_validators;
        let pending_inactive_validators = validator_set.pending_inactive;
        let post post_pending_inactive_validators = post_validator_set.pending_inactive;

        invariant len(active_validators) > 0;
        ensures len(active_validators) + len(pending_inactive_validators)
            == len(post_active_validators) + len(post_pending_inactive_validators);
    }

    spec get_stake(pool_address: address): (u64, u64, u64, u64) {
        pragma opaque;
        aborts_if !spec_has_stake_pool(pool_address);
        let stake_pool = global<StakePool>(pool_address);
        ensures result_1 == stake_pool.active.value;
        ensures result_2 == stake_pool.inactive.value;
        ensures result_3 == stake_pool.pending_active.value;
        ensures result_4 == stake_pool.pending_inactive.value;
    }

    spec get_lockup_secs(pool_address: address): u64 {
        pragma opaque;
        aborts_if !spec_has_stake_pool(pool_address);
        ensures result == global<StakePool>(pool_address).locked_until_secs;
    }

    spec get_remaining_lockup_secs(pool_address: address): u64 {
        pragma opaque;
        aborts_if !spec_has_stake_pool(pool_address);
        let lockup_time = global<StakePool>(pool_address).locked_until_secs;
        aborts_if !exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);
        ensures result == if (lockup_time <= timestamp::spec_now_seconds()) { 0 }
            else { lockup_time - timestamp::spec_now_seconds() };
    }

    spec get_operator(pool_address: address): address {
        pragma opaque;
        aborts_if !spec_has_stake_pool(pool_address);
        ensures result == global<StakePool>(pool_address).operator_address;
    }

    spec get_delegated_voter(pool_address: address): address {
        pragma opaque;
        aborts_if !spec_has_stake_pool(pool_address);
        ensures result == global<StakePool>(pool_address).delegated_voter;
    }

    spec is_current_epoch_validator {
        pragma opaque;
        aborts_if !spec_has_stake_pool(pool_address);
        aborts_if !exists<ValidatorSet>(@aptos_framework);
        ensures result == spec_is_current_epoch_validator(pool_address);
    }

    /// Active and pending-inactive validators vote with their active and pending-inactive stake.
    spec get_current_epoch_voting_power(pool_address: address): u64 {
        let stake_pool = global<StakePool>(pool_address);
        let voting = spec_is_current_epoch_validator(pool_address);
        aborts_if !exists<StakePool>(pool_address);
        aborts_if !exists<ValidatorSet>(@aptos_framework);
        aborts_if voting && stake_pool.active.value + stake_pool.pending_inactive.value > MAX_U64;
        ensures result == if (voting) {
            stake_pool.active.value + stake_pool.pending_inactive.value
        } else { 0 };
    }

    spec get_validator_state {
        pragma opaque;
        aborts_if !exists<ValidatorSet>(@aptos_framework);
        let validator_set = global<ValidatorSet>(@aptos_framework);
        ensures result == if (spec_contains(validator_set.pending_active, pool_address)) {
            VALIDATOR_STATUS_PENDING_ACTIVE
        } else if (spec_contains(validator_set.active_validators, pool_address)) {
            VALIDATOR_STATUS_ACTIVE
        } else if (spec_contains(validator_set.pending_inactive, pool_address)) {
            VALIDATOR_STATUS_PENDING_INACTIVE
        } else {
            VALIDATOR_STATUS_INACTIVE
        };
        ensures result == VALIDATOR_STATUS_INACTIVE ==>
            option::is_none(spec_find_validator(validator_set.pending_active, pool_address))
                && option::is_none(
                    spec_find_validator(validator_set.active_validators, pool_address)
                )
                && option::is_none(
                    spec_find_validator(validator_set.pending_inactive, pool_address)
                );
    }

    spec add_stake_with_cap {
        pragma disable_invariants_in_body;
        let amount = coins.value;
        aborts_if reconfiguration_state::spec_is_in_progress();
        aborts_if amount != 0 && !exists<ValidatorSet>(@aptos_framework);
        aborts_if amount != 0 && !exists<staking_config::StakingConfig>(@aptos_framework);
        include AddStakeWithCapAbortsIfAndEnsures { amount };
        emits AddStake { pool_address: owner_cap.pool_address, amount_added: amount } if amount != 0;
    }

    spec add_stake {
        use aptos_framework::fungible_asset;
        // Partial: the abort conditions of the withdrawal and of `add_stake_with_cap` are not specified; the
        // effect is only stated for a paired store without a withdraw hook, as in `coin::withdraw`.
        pragma aborts_if_is_partial;
        let owner_address = signer::address_of(owner);
        let store_addr = spec_apt_paired_store_address(owner_address);
        let plain = spec_has_apt_paired_store(owner_address)
            && fungible_asset::spec_store_no_withdraw_hook(store_addr);
        aborts_if reconfiguration_state::spec_is_in_progress();
        aborts_if !exists<OwnerCapability>(owner_address);
        // A withdraw hook may return a different amount, so these are only stated for a plain store.
        aborts_if plain && amount != 0 && !exists<ValidatorSet>(@aptos_framework);
        aborts_if plain && amount != 0 && !exists<staking_config::StakingConfig>(@aptos_framework);
        let pool_address = global<OwnerCapability>(owner_address).pool_address;
        let stake_pool = global<StakePool>(pool_address);
        let post post_stake_pool = global<StakePool>(pool_address);
        let current = spec_is_current_epoch_validator(pool_address);
        // The amount goes to pending_active for a current-epoch validator and to active otherwise.
        ensures plain ==> post_stake_pool.active.value
            == stake_pool.active.value + if (current) { 0 } else { amount };
        ensures plain ==> post_stake_pool.pending_active.value
            == stake_pool.pending_active.value + if (current) { amount } else { 0 };
        ensures post_stake_pool.inactive == stake_pool.inactive;
        ensures post_stake_pool.pending_inactive == stake_pool.pending_inactive;
        include OwnerStakeFrame { owner_address, pool_address };
    }

    spec initialize_stake_owner(
        owner: &signer, initial_stake_amount: u64, operator: address, voter: address
    ) {
        use aptos_framework::fungible_asset;
        pragma aborts_if_is_partial;
        // Partial: the abort conditions of creating the event handles and of `coin::withdraw` beyond its summary
        // are not specified.
        let addr = signer::address_of(owner);
        let store_addr = spec_apt_paired_store_address(addr);
        let plain = spec_has_apt_paired_store(addr)
            && fungible_asset::spec_store_no_withdraw_hook(store_addr);
        let staking = initial_stake_amount > 0;
        include InitializeOwnerAbortsIf;
        aborts_if exists<ValidatorConfig>(addr);
        aborts_if staking && reconfiguration_state::spec_is_in_progress();
        aborts_if staking && plain && !exists<ValidatorSet>(@aptos_framework);
        aborts_if staking && plain && !exists<staking_config::StakingConfig>(@aptos_framework);
        aborts_if staking && plain && fungible_asset::spec_balance(store_addr) < initial_stake_amount;
        aborts_if staking && plain
            && initial_stake_amount > global<staking_config::StakingConfig>(@aptos_framework).maximum_stake;
        ensures exists<StakePool>(addr);
        ensures exists<OwnerCapability>(addr);
        ensures exists<ValidatorConfig>(addr);
        ensures global<ValidatorConfig>(addr)
            == ValidatorConfig {
                consensus_pubkey: vector::empty(),
                network_addresses: vector::empty(),
                fullnode_addresses: vector::empty(),
                validator_index: 0
            };
        ensures global<OwnerCapability>(addr) == OwnerCapability { pool_address: addr };
        let post stake_pool = global<StakePool>(addr);
        ensures stake_pool.operator_address == operator;
        ensures stake_pool.delegated_voter == voter;
        // The new pool is not a validator, so the initial stake is active right away.
        ensures (!staking || plain) ==> stake_pool.active.value == initial_stake_amount;
        ensures stake_pool.pending_active.value == 0
            && stake_pool.inactive.value == 0
            && stake_pool.pending_inactive.value == 0;
    }

    spec update_voting_power_increase(increase_amount: u64) {
        pragma opaque;
        requires !reconfiguration_state::spec_is_in_progress();
        aborts_if !exists<ValidatorSet>(@aptos_framework);
        aborts_if !exists<staking_config::StakingConfig>(@aptos_framework);

        let aptos = @aptos_framework;
        let pre_validator_set = global<ValidatorSet>(aptos);
        let post validator_set = global<ValidatorSet>(aptos);
        let staking_config = global<staking_config::StakingConfig>(aptos);
        let voting_power_increase_limit = staking_config.voting_power_increase_limit;
        aborts_if pre_validator_set.total_joining_power + increase_amount > MAX_U128;
        aborts_if pre_validator_set.total_voting_power > 0
            && pre_validator_set.total_voting_power * voting_power_increase_limit
                > MAX_U128;
        aborts_if pre_validator_set.total_voting_power > 0
            && pre_validator_set.total_joining_power + increase_amount
                > pre_validator_set.total_voting_power * voting_power_increase_limit
                    / 100;
        // Correctly modified total_joining_power and the value of total_voting_power is legal.
        ensures validator_set.total_voting_power > 0 ==>
            validator_set.total_joining_power
                <= validator_set.total_voting_power * voting_power_increase_limit / 100;
        ensures validator_set.total_joining_power
            == pre_validator_set.total_joining_power + increase_amount;
        // Only `total_joining_power` changes.
        modifies global<ValidatorSet>(aptos);
        ensures exists<ValidatorSet>(aptos);
        ensures validator_set == update_field(
            pre_validator_set,
            total_joining_power,
            pre_validator_set.total_joining_power + increase_amount
        );
    }

    spec assert_stake_pool_exists(pool_address: address) {
        pragma opaque;
        aborts_if !stake_pool_exists(pool_address);
    }

    spec configure_allowed_validators(aptos_framework: &signer, accounts: vector<address>) {
        let aptos_framework_address = signer::address_of(aptos_framework);
        aborts_if !system_addresses::is_aptos_framework_address(aptos_framework_address);
        let post allowed = global<AllowedValidators>(aptos_framework_address);
        // Make sure that the accounts of AllowedValidators are always the passed parameter.
        ensures allowed.accounts == accounts;
    }

    spec assert_owner_cap_exists(owner: address) {
        pragma opaque;
        aborts_if !exists<OwnerCapability>(owner);
    }

    spec validator_consensus_infos_from_validator_set(validator_set: &ValidatorSet): vector<
        ValidatorConsensusInfo> {
        pragma aborts_if_is_partial;
        aborts_if false;
        invariant spec_validator_indices_are_valid_config(
            validator_set.active_validators,
            len(validator_set.active_validators) + len(validator_set.pending_inactive)
        );
        invariant len(validator_set.pending_inactive) == 0
            || spec_validator_indices_are_valid_config(
                validator_set.pending_inactive,
                len(validator_set.active_validators)
                    + len(validator_set.pending_inactive)
            );
    }

    // ---------------------------------
    // Spec helper functions and schemas
    // ---------------------------------

    spec schema AddStakeWithCapAbortsIfAndEnsures {
        owner_cap: OwnerCapability;
        amount: u64;

        let pool_address = owner_cap.pool_address;
        aborts_if !exists<StakePool>(pool_address);

        let config = global<staking_config::StakingConfig>(@aptos_framework);
        let validator_set = global<ValidatorSet>(@aptos_framework);
        let voting_power_increase_limit = config.voting_power_increase_limit;
        let post post_validator_set = global<ValidatorSet>(@aptos_framework);
        let update_voting_power_increase = amount != 0
            && (
                spec_contains(validator_set.active_validators, pool_address)
                    || spec_contains(validator_set.pending_active, pool_address)
            );
        aborts_if update_voting_power_increase
            && validator_set.total_joining_power + amount > MAX_U128;
        ensures update_voting_power_increase ==>
            post_validator_set.total_joining_power
                == validator_set.total_joining_power + amount;
        aborts_if update_voting_power_increase
            && validator_set.total_voting_power > 0
            && validator_set.total_voting_power * voting_power_increase_limit
                > MAX_U128;
        aborts_if update_voting_power_increase
            && validator_set.total_voting_power > 0
            && validator_set.total_joining_power + amount
                > validator_set.total_voting_power * voting_power_increase_limit / 100;
        let stake_pool = global<StakePool>(pool_address);
        let post post_stake_pool = global<StakePool>(pool_address);
        let value_pending_active = stake_pool.pending_active.value;
        let value_active = stake_pool.active.value;
        ensures amount != 0 && spec_is_current_epoch_validator(pool_address) ==>
            post_stake_pool.pending_active.value == value_pending_active + amount;
        ensures amount != 0 && !spec_is_current_epoch_validator(pool_address) ==>
            post_stake_pool.active.value == value_active + amount;
        let maximum_stake = config.maximum_stake;
        let value_pending_inactive = stake_pool.pending_inactive.value;
        let next_epoch_voting_power = value_pending_active + value_active
            + value_pending_inactive;
        let voting_power = next_epoch_voting_power + amount;
        aborts_if amount != 0 && voting_power > MAX_U64;
        aborts_if amount != 0 && voting_power > maximum_stake;
    }

    /// The primary store of `owner` for the fungible asset paired with `AptosCoin` in the coin conversion map.
    spec fun spec_apt_paired_store_address(owner: address): address {
        coin::spec_paired_store_address(owner, coin::spec_paired_metadata(aptos_std::type_info::type_of<AptosCoin>()))
    }

    /// The fungible asset paired with `AptosCoin` exists and `owner` has a primary store for it.
    spec fun spec_has_apt_paired_store(owner: address): bool {
        coin::spec_has_paired_store(owner, coin::spec_paired_metadata(aptos_std::type_info::type_of<AptosCoin>()))
    }

    /// Withdraws up to `withdraw_amount` from the inactive stake, after moving the pending_inactive stake to
    /// inactive if the validator is inactive and its lockup has expired.
    spec schema WithdrawWithCapAbortsIfAndEnsures {
        owner_cap: OwnerCapability;
        withdraw_amount: u64;

        let pool_address = owner_cap.pool_address;
        let stake_pool = global<StakePool>(pool_address);
        let post post_stake_pool = global<StakePool>(pool_address);
        let validator_set = global<ValidatorSet>(@aptos_framework);
        let inactive_validator = !spec_contains(validator_set.pending_active, pool_address)
            && !spec_contains(validator_set.active_validators, pool_address)
            && !spec_contains(validator_set.pending_inactive, pool_address);
        let unlock = inactive_validator && timestamp::spec_now_seconds() >= stake_pool.locked_until_secs;
        let withdrawable = if (unlock) {
            stake_pool.inactive.value + stake_pool.pending_inactive.value
        } else {
            stake_pool.inactive.value
        };
        let withdrawn = if (withdraw_amount < withdrawable) { withdraw_amount } else { withdrawable };
        aborts_if reconfiguration_state::spec_is_in_progress();
        aborts_if !exists<StakePool>(pool_address);
        aborts_if !exists<ValidatorSet>(@aptos_framework);
        aborts_if inactive_validator && !exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);
        aborts_if unlock && withdrawable > MAX_U64;
        ensures post_stake_pool.inactive.value == withdrawable - withdrawn;
        ensures post_stake_pool.pending_inactive.value
            == if (unlock) { 0 } else { stake_pool.pending_inactive.value };
        ensures post_stake_pool.active == stake_pool.active;
        ensures post_stake_pool.pending_active == stake_pool.pending_active;
    }

    spec schema InitializeOwnerAbortsIf {
        owner: signer;

        let addr = signer::address_of(owner);
        aborts_if !spec_is_allowed(addr);
        aborts_if exists<StakePool>(addr);
        aborts_if exists<OwnerCapability>(addr);
        // The stake pool holds twelve event handles of the owner account.
        include account::NewEventHandleAbortsIf { account: owner };
        aborts_if exists<account::Account>(addr)
            && global<account::Account>(addr).guid_creation_num + 12 >= account::MAX_GUID_CREATION_NUM;
    }

    /// An allowed account without a stake pool gets an empty stake pool that it owns, operates and votes for.
    spec schema InitializeOwnerAbortsIfAndEnsures {
        owner: signer;

        let addr = signer::address_of(owner);
        let post stake_pool = global<StakePool>(addr);
        include InitializeOwnerAbortsIf;
        ensures exists<StakePool>(addr);
        ensures exists<OwnerCapability>(addr);
        ensures stake_pool.active.value == 0;
        ensures stake_pool.inactive.value == 0;
        ensures stake_pool.pending_active.value == 0;
        ensures stake_pool.pending_inactive.value == 0;
        ensures stake_pool.locked_until_secs == 0;
        ensures stake_pool.operator_address == addr;
        ensures stake_pool.delegated_voter == addr;
        ensures global<OwnerCapability>(addr) == OwnerCapability { pool_address: addr };
    }

    spec fun spec_is_allowed(account: address): bool {
        if (!exists<AllowedValidators>(@aptos_framework)) { true }
        else {
            let allowed = global<AllowedValidators>(@aptos_framework);
            contains(allowed.accounts, account)
        }
    }

    spec fun spec_find_validator(v: vector<ValidatorInfo>, addr: address): Option<u64>;

    // A predicate that all given validators have been initialized.
    spec fun spec_validators_are_initialized(validators: vector<ValidatorInfo>): bool {
        forall i in 0..len(validators):
            spec_has_stake_pool(validators[i].addr)
                && spec_has_validator_config(validators[i].addr)
    }

    // A predicate that the validator index of each given validator in-range.
    spec fun spec_validator_indices_are_valid(validators: vector<ValidatorInfo>): bool {
        spec_validator_indices_are_valid_addr(
            validators, spec_validator_index_upper_bound()
        ) && spec_validator_indices_are_valid_config(
            validators, spec_validator_index_upper_bound()
        )
    }

    spec fun spec_validator_indices_are_valid_addr(
        validators: vector<ValidatorInfo>, upper_bound: u64
    ): bool {
        forall i in 0..len(validators):
            global<ValidatorConfig>(validators[i].addr).validator_index < upper_bound
    }

    spec fun spec_validator_indices_are_valid_config(
        validators: vector<ValidatorInfo>, upper_bound: u64
    ): bool {
        forall i in 0..len(validators):
            validators[i].config.validator_index < upper_bound
    }

    spec fun spec_validator_indices_active_pending_inactive(validator_set: ValidatorSet): bool {
        len(validator_set.pending_inactive) + len(validator_set.active_validators)
            == spec_validator_index_upper_bound()
    }

    // The upper bound of validator indices.
    spec fun spec_validator_index_upper_bound(): u64 {
        len(global<ValidatorPerformance>(@aptos_framework).validators)
    }

    spec fun spec_has_stake_pool(a: address): bool {
        exists<StakePool>(a)
    }

    spec fun spec_has_validator_config(a: address): bool {
        exists<ValidatorConfig>(a)
    }

    // An uninterpreted spec function to represent the stake reward formula.
    spec fun spec_rewards_amount(
        stake_amount: u64,
        num_successful_proposals: u64,
        num_total_proposals: u64,
        rewards_rate: u64,
        rewards_rate_denominator: u64
    ): u64;

    spec fun spec_contains(validators: vector<ValidatorInfo>, addr: address): bool {
        exists i in 0..len(validators): validators[i].addr == addr
    }

    spec fun spec_is_current_epoch_validator(pool_address: address): bool {
        let validator_set = global<ValidatorSet>(@aptos_framework);
        !spec_contains(validator_set.pending_active, pool_address)
            && (
                spec_contains(validator_set.active_validators, pool_address)
                    || spec_contains(validator_set.pending_inactive, pool_address)
            )
    }

    // These resources are required to successfully execute `on_new_epoch`, which cannot
    // be discharged by the global invariants because `on_new_epoch` is called in genesis.
    spec schema ResourceRequirement {
        requires exists<AptosCoinCapabilities>(@aptos_framework);
        requires exists<ValidatorPerformance>(@aptos_framework);
        requires exists<ValidatorSet>(@aptos_framework);
        requires exists<StakingConfig>(@aptos_framework);
        requires exists<StakingRewardsConfig>(@aptos_framework)
            || !features::spec_periodical_reward_rate_decrease_enabled();
        requires exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);
    }

    // Adding helper function in staking_config leads to an unexpected error
    // So we write two helper functions here to model function staking_config::get_reward_rate().
    spec fun spec_get_reward_rate_1(config: StakingConfig): num {
        if (features::spec_periodical_reward_rate_decrease_enabled()) {
            let epoch_rewards_rate =
                global<staking_config::StakingRewardsConfig>(@aptos_framework).rewards_rate;
            if (epoch_rewards_rate.value == 0) { 0 }
            else {
                let denominator_0 =
                    aptos_std::fixed_point64::spec_divide_u128(
                        staking_config::MAX_REWARDS_RATE, epoch_rewards_rate
                    );
                let denominator =
                    if (denominator_0 > MAX_U64) {
                        MAX_U64
                    } else {
                        denominator_0
                    };
                let nominator =
                    aptos_std::fixed_point64::spec_multiply_u128(
                        denominator, epoch_rewards_rate
                    );
                nominator
            }
        } else {
            config.rewards_rate
        }
    }

    spec fun spec_get_reward_rate_2(config: StakingConfig): num {
        if (features::spec_periodical_reward_rate_decrease_enabled()) {
            let epoch_rewards_rate =
                global<staking_config::StakingRewardsConfig>(@aptos_framework).rewards_rate;
            if (epoch_rewards_rate.value == 0) { 1 }
            else {
                let denominator_0 =
                    aptos_std::fixed_point64::spec_divide_u128(
                        staking_config::MAX_REWARDS_RATE, epoch_rewards_rate
                    );
                let denominator =
                    if (denominator_0 > MAX_U64) {
                        MAX_U64
                    } else {
                        denominator_0
                    };
                denominator
            }
        } else {
            config.rewards_rate_denominator
        }
    }

    spec get_pending_transaction_fee {
        pragma aborts_if_is_partial;
        // Partial: the fees are read in a loop over the fee table.
        aborts_if !exists<PendingTransactionFee>(@aptos_framework);
    }
}
