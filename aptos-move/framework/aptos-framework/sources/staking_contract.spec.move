spec aptos_framework::staking_contract {
    /// <high-level-req>
    /// No.: 1
    /// Requirement: The Store structure for the staker exists after the staking contract is created.
    /// Criticality: Medium
    /// Implementation: The create_staking_contract_with_coins function ensures that the staker account has a Store
    /// structure assigned.
    /// Enforcement: Formally verified via [high-level-req-1](create_staking_contract).
    ///
    /// No.: 2
    /// Requirement: A staking contract is created and stored in a mapping within the Store resource.
    /// Criticality: High
    /// Implementation: The create_staking_contract_with_coins function adds the newly created StakingContract to the
    /// staking_contracts map with the operator as a key of the Store resource, effectively storing the staking contract.
    /// Enforcement: Formally verified via [high-level-req-2](create_staking_contract_with_coins) that the map holds a
    /// contract under the operator, with the staked amount as principal, the given commission and the new stake pool.
    ///
    /// No.: 3
    /// Requirement: Adding stake to the stake pool increases the principal value of the pool, reflecting the additional
    /// stake amount.
    /// Criticality: High
    /// Implementation: The add_stake function transfers the specified amount of staked coins from the staker's account
    /// to the stake pool associated with the staking contract. It increases the principal value of the staking contract
    /// by the added stake amount.
    /// Enforcement: Formally verified via [high-level-req-3](add_stake).
    ///
    /// No.: 4
    /// Requirement: The staker may update the voter of a staking contract, enabling them to modify the assigned voter
    /// address and ensure it accurately reflects their desired choice.
    /// Criticality: High
    /// Implementation: The update_voter function ensures that the voter address in a staking contract may be updated by
    /// the staker, resulting in the modification of the delegated voter address in the associated stake pool to reflect
    /// the new address provided.
    /// Enforcement: Formally verified via [high-level-req-4](update_voter).
    ///
    /// No.: 5
    /// Requirement: Only the owner of the stake pool has the permission to reset the lockup period of the pool.
    /// Criticality: Critical
    /// Implementation: The reset_lockup function ensures that only the staker who owns the stake pool has the authority
    /// to reset the lockup period of the pool.
    /// Enforcement: Formally verified via [high-level-req-5](reset_lockup).
    ///
    /// No.: 6
    /// Requirement: Unlocked funds are correctly distributed to recipients based on their distribution shares, taking into
    /// account the associated commission percentage.
    /// Criticality: High
    /// Implementation: The distribution process, implemented in the distribute_internal function, accurately allocates
    /// unlocked funds to their intended recipients based on their distribution shares. It guarantees that each
    /// recipient receives the correct amount of funds, considering the commission percentage associated with the
    /// staking contract.
    /// Enforcement: Audited that the correct amount of unlocked funds is distributed according to distribution shares.
    ///
    /// No.: 7
    /// Requirement: The stake pool ensures that the commission is correctly requested and paid out from the old operator's
    /// stake pool before allowing the switch to the new operator.
    /// Criticality: High
    /// Implementation: The switch_operator function initiates the commission payout from the stake pool associated with
    /// the old operator, ensuring a smooth transition. Paying out the commission before the switch guarantees that the
    /// staker receives the appropriate commission amount and maintains the integrity of the staking process.
    /// Enforcement: Formally verified via [high-level-req-7](switch_operator) that the contract is re-keyed to the new
    /// operator with the same pool and its principal reset to the active stake minus the old operator's commission.
    /// Audited that the commission is paid to the old operator.
    ///
    /// No.: 8
    /// Requirement: Stakers can withdraw their funds from the staking contract, ensuring the unlocked amount becomes
    /// available for withdrawal after the lockup period.
    /// Criticality: High
    /// Implementation: The unlock_stake function ensures that the requested amount is properly unlocked from the stake
    /// pool, considering the lockup period and that the funds become available for withdrawal when the lockup expires.
    /// Enforcement: Formally verified via [high-level-req-8](unlock_stake) that the commission and then the requested
    /// amount, each capped by the remaining active stake, leave the pool's active stake, and that the principal is
    /// reduced by the unlocked amount. Audited that the funds become withdrawable after the lockup.
    /// </high-level-req>
    ///
    spec module {
        pragma verify = true;
        pragma aborts_if_is_strict;
    }

    spec StakingContract {
        invariant commission_percentage >= 0 && commission_percentage <= 100;
        /// The contract owns the stake pool it records.
        invariant owner_cap.pool_address == pool_address;
    }

    spec stake_pool_address(staker: address, operator: address): address {
        pragma opaque;
        include ContractExistsAbortsIf;
        let staking_contracts = global<Store>(staker).staking_contracts;
        ensures result
            == simple_map::spec_get(staking_contracts, operator).pool_address;

    }

    /// Staking_contract exists the stacker/operator pair.
    spec last_recorded_principal(staker: address, operator: address): u64 {
        pragma opaque;
        include ContractExistsAbortsIf;
        let staking_contracts = global<Store>(staker).staking_contracts;
        ensures result == simple_map::spec_get(staking_contracts, operator).principal;
    }

    /// Staking_contract exists the stacker/operator pair.
    spec commission_percentage(staker: address, operator: address): u64 {
        pragma opaque;
        include ContractExistsAbortsIf;
        let staking_contracts = global<Store>(staker).staking_contracts;
        ensures result
            == simple_map::spec_get(staking_contracts, operator).commission_percentage;
    }

    /// Staking_contract exists the stacker/operator pair.
    spec staking_contract_amounts(staker: address, operator: address): (u64, u64, u64) {
        pragma opaque;
        let staking_contracts = global<Store>(staker).staking_contracts;
        let staking_contract = simple_map::spec_get(staking_contracts, operator);

        include ContractExistsAbortsIf;
        include GetStakingContractAmountsAbortsIf { staking_contract };

        let pool_address = staking_contract.pool_address;
        let stake_pool = global<stake::StakePool>(pool_address);
        let active = coin::value(stake_pool.active);
        let pending_active = coin::value(stake_pool.pending_active);
        let total_active_stake = active + pending_active;
        let accumulated_rewards = total_active_stake - staking_contract.principal;

        ensures result_1 == total_active_stake;
        ensures result_2 == accumulated_rewards;
        ensures result_3 == accumulated_rewards * staking_contract.commission_percentage / 100;
    }

    /// Staking_contract exists the stacker/operator pair.
    spec pending_distribution_counts(staker: address, operator: address): u64 {
        pragma opaque;
        include ContractExistsAbortsIf;

        let staking_contracts = global<Store>(staker).staking_contracts;
        let staking_contract = simple_map::spec_get(staking_contracts, operator);
        let shareholders_count = len(staking_contract.distribution_pool.shareholders);
        ensures result == shareholders_count;
    }

    spec staking_contract_exists(staker: address, operator: address): bool {
        aborts_if false;
        ensures result == spec_staking_contract_exists(staker, operator);
    }

    spec get_expected_stake_pool_address {
        aborts_if false;
    }

    spec fun spec_staking_contract_exists(staker: address, operator: address): bool {
        if (!exists<Store>(staker)) { false }
        else {
            let store = global<Store>(staker);
            simple_map::spec_contains_key(store.staking_contracts, operator)
        }
    }

    spec fun spec_beneficiary_for_operator(operator: address): address {
        if (exists<BeneficiaryForOperator>(operator)) {
            global<BeneficiaryForOperator>(operator).beneficiary_for_operator
        } else { operator }
    }

    /// The staker's paired store holds enough to withdraw.
    spec create_staking_contract(
        staker: &signer,
        operator: address,
        voter: address,
        amount: u64,
        commission_percentage: u64,
        contract_creation_seed: vector<u8>
    ) {
        use aptos_framework::fungible_asset;
        // Partial: only the withdrawal from a paired store without a withdraw hook is specified, as in
        // `coin::withdraw`; the aborts of creating the contract are not specified.
        pragma aborts_if_is_partial;
        let staker_address = signer::address_of(staker);
        let store_addr = stake::spec_apt_paired_store_address(staker_address);
        let plain = stake::spec_has_apt_paired_store(staker_address)
            && fungible_asset::spec_store_no_withdraw_hook(store_addr);
        aborts_if plain && fungible_asset::spec_balance(store_addr) < amount;
        aborts_if !exists<staking_config::StakingConfig>(@aptos_framework);
        aborts_if plain && amount != 0 && !exists<stake::ValidatorSet>(@aptos_framework);
        /// [high-level-req-1]
        ensures exists<Store>(staker_address);
    }

    /// The amount should be at least the min_stake_required, so the stake pool will be eligible to join the validator set.
    /// Initialize Store resource if this is the first time the staker has delegated to anyone.
    /// Cannot create the staking contract if it already exists.
    spec create_staking_contract_with_coins(
        staker: &signer,
        operator: address,
        voter: address,
        coins: Coin<AptosCoin>,
        commission_percentage: u64,
        contract_creation_seed: vector<u8>
    ): address {
        pragma opaque;
        pragma aborts_if_is_partial;
        let amount = coins.value;
        include CreateStakingContractWithCoinsAbortsIfAndEnsures { amount };
        aborts_if amount != 0 && !exists<stake::ValidatorSet>(@aptos_framework);
        // The aborts are partial, so callers learn the read resources from these.
        ensures old(exists<staking_config::StakingConfig>(@aptos_framework));
        ensures amount != 0 ==> old(exists<stake::ValidatorSet>(@aptos_framework));
        ensures exists<stake::ValidatorSet>(@aptos_framework) == old(exists<stake::ValidatorSet>(@aptos_framework));

        /// The stake pool lives in a resource account derived from the staker, the operator and the seed.
        let staker_address = signer::address_of(staker);
        let seed_0 = bcs::to_bytes(staker_address);
        let seed_1 = concat(concat(concat(seed_0, bcs::to_bytes(operator)), SALT), contract_creation_seed);
        ensures result == account::spec_create_resource_address(staker_address, seed_1);
        ensures simple_map::spec_get(global<Store>(staker_address).staking_contracts, operator).pool_address == result;
        emits stake::SetOperator { pool_address: result, old_operator: result, new_operator: operator }
            if operator != result;
        emits stake::AddStake { pool_address: result, amount_added: amount } if amount != 0;
        emits CreateStakingContract { operator, voter, pool_address: result, principal: amount, commission_percentage };
    }

    /// The staker's paired store holds enough to withdraw.
    /// Staking_contract exists the stacker/operator pair.
    spec add_stake(staker: &signer, operator: address, amount: u64) {
        use aptos_framework::fungible_asset;
        use aptos_framework::reconfiguration_state;
        // Partial: the balance abort is only stated for a paired store without a withdraw hook, as in
        // `coin::withdraw`; the other aborts of the withdrawal and the aborts and effects of adding the coins to the
        // stake pool are not specified.
        pragma aborts_if_is_partial;
        aborts_if reconfiguration_state::spec_is_in_progress();

        let staker_address = signer::address_of(staker);
        include ContractExistsAbortsIf { staker: staker_address };
        let store = global<Store>(staker_address);
        let staking_contract = simple_map::spec_get(store.staking_contracts, operator);

        let store_addr = stake::spec_apt_paired_store_address(staker_address);
        let plain = stake::spec_has_apt_paired_store(staker_address)
            && fungible_asset::spec_store_no_withdraw_hook(store_addr);
        aborts_if plain && fungible_asset::spec_balance(store_addr) < amount;
        aborts_if plain && amount != 0 && !exists<stake::ValidatorSet>(@aptos_framework);
        aborts_if plain && amount != 0 && !exists<staking_config::StakingConfig>(@aptos_framework);

        let post post_store = global<Store>(staker_address);
        let post post_staking_contract = simple_map::spec_get(
            post_store.staking_contracts, operator
        );
        aborts_if staking_contract.principal + amount > MAX_U64;

        // property 3: Adding stake to the stake pool increases the principal value of the pool, reflecting the
        // additional stake amount.
        /// [high-level-req-3]
        ensures post_staking_contract.principal == staking_contract.principal + amount;
        pragma emits_is_partial;
        emits AddStake { operator, pool_address: staking_contract.pool_address, amount };
    }

    /// Staking_contract exists the stacker/operator pair.
    spec update_voter(staker: &signer, operator: address, new_voter: address) {
        let staker_address = signer::address_of(staker);
        include UpdateVoterSchema { staker: staker_address };

        let post store = global<Store>(staker_address);
        let post staking_contract = simple_map::spec_get(
            store.staking_contracts, operator
        );
        let post pool_address = staking_contract.owner_cap.pool_address;
        let post new_delegated_voter = global<stake::StakePool>(pool_address).delegated_voter;
        // property 4: The staker may update the voter of a staking contract, enabling them
        // to modify the assigned voter address and ensure it accurately reflects their desired choice.
        /// [high-level-req-4]
        ensures new_delegated_voter == new_voter;
        let old_pool_address = simple_map::spec_get(global<Store>(staker_address).staking_contracts, operator).pool_address;
        emits UpdateVoter {
            operator,
            pool_address: old_pool_address,
            old_voter: old(global<stake::StakePool>(old_pool_address).delegated_voter),
            new_voter
        };
    }

    /// Staking_contract exists the stacker/operator pair.
    /// Only active validator can update locked_until_secs.
    spec reset_lockup(staker: &signer, operator: address) {
        let staker_address = signer::address_of(staker);
        /// [high-level-req-5]
        include ContractExistsAbortsIf { staker: staker_address };
        include IncreaseLockupWithCapAbortsIf { staker: staker_address };
        let pool_address = simple_map::spec_get(global<Store>(staker_address).staking_contracts, operator).pool_address;
        emits stake::IncreaseLockup {
            pool_address,
            old_locked_until_secs: old(global<stake::StakePool>(pool_address).locked_until_secs),
            new_locked_until_secs: global<stake::StakePool>(pool_address).locked_until_secs
        };
        emits ResetLockup { operator, pool_address };
    }

    spec update_commision(staker: &signer, operator: address, new_commission_percentage: u64) {
        // Partial: the aborts of distributing the unlocked stake and of paying the commission are not specified.
        pragma aborts_if_is_partial;
        let staker_address = signer::address_of(staker);
        aborts_if new_commission_percentage > 100;
        include ContractExistsAbortsIf { staker: staker_address };
        pragma emits_is_partial;
        emits UpdateCommission {
            staker: staker_address,
            operator,
            old_commission_percentage: old(
                simple_map::spec_get(global<Store>(staker_address).staking_contracts, operator).commission_percentage
            ),
            new_commission_percentage
        };
    }

    /// Only staker, operator or the operator's beneficiary can call this.
    spec request_commission(account: &signer, staker: address, operator: address) {
        // Partial: the aborts of distributing the unlocked stake and of paying the commission are not specified.
        pragma aborts_if_is_partial;
        let account_addr = signer::address_of(account);
        aborts_if account_addr != staker && account_addr != operator
            && account_addr != spec_beneficiary_for_operator(operator);
        include ContractExistsAbortsIf { staker };
        let contract = simple_map::spec_get(global<Store>(staker).staking_contracts, operator);
        let pool = global<stake::StakePool>(contract.pool_address);
        let total_active = coin::value(pool.active) + coin::value(pool.pending_active);
        let commission = (total_active - contract.principal) * contract.commission_percentage / 100;
        let post post_contract = simple_map::spec_get(global<Store>(staker).staking_contracts, operator);
        let post post_pool = global<stake::StakePool>(contract.pool_address);
        // The commission, capped by the active stake, leaves the pool's active stake and the principal is reset to
        // the active stake net of the commission.
        ensures contract.commission_percentage != 0 ==> post_contract.principal == total_active - commission;
        ensures contract.commission_percentage != 0 ==>
            post_pool.active.value == pool.active.value - aptos_std::math64::min(commission, pool.active.value);
        ensures contract.commission_percentage == 0 ==> post_contract == contract;
    }

    spec request_commission_internal(
        operator: address,
        staking_contract: &mut StakingContract,
    ): u64 {
        // Partial: the aborts of adding the distribution and of unlocking the commission are not specified.
        pragma aborts_if_is_partial;
        include GetStakingContractAmountsAbortsIf;
        let stake_pool = global<stake::StakePool>(staking_contract.pool_address);
        let total_active_stake = coin::value(stake_pool.active) + coin::value(stake_pool.pending_active);
        let commission_amount = (total_active_stake - staking_contract.principal)
            * staking_contract.commission_percentage / 100;
        ensures result == commission_amount;
        ensures staking_contract.principal == total_active_stake - commission_amount;
        emits AddDistribution { operator, pool_address: staking_contract.pool_address, amount: commission_amount }
            if commission_amount != 0;
        emits stake::UnlockStake {
            pool_address: staking_contract.pool_address,
            amount_unlocked: aptos_std::math64::min(commission_amount, stake_pool.active.value)
        } if commission_amount != 0;
        emits RequestCommission {
            operator,
            pool_address: staking_contract.pool_address,
            accumulated_rewards: total_active_stake - old(staking_contract).principal,
            commission_amount
        } if commission_amount != 0;
    }

    /// Staking_contract exists the stacker/operator pair.
    spec unlock_rewards(staker: &signer, operator: address) {
        // Partial: the aborts of unlocking the rewards are not specified.
        pragma aborts_if_is_partial;
        let staker_address = signer::address_of(staker);
        let staking_contracts = global<Store>(staker_address).staking_contracts;
        let staking_contract = simple_map::spec_get(staking_contracts, operator);
        include ContractExistsAbortsIf { staker: staker_address };
        include GetStakingContractAmountsAbortsIf;
        let pool = global<stake::StakePool>(staking_contract.pool_address);
        let total_active = coin::value(pool.active) + coin::value(pool.pending_active);
        let commission = (total_active - staking_contract.principal) * staking_contract.commission_percentage / 100;
        let staker_rewards = total_active - staking_contract.principal - commission;
        let active_after_commission = pool.active.value - aptos_std::math64::min(commission, pool.active.value);
        let unlocked = aptos_std::math64::min(staker_rewards, active_after_commission);
        let post post_contract = simple_map::spec_get(global<Store>(staker_address).staking_contracts, operator);
        let post post_pool = global<stake::StakePool>(staking_contract.pool_address);
        // The commission and then the staker's rewards, each capped by the remaining active stake, are unlocked.
        // Uncapped, the principal is unchanged.
        ensures staker_rewards != 0 ==> post_pool.active.value == active_after_commission - unlocked;
        ensures staker_rewards != 0 ==> post_contract.principal == total_active - commission - unlocked;
    }

    /// Unless the amount is zero, the staking_contract must exist for the staker/operator pair.
    spec unlock_stake(staker: &signer, operator: address, amount: u64) {
        // Opaque, so that callers do not reason through the distribution and deposit code.
        pragma opaque;
        // Partial: the aborts of distributing, paying the commission and unlocking the stake are not specified.
        pragma aborts_if_is_partial;
        let staker_address = signer::address_of(staker);
        include amount != 0 ==> ContractExistsAbortsIf { staker: staker_address };
        let contract = simple_map::spec_get(global<Store>(staker_address).staking_contracts, operator);
        include amount != 0 ==> DistributeInternalAbortsIf { staker: staker_address, staking_contract: contract };
        // The aborts are partial, so callers learn the conditions above from these.
        ensures amount != 0 ==> old(exists<Store>(staker_address))
            && old(simple_map::spec_contains_key(global<Store>(staker_address).staking_contracts, operator))
            && !old(spec_distribute_internal_aborts(contract));
        // The commission is unlocked first, then the requested amount, each capped by the remaining active stake.
        let pool = global<stake::StakePool>(contract.pool_address);
        let total_active = coin::value(pool.active) + coin::value(pool.pending_active);
        let commission = (total_active - contract.principal) * contract.commission_percentage / 100;
        let active_after_commission = pool.active.value - aptos_std::math64::min(commission, pool.active.value);
        let unlocked = aptos_std::math64::min(amount, active_after_commission);
        let post post_contract = simple_map::spec_get(global<Store>(staker_address).staking_contracts, operator);
        let post post_pool = global<stake::StakePool>(contract.pool_address);
        /// [high-level-req-8]
        ensures amount != 0 ==> post_pool.active.value == active_after_commission - unlocked;
        ensures amount != 0 ==> post_contract.principal == total_active - commission - unlocked;
        ensures amount != 0 ==> post_contract.pool_address == contract.pool_address;
        pragma emits_is_partial;
        emits UnlockStake {
            pool_address: contract.pool_address,
            operator,
            amount: unlocked,
            commission_paid: commission
        } if amount != 0;
    }

    /// Aborts of distributing the inactive stake, up to the distribution loop.
    spec schema DistributeInternalAbortsIf {
        staker: address;
        operator: address;
        staking_contract: StakingContract;
        aborts_if spec_distribute_internal_aborts(staking_contract);
    }

    spec fun spec_distribute_internal_aborts(staking_contract: StakingContract): bool {
        let pool_address = staking_contract.pool_address;
        let stake_pool = global<stake::StakePool>(pool_address);
        // The pool of the owner capability, from which the stake is withdrawn.
        let cap_pool_address = staking_contract.owner_cap.pool_address;
        let cap_pool = global<stake::StakePool>(cap_pool_address);
        let validator_set = global<stake::ValidatorSet>(@aptos_framework);
        let inactive_state = !stake::spec_contains(validator_set.pending_active, cap_pool_address)
            && !stake::spec_contains(validator_set.active_validators, cap_pool_address)
            && !stake::spec_contains(validator_set.pending_inactive, cap_pool_address);
        !exists<stake::StakePool>(pool_address)
            || stake_pool.inactive.value + stake_pool.pending_inactive.value > MAX_U64
            || !exists<stake::StakePool>(cap_pool_address)
            || !exists<stake::ValidatorSet>(@aptos_framework)
            || (inactive_state && aptos_framework::timestamp::spec_now_seconds() >= cap_pool.locked_until_secs
                && cap_pool.inactive.value + cap_pool.pending_inactive.value > MAX_U64)
    }

    /// Staking_contract exists the stacker/operator pair.
    spec switch_operator_with_same_commission(
        staker: &signer, old_operator: address, new_operator: address
    ) {
        // TODO: Call `update_distribution_pool` and could not verify `update_distribution_pool`.
        pragma aborts_if_is_partial;
        let staker_address = signer::address_of(staker);
        include ContractExistsAbortsIf { staker: staker_address, operator: old_operator };
    }

    /// Staking_contract exists the stacker/operator pair.
    spec switch_operator(
        staker: &signer,
        old_operator: address,
        new_operator: address,
        new_commission_percentage: u64
    ) {
        // Partial: the aborts of distributing the unlocked stake, paying the commission and moving the contract are
        // not specified.
        pragma aborts_if_is_partial;
        let staker_address = signer::address_of(staker);
        include ContractExistsAbortsIf { staker: staker_address, operator: old_operator };
        aborts_if new_commission_percentage > 100;
        let store = global<Store>(staker_address);
        let staking_contracts = store.staking_contracts;
        aborts_if simple_map::spec_contains_key(staking_contracts, new_operator);
        let pre_contract = simple_map::spec_get(staking_contracts, old_operator);
        let post post_contracts = global<Store>(staker_address).staking_contracts;
        let post post_contract = simple_map::spec_get(post_contracts, new_operator);
        ensures !simple_map::spec_contains_key(post_contracts, old_operator);
        ensures simple_map::spec_contains_key(post_contracts, new_operator);
        /// [high-level-req-7]
        ensures post_contract.pool_address == pre_contract.pool_address;
        ensures post_contract.commission_percentage == new_commission_percentage;
        let pre_pool = global<stake::StakePool>(pre_contract.pool_address);
        let pre_active = coin::value(pre_pool.active) + coin::value(pre_pool.pending_active);
        let commission = (pre_active - pre_contract.principal) * pre_contract.commission_percentage / 100;
        ensures post_contract.principal == pre_active - commission;
        pragma emits_is_partial;
        emits SwitchOperator { pool_address: pre_contract.pool_address, old_operator, new_operator };
    }

    /// Requires the operator beneficiary change feature.
    spec set_beneficiary_for_operator(operator: &signer, new_beneficiary: address) {
        aborts_if !features::spec_is_enabled(features::OPERATOR_BENEFICIARY_CHANGE);
        ensures global<BeneficiaryForOperator>(signer::address_of(operator)).beneficiary_for_operator
            == new_beneficiary;
        let operator_addr = signer::address_of(operator);
        emits SetBeneficiaryForOperator {
            operator: operator_addr,
            old_beneficiary: old(if (exists<BeneficiaryForOperator>(operator_addr)) {
                global<BeneficiaryForOperator>(operator_addr).beneficiary_for_operator
            } else {
                operator_addr
            }),
            new_beneficiary
        };
    }

    /// Staking_contract exists the stacker/operator pair.
    spec pending_attribution_snapshot(staker: address, operator: address, account: address): u64 {
        include ContractExistsAbortsIf;
        let pool = simple_map::spec_get(global<Store>(staker).staking_contracts, operator).distribution_pool;
        let shares = pool_u64::spec_shares(pool, account);
        aborts_if pool.total_coins > 0 && pool.total_shares > 0
            && shares * pool.total_coins / pool.total_shares > MAX_U64;
        ensures result == pool_u64::spec_shares_to_amount_with_total_coins(pool, shares, pool.total_coins);
    }

    /// Staking_contract exists the stacker/operator pair.
    spec distribute(staker: address, operator: address) {
        // TODO: Call `distribute_internal` and could not verify `update_distribution_pool`.
        pragma aborts_if_is_partial;

        include ContractExistsAbortsIf;
    }

    /// The StakePool exists under the pool_address of StakingContract.
    /// The value of inactive and pending_inactive in the stake_pool is up to MAX_U64.
    spec distribute_internal(
        staker: address,
        operator: address,
        staking_contract: &mut StakingContract,
    ) {
        // Opaque, so that callers do not reason through the distribution loop and the deposits.
        pragma opaque;
        // TODO: Call `update_distribution_pool` and could not verify `update_distribution_pool`.
        pragma aborts_if_is_partial;
        include DistributeInternalAbortsIf;
        // The aborts are partial, so callers learn the conditions above from this.
        ensures !old(spec_distribute_internal_aborts(staking_contract));
        // Only the inactive stake is withdrawn and only the distribution pool changes.
        let pool_address = staking_contract.pool_address;
        let stake_pool = global<stake::StakePool>(pool_address);
        let post post_stake_pool = global<stake::StakePool>(pool_address);
        ensures exists<stake::StakePool>(pool_address);
        ensures post_stake_pool.active == stake_pool.active;
        ensures post_stake_pool.pending_active == stake_pool.pending_active;
        ensures staking_contract.principal == old(staking_contract).principal;
        ensures staking_contract.pool_address == old(staking_contract).pool_address;
        ensures staking_contract.owner_cap == old(staking_contract).owner_cap;
        ensures staking_contract.signer_cap == old(staking_contract).signer_cap;
        ensures staking_contract.commission_percentage == old(staking_contract).commission_percentage;
    }

    /// Staking_contract exists the stacker/operator pair.
    spec assert_staking_contract_exists(staker: address, operator: address) {
        include ContractExistsAbortsIf;
    }

    spec add_distribution(
        operator: address,
        staking_contract: &mut StakingContract,
        recipient: address,
        coins_amount: u64,
    ) {
        // Partial: the aborts of the commission transfers in `update_distribution_pool` are not specified.
        pragma aborts_if_is_partial;
        let pool_address = staking_contract.pool_address;
        aborts_if !exists<stake::StakePool>(pool_address);
        let pending_inactive = global<stake::StakePool>(pool_address).pending_inactive.value;
        aborts_if pending_inactive + coins_amount > MAX_U64;
        // If the pool is already valued at pending_inactive, the update is a no-op and buy-in sees the old pool.
        let pool = staking_contract.distribution_pool;
        let new_shares = pool_u64::spec_amount_to_shares_with_total_coins(pool, coins_amount, pool.total_coins);
        aborts_if pool.total_coins == pending_inactive && pool.total_shares + new_shares > MAX_U64;
        aborts_if pool.total_coins == pending_inactive && coins_amount > 0
            && simple_map::spec_contains_key(pool.shares, recipient)
            && simple_map::spec_get(pool.shares, recipient) + new_shares > MAX_U64;
        aborts_if pool.total_coins == pending_inactive && coins_amount > 0
            && !simple_map::spec_contains_key(pool.shares, recipient)
            && new_shares > 0 && len(pool.shareholders) >= pool.shareholders_limit;
        // Only the distribution pool changes.
        ensures staking_contract.principal == old(staking_contract).principal;
        ensures staking_contract.pool_address == old(staking_contract).pool_address;
        ensures staking_contract.owner_cap == old(staking_contract).owner_cap;
        ensures staking_contract.signer_cap == old(staking_contract).signer_cap;
        ensures staking_contract.commission_percentage
            == old(staking_contract).commission_percentage;
        /// The pool is revalued to the pending_inactive stake, then `recipient` buys in with `coins_amount`.
        ensures staking_contract.distribution_pool.total_coins
            == global<stake::StakePool>(pool_address).pending_inactive.value + coins_amount;
        emits AddDistribution { operator, pool_address, amount: coins_amount };
    }

    /// The StakePool exists under the pool_address of StakingContract.
    spec get_staking_contract_amounts_internal(staking_contract: &StakingContract): (
        u64, u64, u64
    ) {
        pragma opaque;
        include GetStakingContractAmountsAbortsIf;

        let pool_address = staking_contract.pool_address;
        let stake_pool = global<stake::StakePool>(pool_address);
        let active = coin::value(stake_pool.active);
        let pending_active = coin::value(stake_pool.pending_active);
        let total_active_stake = active + pending_active;
        let accumulated_rewards = total_active_stake - staking_contract.principal;
        let commission_amount = accumulated_rewards
            * staking_contract.commission_percentage / 100;
        ensures result_1 == total_active_stake;
        ensures result_2 == accumulated_rewards;
        ensures result_3 == commission_amount;
    }

    spec create_stake_pool(
        staker: &signer,
        operator: address,
        voter: address,
        contract_creation_seed: vector<u8>
    ): (signer, SignerCapability, OwnerCapability) {
        let staker_address = signer::address_of(staker);
        // postconditions account::create_resource_account()

        let seed_0 = bcs::to_bytes(staker_address);
        let seed_1 = concat(
            concat(concat(seed_0, bcs::to_bytes(operator)), SALT),
            contract_creation_seed
        );
        let resource_addr = account::spec_create_resource_address(
            staker_address, seed_1
        );
        include CreateStakePoolAbortsIf { resource_addr };
        ensures exists<account::Account>(resource_addr);
        let post post_account = global<account::Account>(resource_addr);
        ensures post_account.authentication_key == account::ZERO_AUTH_KEY;
        ensures post_account.signer_capability_offer.for
            == std::option::spec_some(resource_addr);

        // postconditions stake::initialize_stake_owner()
        ensures exists<stake::StakePool>(resource_addr);
        let post post_owner_cap = global<stake::OwnerCapability>(resource_addr);
        let post post_pool_address = post_owner_cap.pool_address;
        let post post_stake_pool = global<stake::StakePool>(post_pool_address);
        let post post_operator = post_stake_pool.operator_address;
        let post post_delegated_voter = post_stake_pool.delegated_voter;
        ensures resource_addr != operator ==>
            post_operator == operator;
        ensures resource_addr != voter ==>
            post_delegated_voter == voter;
        ensures signer::address_of(result_1) == resource_addr;
        ensures result_2 == SignerCapability { account: resource_addr };
        ensures result_3 == OwnerCapability { pool_address: resource_addr };
    }

    spec update_distribution_pool(
        distribution_pool: &mut Pool,
        updated_total_coins: u64,
        operator: address,
        commission_percentage: u64
    ) {
        // TODO: complex aborts conditions in the cycle.
        // pragma verify = false;
        pragma aborts_if_is_partial;
        ensures distribution_pool.total_coins == updated_total_coins;
    }

    /// The Account exists under the staker.
    /// The guid_creation_num of the account resource is up to MAX_U64.
    spec new_staking_contracts_holder(staker: &signer): Store {
        include NewStakingContractsHolderAbortsIf;
    }

    /// The store holds nine event handles of the staker account.
    spec schema NewStakingContractsHolderAbortsIf {
        staker: signer;

        let addr = signer::address_of(staker);
        include account::NewEventHandleAbortsIf { account: staker };
        aborts_if exists<account::Account>(addr)
            && global<account::Account>(addr).guid_creation_num + 9 >= account::MAX_GUID_CREATION_NUM;
    }

    /// The Store exists under the staker.
    /// a staking_contract exists for the staker/operator pair.
    spec schema ContractExistsAbortsIf {
        staker: address;
        operator: address;

        aborts_if !exists<Store>(staker);
        let staking_contracts = global<Store>(staker).staking_contracts;
        // This property may cause timeout
        aborts_if !simple_map::spec_contains_key(staking_contracts, operator);
    }

    spec schema UpdateVoterSchema {
        staker: address;
        operator: address;

        let store = global<Store>(staker);
        let staking_contract = simple_map::spec_get(store.staking_contracts, operator);
        let pool_address = staking_contract.pool_address;
        aborts_if !exists<stake::StakePool>(pool_address);
        aborts_if !exists<stake::StakePool>(staking_contract.owner_cap.pool_address);
        include ContractExistsAbortsIf;
    }

    spec schema GetStakingContractAmountsAbortsIf {
        staking_contract: StakingContract;

        let pool_address = staking_contract.pool_address;
        let stake_pool = global<stake::StakePool>(pool_address);
        let active = coin::value(stake_pool.active);
        let pending_active = coin::value(stake_pool.pending_active);
        let total_active_stake = active + pending_active;
        let accumulated_rewards = total_active_stake - staking_contract.principal;
        aborts_if !exists<stake::StakePool>(pool_address);
        aborts_if active + pending_active > MAX_U64;
        // TODO: These function causes the timeout
        aborts_if total_active_stake < staking_contract.principal;
        aborts_if accumulated_rewards * staking_contract.commission_percentage
            > MAX_U64;
    }

    spec schema IncreaseLockupWithCapAbortsIf {
        use aptos_framework::timestamp;
        staker: address;
        operator: address;

        let store = global<Store>(staker);
        let staking_contract = simple_map::spec_get(store.staking_contracts, operator);
        let pool_address = staking_contract.owner_cap.pool_address;

        // property 5: Only the owner of the stake pool has the permission to reset the lockup period of the pool.
        aborts_if !stake::stake_pool_exists(pool_address);
        aborts_if !exists<staking_config::StakingConfig>(@aptos_framework);

        let config = global<staking_config::StakingConfig>(@aptos_framework);
        let stake_pool = global<stake::StakePool>(pool_address);
        let old_locked_until_secs = stake_pool.locked_until_secs;
        let seconds = global<timestamp::CurrentTimeMicroseconds>(@aptos_framework).microseconds
            / timestamp::MICRO_CONVERSION_FACTOR;
        let new_locked_until_secs = seconds + config.recurring_lockup_duration_secs;
        aborts_if seconds + config.recurring_lockup_duration_secs > MAX_U64;
        aborts_if old_locked_until_secs > new_locked_until_secs
            || old_locked_until_secs == new_locked_until_secs;
        aborts_if !exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);

        let post post_store = global<Store>(staker);
        let post post_staking_contract = simple_map::spec_get(
            post_store.staking_contracts, operator
        );
        let post post_stake_pool = global<stake::StakePool>(
            post_staking_contract.owner_cap.pool_address
        );
        ensures post_stake_pool.locked_until_secs == new_locked_until_secs;
    }

    spec schema CreateStakingContractWithCoinsAbortsIfAndEnsures {
        staker: signer;
        operator: address;
        voter: address;
        amount: u64;
        commission_percentage: u64;
        contract_creation_seed: vector<u8>;

        aborts_if commission_percentage > 100;
        aborts_if !exists<staking_config::StakingConfig>(@aptos_framework);
        let config = global<staking_config::StakingConfig>(@aptos_framework);
        let min_stake_required = config.minimum_stake;
        aborts_if amount < min_stake_required;

        let staker_address = signer::address_of(staker);
        let account = global<account::Account>(staker_address);
        // Creating the `Store` allocates nine event handles on the staker account.
        include !exists<Store>(staker_address) ==>
            account::NewEventHandleAbortsIf { account: staker };
        aborts_if !exists<Store>(staker_address)
            && exists<account::Account>(staker_address)
            && account.guid_creation_num + 9 >= account::MAX_GUID_CREATION_NUM;
        ensures exists<Store>(staker_address);

        let store = global<Store>(staker_address);
        let staking_contracts = store.staking_contracts;
        aborts_if exists<Store>(staker_address) && simple_map::spec_contains_key(staking_contracts, operator);

        // Creating the stake pool in its resource account.
        let seed_0 = bcs::to_bytes(staker_address);
        let seed_1 = concat(concat(concat(seed_0, bcs::to_bytes(operator)), SALT), contract_creation_seed);
        let resource_addr = account::spec_create_resource_address(staker_address, seed_1);
        include CreateStakePoolAbortsIf { resource_addr };

        let post post_store = global<Store>(staker_address);
        let post post_staking_contracts = post_store.staking_contracts;
        /// [high-level-req-2]
        ensures simple_map::spec_contains_key(post_staking_contracts, operator);
        let post post_contract = simple_map::spec_get(post_staking_contracts, operator);
        ensures post_contract.principal == amount;
        ensures post_contract.commission_percentage == commission_percentage;
    }

    spec schema CreateStakePoolAbortsIf {
        resource_addr: address;
        operator: address;
        voter: address;
        contract_creation_seed: vector<u8>;

        // postconditions account::create_resource_account()
        aborts_if exists<account::Account>(resource_addr);
        include account::EnsureResourceExistsAbortsIf { addr: resource_addr };
        aborts_if len(account::ZERO_AUTH_KEY) != 32;

        // postconditions stake::initialize_stake_owner()
        aborts_if exists<stake::ValidatorConfig>(resource_addr);
        let allowed = global<stake::AllowedValidators>(@aptos_framework);
        aborts_if exists<stake::AllowedValidators>(@aptos_framework)
            && !contains(allowed.accounts, resource_addr);
        aborts_if exists<stake::StakePool>(resource_addr);
        aborts_if exists<stake::OwnerCapability>(resource_addr);
    }
}
