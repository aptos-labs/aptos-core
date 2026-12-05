spec aptos_framework::delegation_pool {
    /// <high-level-req>
    /// No.: 1
    /// Requirement: Every DelegationPool has only one corresponding StakePool stored at the same address.
    /// Criticality: Critical
    /// Implementation: Upon calling the initialize_delegation_pool function, a resource account is created from the
    /// "owner" signer to host the delegation pool resource and own the underlying stake pool.
    /// Enforcement: Audited that the address of StakePool equals address of DelegationPool and the data invariant on the DelegationPool.
    ///
    /// No.: 2
    /// Requirement: The signer capability within the delegation pool has an address equal to the address of the
    /// delegation pool.
    /// Criticality: Critical
    /// Implementation: The initialize_delegation_pool function moves the DelegationPool resource to the address
    /// associated with stake_pool_signer, which also possesses the signer capability.
    /// Enforcement: Audited that the address of signer cap equals address of DelegationPool.
    ///
    /// No.: 3
    /// Requirement: A delegator holds shares exclusively in one inactive shares pool, which could either be an already
    /// inactive pool or the pending_inactive pool.
    /// Criticality: High
    /// Implementation: The get_stake function returns the inactive stake owned by a delegator and checks which
    /// state the shares are in via the get_pending_withdrawal function.
    /// Enforcement: Audited that either inactive or pending_inactive stake after invoking the get_stake function is
    /// zero and both are never non-zero.
    ///
    /// No.: 4
    /// Requirement: The specific pool in which the delegator possesses inactive shares becomes designated as the
    /// pending withdrawal pool for that delegator.
    /// Criticality: Medium
    /// Implementation: The get_pending_withdrawal function checks if any pending withdrawal exists for a delegate
    /// address and if there is neither inactive nor pending_inactive stake, the pending_withdrawal_exists returns
    /// false.
    /// Enforcement: This has been audited.
    ///
    /// No.: 5
    /// Requirement: The existence of a pending withdrawal implies that it is associated with a pool where the
    /// delegator possesses inactive shares.
    /// Criticality: Medium
    /// Implementation: In the get_pending_withdrawal function, if withdrawal_exists is true, the function returns
    /// true and a non-zero amount
    /// Enforcement: get_pending_withdrawal has been audited.
    ///
    /// No.: 6
    /// Requirement: An inactive shares pool should have coins allocated to it; otherwise, it should become deleted.
    /// Criticality: Medium
    /// Implementation: The redeem_inactive_shares function has a check that destroys the inactive shares pool,
    /// given that it is empty.
    /// Enforcement: shares pools have been audited.
    ///
    /// No.: 7
    /// Requirement: The index of the pending withdrawal will not exceed the current OLC on DelegationPool.
    /// Criticality: High
    /// Implementation: The get_pending_withdrawal function has a check which ensures that withdrawal_olc.index <
    /// pool.observed_lockup_cycle.index.
    /// Enforcement: This has been audited.
    ///
    /// No.: 8
    /// Requirement: Slashing is not possible for inactive stakes.
    /// Criticality: Critical
    /// Implementation: The number of inactive staked coins must be greater than or equal to the
    /// total_coins_inactive of the pool.
    /// Enforcement: This has been audited.
    ///
    /// No.: 9
    /// Requirement: The delegator's active or pending inactive stake will always meet or exceed the minimum allowed
    /// value.
    /// Criticality: Medium
    /// Implementation: The add_stake, unlock and reactivate_stake functions ensure the active_shares or
    /// pending_inactive_shares balance for the delegator is greater than or equal to the MIN_COINS_ON_SHARES_POOL
    /// value.
    /// Enforcement: Audited the comparison of active_shares or inactive_shares balance for the delegator with the
    /// MIN_COINS_ON_SHARES_POOL value.
    ///
    /// No.: 10
    /// Requirement: The delegation pool exists at a given address.
    /// Criticality: Low
    /// Implementation: Functions that operate on the DelegationPool abort if there is no DelegationPool struct
    /// under the given pool_address.
    /// Enforcement: Audited that there is no DelegationPool structure assigned to the pool_address given as a
    /// parameter.
    ///
    /// No.: 11
    /// Requirement: The initialization of the delegation pool is contingent upon enabling the delegation pools
    /// feature.
    /// Criticality: Critical
    /// Implementation: The initialize_delegation_pool function should proceed if the DELEGATION_POOLS feature is
    /// enabled.
    /// Enforcement: This has been audited.
    /// </high-level-req>
    ///
    spec module {
        /// [high-level-req-1]
        invariant forall addr: address: exists<DelegationPool>(addr) ==> exists<stake::StakePool>(addr);
        /// [high-level-req-2]
        invariant forall addr: address:
            exists<DelegationPool>(addr) ==> global<DelegationPool>(addr).stake_pool_signer_cap.account == addr;
    }

    /// The lockup cycle, the stake pool capability and the commission rate are unchanged.
    spec schema DelegationPoolFrame {
        pool: DelegationPool;
        ensures pool.observed_lockup_cycle == old(pool).observed_lockup_cycle;
        ensures pool.stake_pool_signer_cap == old(pool).stake_pool_signer_cap;
        ensures pool.operator_commission_percentage == old(pool).operator_commission_percentage;
    }

    spec buy_in_active_shares(pool: &mut DelegationPool, shareholder: address, coins_amount: u64): u128 {
        pragma opaque;
        pragma aborts_if_is_partial;
        include DelegationPoolFrame;
        ensures pool.inactive_shares == old(pool).inactive_shares;
        ensures pool.pending_withdrawals == old(pool).pending_withdrawals;
        ensures pool.total_coins_inactive == old(pool).total_coins_inactive;
        ensures result == pool_u64::spec_amount_to_shares_with_total_coins(
            old(pool).active_shares, coins_amount, old(pool).active_shares.total_coins);
        ensures result == 0 ==> pool.active_shares == old(pool).active_shares;
        ensures result > 0 ==> pool.active_shares.total_coins == old(pool).active_shares.total_coins + coins_amount;
    }

    spec buy_in_pending_inactive_shares(pool: &mut DelegationPool, shareholder: address, coins_amount: u64): u128 {
        pragma opaque;
        pragma aborts_if_is_partial;
        include DelegationPoolFrame;
        ensures pool.active_shares == old(pool).active_shares;
    }

    spec redeem_active_shares(pool: &mut DelegationPool, shareholder: address, coins_amount: u64): u64 {
        pragma opaque;
        pragma aborts_if_is_partial;
        include DelegationPoolFrame;
        ensures pool.inactive_shares == old(pool).inactive_shares;
        ensures pool.pending_withdrawals == old(pool).pending_withdrawals;
        ensures pool.total_coins_inactive == old(pool).total_coins_inactive;
    }

    spec get_delegators_allowlist {
        // Iterating a `SmartTable` reads fields of an intrinsic map, which verified code cannot do yet.
        pragma verify = false;
    }

    /// The fee is a fraction of the added amount, and zero unless the validator earns rewards this epoch.
    spec get_add_stake_fee(pool_address: address, amount: u64): u64 {
        pragma opaque;
        pragma aborts_if_is_partial;
        include staking_config::StakingRewardsConfigRequirement;
        ensures result <= amount;
        ensures !stake::spec_is_current_epoch_validator(pool_address) ==> result == 0;
    }

    spec add_stake(delegator: &signer, pool_address: address, amount: u64) {
        include staking_config::StakingRewardsConfigRequirement;
    }

    /// Synchronization detects rewards on the stake pool and assigns them to the shares pools. The
    /// observed lockup cycle advances, with a fresh empty pool for `pending_inactive` stake, exactly when
    /// new inactive stake appeared on the stake pool.
    spec synchronize_delegation_pool(pool_address: address) {
        pragma opaque;
        pragma aborts_if_is_partial;
        aborts_if !exists<DelegationPool>(pool_address);
        let old_pool = global<DelegationPool>(pool_address);
        let post pool = global<DelegationPool>(pool_address);
        let post stake_pool = global<stake::StakePool>(pool_address);
        let lockup_cycle_ended = global<stake::StakePool>(pool_address).inactive.value > old_pool.total_coins_inactive;
        aborts_if global<stake::StakePool>(pool_address).inactive.value < old_pool.total_coins_inactive;
        ensures pool.stake_pool_signer_cap == old_pool.stake_pool_signer_cap;
        ensures lockup_cycle_ended ==>
            pool.observed_lockup_cycle.index == old_pool.observed_lockup_cycle.index + 1;
        ensures !lockup_cycle_ended ==>
            pool.observed_lockup_cycle.index == old_pool.observed_lockup_cycle.index;
        ensures lockup_cycle_ended ==>
            table::spec_contains(pool.inactive_shares, pool.observed_lockup_cycle)
                && table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle).total_coins == 0
                && table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle).total_shares == 0;
        ensures lockup_cycle_ended ==> pool.total_coins_inactive == stake_pool.inactive.value;
        ensures spec_next_commission_percentage_effective(pool_address) ==>
            pool.operator_commission_percentage
                == global<NextCommissionPercentage>(pool_address).commission_percentage_next_lockup_cycle;
        ensures !spec_next_commission_percentage_effective(pool_address) ==>
            pool.operator_commission_percentage == old_pool.operator_commission_percentage;
    }

    spec fun spec_next_commission_percentage_effective(pool_address: address): bool {
        exists<NextCommissionPercentage>(pool_address)
            && timestamp::spec_now_seconds() >= global<NextCommissionPercentage>(pool_address).effective_after_secs
    }

    /// A pending withdrawal from an ended lockup cycle is withdrawn in full and removed. Only the
    /// inactive pool of that cycle changes; the active pool, the pool of the current cycle and
    /// the other pending withdrawals are unchanged.
    spec execute_pending_withdrawal(pool: &mut DelegationPool, delegator_address: address) {
        pragma opaque;
        pragma aborts_if_is_partial;
        let olc = pool.observed_lockup_cycle;
        let withdrawal_exists = table::spec_contains(pool.pending_withdrawals, delegator_address);
        let withdrawal_olc = table::spec_get(pool.pending_withdrawals, delegator_address);
        let executes = withdrawal_exists && withdrawal_olc.index < olc.index;
        ensures !executes ==> pool == old(pool);
        ensures pool.active_shares == old(pool).active_shares;
        ensures pool.observed_lockup_cycle == olc;
        ensures pool.operator_commission_percentage == old(pool).operator_commission_percentage;
        ensures pool.stake_pool_signer_cap == old(pool).stake_pool_signer_cap;
        ensures table::spec_contains(old(pool).inactive_shares, olc) ==>
            table::spec_contains(pool.inactive_shares, olc)
                && table::spec_get(pool.inactive_shares, olc) == table::spec_get(old(pool).inactive_shares, olc);
        ensures forall addr: address where addr != delegator_address:
            table::spec_contains(pool.pending_withdrawals, addr) == table::spec_contains(old(pool).pending_withdrawals, addr)
                && table::spec_get(pool.pending_withdrawals, addr) == table::spec_get(old(pool).pending_withdrawals, addr);
        ensures executes && pool_u64::spec_shares(table::spec_get(old(pool).inactive_shares, withdrawal_olc), delegator_address) > 0
            ==> !table::spec_contains(pool.pending_withdrawals, delegator_address);
    }
}
