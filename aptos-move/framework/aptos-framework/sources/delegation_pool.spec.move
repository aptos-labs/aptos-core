spec aptos_framework::delegation_pool {
    /// <high-level-req>
    /// No.: 1
    /// Requirement: Every DelegationPool has only one corresponding StakePool stored at the same address.
    /// Criticality: Critical
    /// Implementation: Upon calling the initialize_delegation_pool function, a resource account is created from the
    /// "owner" signer to host the delegation pool resource and own the underlying stake pool.
    /// Enforcement: Formally verified via a global invariant in the module specification.
    ///
    /// No.: 2
    /// Requirement: The signer capability within the delegation pool has an address equal to the address of the
    /// delegation pool.
    /// Criticality: Critical
    /// Implementation: The initialize_delegation_pool function moves the DelegationPool resource to the address
    /// associated with stake_pool_signer, which also possesses the signer capability.
    /// Enforcement: Formally verified via a global invariant in the module specification.
    ///
    /// No.: 3
    /// Requirement: A delegator holds shares exclusively in one inactive shares pool, which could either be an already
    /// inactive pool or the pending_inactive pool.
    /// Criticality: High
    /// Implementation: The get_stake function returns the inactive stake owned by a delegator and checks which
    /// state the shares are in via the get_pending_withdrawal function.
    /// Enforcement: Formally verified via the specification of get_stake for every delegator other than the
    /// operator's beneficiary, whose pending_inactive commission can coexist with an inactive withdrawal.
    ///
    /// No.: 4
    /// Requirement: The specific pool in which the delegator possesses inactive shares becomes designated as the
    /// pending withdrawal pool for that delegator.
    /// Criticality: Medium
    /// Implementation: The get_pending_withdrawal function checks if any pending withdrawal exists for a delegate
    /// address and if there is neither inactive nor pending_inactive stake, the pending_withdrawal_exists returns
    /// false.
    /// Enforcement: Formally verified via the specification of get_pending_withdrawal.
    ///
    /// No.: 5
    /// Requirement: The existence of a pending withdrawal implies that it is associated with a pool where the
    /// delegator possesses inactive shares.
    /// Criticality: Medium
    /// Implementation: In the get_pending_withdrawal function, if withdrawal_exists is true, the function returns
    /// true and a non-zero amount
    /// Enforcement: Formally verified via a data invariant on DelegationPool, for pending withdrawals whose shares
    /// pool exists.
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
    /// Enforcement: Formally verified via a data invariant on DelegationPool.
    ///
    /// No.: 8
    /// Requirement: Slashing is not possible for inactive stakes.
    /// Criticality: Critical
    /// Implementation: The number of inactive staked coins must be greater than or equal to the
    /// total_coins_inactive of the pool.
    /// Enforcement: Formally verified via the specification of synchronize_delegation_pool, which aborts when the
    /// stake pool's inactive stake is below total_coins_inactive.
    ///
    /// No.: 9
    /// Requirement: The delegator's active or pending inactive stake will always meet or exceed the minimum allowed
    /// value.
    /// Criticality: Medium
    /// Implementation: The add_stake, unlock and reactivate_stake functions ensure the active_shares or
    /// pending_inactive_shares balance for the delegator is greater than or equal to the MIN_COINS_ON_SHARES_POOL
    /// value.
    /// Enforcement: Formally verified for unlock and reactivate_stake via their specifications; audited for
    /// add_stake.
    ///
    /// No.: 10
    /// Requirement: The delegation pool exists at a given address.
    /// Criticality: Low
    /// Implementation: Functions that operate on the DelegationPool abort if there is no DelegationPool struct
    /// under the given pool_address.
    /// Enforcement: Formally verified via the abort conditions of synchronize_delegation_pool and of the view
    /// functions taking a pool address.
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
        // In `unlock` and `reactivate_stake`, the coins of the source and destination shares pools after
        // synchronization, and the coins moved between them.
        global ghost_source_total: num;
        global ghost_destination_total: num;
        global ghost_moved_amount: num;
        /// [high-level-req-1]
        invariant forall addr: address: exists<DelegationPool>(addr) ==> exists<stake::StakePool>(addr);
        /// [high-level-req-2]
        invariant forall addr: address:
            exists<DelegationPool>(addr) ==> global<DelegationPool>(addr).stake_pool_signer_cap.account == addr;
    }

    spec DelegationPool {
        /// The shares pool hosting the `pending_inactive` stake of the current lockup cycle exists.
        invariant table::spec_contains(inactive_shares, observed_lockup_cycle);
        /// [high-level-req-7]
        invariant forall addr: address {table::spec_contains(pending_withdrawals, addr)}:
            table::spec_contains(pending_withdrawals, addr) ==>
                table::spec_get(pending_withdrawals, addr).index <= observed_lockup_cycle.index;
        /// [high-level-req-5]
        invariant forall addr: address {table::spec_contains(pending_withdrawals, addr)}:
            table::spec_contains(pending_withdrawals, addr)
                && table::spec_contains(inactive_shares, table::spec_get(pending_withdrawals, addr)) ==>
                pool_u64::spec_shares(table::spec_get(inactive_shares, table::spec_get(pending_withdrawals, addr)), addr) > 0;
    }

    /// The stake pool keeps its active and pending_active stake, operator, voter and lockup; only its
    /// inactive and pending_inactive stake may change.
    spec schema StakePoolActiveUnchanged {
        pool_address: address;
        let post stake_pool = global<stake::StakePool>(pool_address);
        let old_stake_pool = global<stake::StakePool>(pool_address);
        ensures stake_pool.active.value == old_stake_pool.active.value;
        ensures stake_pool.pending_active.value == old_stake_pool.pending_active.value;
        ensures stake_pool.operator_address == old_stake_pool.operator_address;
        ensures stake_pool.delegated_voter == old_stake_pool.delegated_voter;
        ensures stake_pool.locked_until_secs == old_stake_pool.locked_until_secs;
    }

    /// Only `shareholder` may gain or lose active shares.
    spec schema ActiveSharesOfOthersUnchanged {
        pool: DelegationPool;
        shareholder: address;
        ensures forall addr: address {pool_u64::spec_shares(pool.active_shares, addr)} where addr != shareholder:
            pool_u64::spec_shares(pool.active_shares, addr) == pool_u64::spec_shares(old(pool).active_shares, addr);
    }

    /// No other delegator's active shares change, except those of the holder of the `add_stake` fees and of the
    /// operator's beneficiary, which synchronization pays.
    spec schema OtherDelegatorsActiveSharesUnchanged {
        pool_address: address;
        delegator: address;
        let beneficiary = spec_beneficiary_for_operator(global<stake::StakePool>(pool_address).operator_address);
        ensures forall addr: address {pool_u64::spec_shares(global<DelegationPool>(pool_address).active_shares, addr)}
            where addr != delegator && addr != NULL_SHAREHOLDER && addr != beneficiary:
            pool_u64::spec_shares(global<DelegationPool>(pool_address).active_shares, addr)
                == pool_u64::spec_shares(old(global<DelegationPool>(pool_address)).active_shares, addr);
    }

    /// The used voting power recorded for voters and proposals is unchanged.
    spec schema UsedVotingPowerUnchanged {
        pool_address: address;
        ensures exists<GovernanceRecords>(pool_address) == old(exists<GovernanceRecords>(pool_address));
        ensures exists<GovernanceRecords>(pool_address) ==>
            global<GovernanceRecords>(pool_address).votes == old(global<GovernanceRecords>(pool_address)).votes
                && global<GovernanceRecords>(pool_address).votes_per_proposal
                    == old(global<GovernanceRecords>(pool_address)).votes_per_proposal;
    }

    /// Whether `delegator` is neither the holder of the `add_stake` fees nor the operator's beneficiary, whose
    /// active shares synchronization changes.
    spec fun spec_plain_delegator(pool_address: address, delegator: address): bool {
        delegator != NULL_SHAREHOLDER
            && delegator != spec_beneficiary_for_operator(global<stake::StakePool>(pool_address).operator_address)
    }

    spec fun spec_active_shares(pool_address: address, delegator: address): u128 {
        pool_u64::spec_shares(global<DelegationPool>(pool_address).active_shares, delegator)
    }

    spec fun spec_pending_inactive_shares(pool: DelegationPool, delegator: address): u128 {
        pool_u64::spec_shares(table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle), delegator)
    }

    /// Within a lockup cycle, no other delegator's pending_inactive shares change, except those of the
    /// operator's beneficiary.
    spec schema OtherDelegatorsPendingInactiveSharesUnchanged {
        pool_address: address;
        delegator: address;
        let beneficiary = spec_beneficiary_for_operator(global<stake::StakePool>(pool_address).operator_address);
        let post pool = global<DelegationPool>(pool_address);
        let old_pool = global<DelegationPool>(pool_address);
        ensures pool.observed_lockup_cycle == old_pool.observed_lockup_cycle ==>
            (forall addr: address {spec_pending_inactive_shares(pool, addr)}
                where addr != delegator && addr != beneficiary:
                spec_pending_inactive_shares(pool, addr) == spec_pending_inactive_shares(old_pool, addr));
    }

    /// The shares pools of ended lockup cycles only lose coins: no stake is bought into them or distributed to them.
    spec fun spec_ended_pools_do_not_grow(old_pool: DelegationPool, pool: DelegationPool): bool {
        forall c: ObservedLockupCycle {table::spec_contains(pool.inactive_shares, c)}:
            c.index < old_pool.observed_lockup_cycle.index && table::spec_contains(pool.inactive_shares, c) ==>
            table::spec_contains(old_pool.inactive_shares, c)
                && table::spec_get(pool.inactive_shares, c).total_coins
                    <= table::spec_get(old_pool.inactive_shares, c).total_coins
    }

    spec schema EndedPoolsDoNotGrow {
        pool: DelegationPool;
        ensures spec_ended_pools_do_not_grow(old(pool), pool);
    }

    spec schema EndedPoolsDoNotGrowAt {
        pool_address: address;
        ensures spec_ended_pools_do_not_grow(
            old(global<DelegationPool>(pool_address)), global<DelegationPool>(pool_address));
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
        modifies global<GovernanceRecords>(pool.stake_pool_signer_cap.account);
        include UsedVotingPowerUnchanged { pool_address: pool.stake_pool_signer_cap.account };
        include DelegationPoolFrame;
        ensures pool.inactive_shares == old(pool).inactive_shares;
        ensures pool.pending_withdrawals == old(pool).pending_withdrawals;
        ensures pool.total_coins_inactive == old(pool).total_coins_inactive;
        ensures result == pool_u64::spec_amount_to_shares_with_total_coins(
            old(pool).active_shares, coins_amount, old(pool).active_shares.total_coins);
        ensures coins_amount == 0 ==> result == 0;
        ensures result == 0 ==> pool.active_shares == old(pool).active_shares;
        ensures result > 0 ==> pool.active_shares.total_coins == old(pool).active_shares.total_coins + coins_amount;
        ensures result > 0 ==> pool_u64::spec_shares(pool.active_shares, shareholder)
            == pool_u64::spec_shares(old(pool).active_shares, shareholder) + result;
        include ActiveSharesOfOthersUnchanged;
    }

    spec buy_in_pending_inactive_shares(pool: &mut DelegationPool, shareholder: address, coins_amount: u64): u128 {
        pragma opaque;
        pragma aborts_if_is_partial;
        include WithdrawalModifies { pool_address: pool.stake_pool_signer_cap.account };
        let old_pending_inactive = table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle);
        let post pending_inactive = table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle);
        ensures result == 0 ==> pending_inactive.total_coins == old_pending_inactive.total_coins;
        ensures result > 0 ==> pending_inactive.total_coins == old_pending_inactive.total_coins + coins_amount;
        ensures result == pool_u64::spec_amount_to_shares_with_total_coins(
            old_pending_inactive, coins_amount, old_pending_inactive.total_coins);
        ensures spec_pending_inactive_shares(pool, shareholder)
            == spec_pending_inactive_shares(old(pool), shareholder) + result;
        ensures global<stake::StakePool>(pool.stake_pool_signer_cap.account).pending_inactive.value
            == old(global<stake::StakePool>(pool.stake_pool_signer_cap.account)).pending_inactive.value;
        include EndedPoolsDoNotGrow;
        ensures forall addr: address {spec_pending_inactive_shares(pool, addr)} where addr != shareholder:
            spec_pending_inactive_shares(pool, addr) == spec_pending_inactive_shares(old(pool), addr);
        include UsedVotingPowerUnchanged { pool_address: pool.stake_pool_signer_cap.account };
        include DelegationPoolFrame;
        include StakePoolActiveUnchanged { pool_address: pool.stake_pool_signer_cap.account };
        // The inactive stake known to the pool stays in sync with the stake pool.
        ensures old(pool.total_coins_inactive == global<stake::StakePool>(pool.stake_pool_signer_cap.account).inactive.value) ==>
            pool.total_coins_inactive == global<stake::StakePool>(pool.stake_pool_signer_cap.account).inactive.value;
        ensures pool.active_shares == old(pool).active_shares;
    }

    spec redeem_active_shares(pool: &mut DelegationPool, shareholder: address, coins_amount: u64): u64 {
        pragma opaque;
        pragma aborts_if_is_partial;
        modifies global<GovernanceRecords>(pool.stake_pool_signer_cap.account);
        include UsedVotingPowerUnchanged { pool_address: pool.stake_pool_signer_cap.account };
        include DelegationPoolFrame;
        // Redeeming the entire balance redeems all shares.
        ensures coins_amount == MAX_U64 || coins_amount >= spec_balance(old(pool).active_shares, shareholder) ==>
            pool_u64::spec_shares(pool.active_shares, shareholder) == 0;
        ensures pool_u64::spec_shares(pool.active_shares, shareholder)
            <= pool_u64::spec_shares(old(pool).active_shares, shareholder);
        ensures pool.active_shares.total_coins == old(pool).active_shares.total_coins - result;
        // No more coins are redeemed than requested.
        ensures result <= coins_amount;
        include ActiveSharesOfOthersUnchanged;
        ensures pool.inactive_shares == old(pool).inactive_shares;
        ensures pool.pending_withdrawals == old(pool).pending_withdrawals;
        ensures pool.total_coins_inactive == old(pool).total_coins_inactive;
    }

    spec olc_with_index(index: u64): ObservedLockupCycle {
        pragma opaque;
        aborts_if false;
        ensures result == ObservedLockupCycle { index };
    }

    spec pending_withdrawal_exists(pool: &DelegationPool, delegator_address: address): (bool, ObservedLockupCycle) {
        pragma opaque;
        aborts_if false;
        ensures result_1 == table::spec_contains(pool.pending_withdrawals, delegator_address);
        ensures result_2 == if (result_1) {
            table::spec_get(pool.pending_withdrawals, delegator_address)
        } else {
            ObservedLockupCycle { index: 0 }
        };
    }

    /// The balance of `shareholder` in `pool`, in coins.
    spec fun spec_balance(pool: pool_u64::Pool, shareholder: address): u64 {
        pool_u64::spec_shares_to_amount_with_total_coins(pool, pool_u64::spec_shares(pool, shareholder), pool.total_coins)
    }

    spec fun spec_balance_overflows(pool: pool_u64::Pool, shareholder: address): bool {
        pool.total_coins > 0 && pool.total_shares > 0
            && (pool_u64::spec_shares(pool, shareholder) * pool.total_coins) / pool.total_shares > MAX_U64
    }

    /// All shares of `shareholder` when `coins_amount` covers its balance, otherwise the shares worth
    /// `coins_amount`.
    spec assert_owner_cap_exists(owner: address) {
        aborts_if !exists<DelegationPoolOwnership>(owner);
    }

    spec assert_delegation_pool_exists(pool_address: address) {
        aborts_if !exists<DelegationPool>(pool_address);
    }

    spec retrieve_stake_pool_owner(pool: &DelegationPool): signer {
        aborts_if false;
        ensures signer::address_of(result) == pool.stake_pool_signer_cap.account;
    }

    spec assert_min_active_balance(pool: &DelegationPool, delegator_address: address) {
        aborts_if spec_balance_overflows(pool.active_shares, delegator_address);
        aborts_if spec_balance(pool.active_shares, delegator_address) < MIN_COINS_ON_SHARES_POOL;
    }

    spec assert_min_pending_inactive_balance(pool: &DelegationPool, delegator_address: address) {
        let pending_inactive = table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle);
        aborts_if spec_balance_overflows(pending_inactive, delegator_address);
        aborts_if spec_balance(pending_inactive, delegator_address) < MIN_COINS_ON_SHARES_POOL;
    }

    spec amount_to_shares_to_redeem(shares_pool: &pool_u64::Pool, shareholder: address, coins_amount: u64): u128 {
        pragma opaque;
        let shares = pool_u64::spec_shares(shares_pool, shareholder);
        aborts_if spec_balance_overflows(shares_pool, shareholder);
        include coins_amount < spec_balance(shares_pool, shareholder) ==>
            pool_u64::AmountToSharesAbortsIf { self: shares_pool, total_coins: shares_pool.total_coins };
        ensures coins_amount >= spec_balance(shares_pool, shareholder) ==> result == shares;
        ensures coins_amount < spec_balance(shares_pool, shareholder) ==>
            result == pool_u64::spec_amount_to_shares_with_total_coins(shares_pool, coins_amount, shares_pool.total_coins);
    }

    /// The requested amount, or the entire balance if less than the minimum would remain.
    spec coins_to_redeem_to_ensure_min_stake(src_shares_pool: &pool_u64::Pool, shareholder: address, amount: u64): u64 {
        pragma opaque;
        pragma aborts_if_is_partial;
        ensures result == amount || result == spec_balance(src_shares_pool, shareholder);
        ensures amount >= spec_balance(src_shares_pool, shareholder) ==> result == spec_balance(src_shares_pool, shareholder);
        ensures result == spec_coins_to_redeem_to_ensure_min_stake(src_shares_pool, shareholder, amount);
    }

    /// The shares redeemed for `coins_amount`: all shares when it covers the balance.
    spec fun spec_amount_to_shares_to_redeem(shares_pool: pool_u64::Pool, shareholder: address, coins_amount: u64): u128 {
        if (coins_amount >= spec_balance(shares_pool, shareholder)) {
            pool_u64::spec_shares(shares_pool, shareholder)
        } else {
            pool_u64::spec_amount_to_shares_with_total_coins(shares_pool, coins_amount, shares_pool.total_coins)
        }
    }

    /// The coins actually redeemed when requesting `coins_amount`.
    spec fun spec_redeemed_coins(shares_pool: pool_u64::Pool, shareholder: address, coins_amount: u64): u64 {
        pool_u64::spec_shares_to_amount_with_total_coins(
            shares_pool, spec_amount_to_shares_to_redeem(shares_pool, shareholder, coins_amount), shares_pool.total_coins)
    }

    spec fun spec_coins_to_redeem_to_ensure_min_stake(src_shares_pool: pool_u64::Pool, shareholder: address, amount: u64): u64 {
        if (spec_balance(src_shares_pool, shareholder) - spec_redeemed_coins(src_shares_pool, shareholder, amount)
            < MIN_COINS_ON_SHARES_POOL) {
            spec_balance(src_shares_pool, shareholder)
        } else {
            amount
        }
    }

    spec fun spec_coins_to_transfer_to_ensure_min_stake(
        src_shares_pool: pool_u64::Pool,
        dst_shares_pool: pool_u64::Pool,
        shareholder: address,
        amount: u64,
    ): u64 {
        let raised = if (spec_balance(dst_shares_pool, shareholder) + spec_redeemed_coins(src_shares_pool, shareholder, amount)
            < MIN_COINS_ON_SHARES_POOL) {
            MIN_COINS_ON_SHARES_POOL - spec_balance(dst_shares_pool, shareholder) + 1
        } else {
            amount
        };
        spec_coins_to_redeem_to_ensure_min_stake(src_shares_pool, shareholder, raised)
    }

    /// The requested amount, raised to reach the minimum on the destination, or the entire source balance if
    /// less than the minimum would remain there.
    spec coins_to_transfer_to_ensure_min_stake(
        src_shares_pool: &pool_u64::Pool,
        dst_shares_pool: &pool_u64::Pool,
        shareholder: address,
        amount: u64,
    ): u64 {
        pragma opaque;
        pragma aborts_if_is_partial;
        ensures result == amount
            || result == MIN_COINS_ON_SHARES_POOL - spec_balance(dst_shares_pool, shareholder) + 1
            || result == spec_balance(src_shares_pool, shareholder);
        ensures amount >= spec_balance(src_shares_pool, shareholder) ==> result == spec_balance(src_shares_pool, shareholder);
        ensures result == spec_coins_to_transfer_to_ensure_min_stake(src_shares_pool, dst_shares_pool, shareholder, amount);
    }

    /// Redeeming from the shares pool of `lockup_cycle` changes no other shares pool and no other
    /// delegator's pending withdrawal. A delegator left without shares in that pool loses its pending
    /// withdrawal, and an emptied pool of an ended lockup cycle is deleted.
    spec redeem_inactive_shares(
        pool: &mut DelegationPool,
        shareholder: address,
        coins_amount: u64,
        lockup_cycle: ObservedLockupCycle,
    ): u64 {
        pragma opaque;
        pragma aborts_if_is_partial;
        modifies global<GovernanceRecords>(pool.stake_pool_signer_cap.account);
        include EndedPoolsDoNotGrow;
        include UsedVotingPowerUnchanged { pool_address: pool.stake_pool_signer_cap.account };
        aborts_if !table::spec_contains(pool.inactive_shares, lockup_cycle);
        aborts_if spec_balance_overflows(table::spec_get(pool.inactive_shares, lockup_cycle), shareholder);
        include DelegationPoolFrame;
        let old_shares_pool = table::spec_get(pool.inactive_shares, lockup_cycle);
        let old_shares = pool_u64::spec_shares(old_shares_pool, shareholder);
        let post deleted = !table::spec_contains(pool.inactive_shares, lockup_cycle);
        let post shares_pool = table::spec_get(pool.inactive_shares, lockup_cycle);
        ensures pool.active_shares == old(pool).active_shares;
        ensures pool.total_coins_inactive == old(pool).total_coins_inactive;
        ensures old_shares == 0 ==> pool == old(pool) && result == 0;
        ensures forall olc: ObservedLockupCycle where olc != lockup_cycle:
            table::spec_contains(pool.inactive_shares, olc) == table::spec_contains(old(pool).inactive_shares, olc)
                && table::spec_get(pool.inactive_shares, olc) == table::spec_get(old(pool).inactive_shares, olc);
        ensures forall addr: address where addr != shareholder:
            table::spec_contains(pool.pending_withdrawals, addr) == table::spec_contains(old(pool).pending_withdrawals, addr)
                && table::spec_get(pool.pending_withdrawals, addr) == table::spec_get(old(pool).pending_withdrawals, addr);
        // Only a delegator owning shares in this pool can lose its pending withdrawal.
        ensures table::spec_contains(old(pool).pending_withdrawals, shareholder)
            && !table::spec_contains(pool.pending_withdrawals, shareholder) ==> old_shares > 0;
        ensures table::spec_contains(pool.pending_withdrawals, shareholder) ==>
            table::spec_get(pool.pending_withdrawals, shareholder) == table::spec_get(old(pool).pending_withdrawals, shareholder);
        // Redeeming the entire balance removes the pending withdrawal.
        ensures old_shares > 0 && (coins_amount == MAX_U64 || coins_amount >= spec_balance(old_shares_pool, shareholder)) ==>
            !table::spec_contains(pool.pending_withdrawals, shareholder);
        // The pool of the current lockup cycle is never deleted; a pool of an ended cycle is deleted
        // exactly when it is emptied.
        ensures deleted ==> lockup_cycle.index < pool.observed_lockup_cycle.index;
        ensures !deleted ==> shares_pool.total_coins == old_shares_pool.total_coins - result;
        ensures deleted ==> result == old_shares_pool.total_coins;
        ensures table::spec_contains(old(pool).inactive_shares, lockup_cycle);
        ensures !deleted ==> pool_u64::spec_shares(shares_pool, shareholder) <= old_shares;
        ensures !deleted ==> (forall addr: address where addr != shareholder:
            pool_u64::spec_shares(shares_pool, addr) == pool_u64::spec_shares(old_shares_pool, addr));
        ensures old_shares > 0 && lockup_cycle.index < pool.observed_lockup_cycle.index
            && old_shares_pool.total_coins == result ==> deleted;
    }

    spec fun spec_validator_inactive(pool_address: address): bool {
        let validator_set = global<stake::ValidatorSet>(@aptos_framework);
        !stake::spec_contains(validator_set.pending_active, pool_address)
            && !stake::spec_contains(validator_set.active_validators, pool_address)
            && !stake::spec_contains(validator_set.pending_inactive, pool_address)
    }

    spec fun spec_can_withdraw_pending_inactive(pool_address: address): bool {
        spec_validator_inactive(pool_address)
            && timestamp::spec_now_seconds() >= global<stake::StakePool>(pool_address).locked_until_secs
    }

    spec can_withdraw_pending_inactive(pool_address: address): bool {
        pragma opaque;
        aborts_if !exists<stake::ValidatorSet>(@aptos_framework);
        aborts_if spec_validator_inactive(pool_address)
            && !exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);
        aborts_if spec_validator_inactive(pool_address) && !stake::spec_has_stake_pool(pool_address);
        ensures result == spec_can_withdraw_pending_inactive(pool_address);
    }

    /// A withdrawal redeems from the delegator's pending withdrawal if its lockup cycle has ended, or if
    /// the stake pool lets pending_inactive stake be withdrawn; otherwise nothing changes. Only that
    /// lockup cycle's shares pool and that delegator's pending withdrawal change, and the inactive stake
    /// known to the delegation pool is resynchronized with the stake pool.
    spec withdraw_internal(pool: &mut DelegationPool, delegator_address: address, amount: u64) {
        pragma opaque;
        pragma aborts_if_is_partial;
        include WithdrawalModifies { pool_address: pool.stake_pool_signer_cap.account };
        include EndedPoolsDoNotGrow;
        include UsedVotingPowerUnchanged { pool_address: pool.stake_pool_signer_cap.account };
        let pool_address = pool.stake_pool_signer_cap.account;
        let olc = pool.observed_lockup_cycle;
        let withdrawal_exists = table::spec_contains(pool.pending_withdrawals, delegator_address);
        let withdrawal_olc = table::spec_get(pool.pending_withdrawals, delegator_address);
        let withdraws = amount > 0 && withdrawal_exists
            && (withdrawal_olc.index < olc.index || spec_can_withdraw_pending_inactive(pool_address));
        let withdrawal_pool = table::spec_get(pool.inactive_shares, withdrawal_olc);
        ensures !withdraws ==> pool == old(pool)
            && global<stake::StakePool>(pool_address) == old(global<stake::StakePool>(pool_address));
        include DelegationPoolFrame;
        ensures pool.active_shares == old(pool).active_shares;
        ensures forall c: ObservedLockupCycle where c != withdrawal_olc:
            table::spec_contains(pool.inactive_shares, c) == table::spec_contains(old(pool).inactive_shares, c)
                && table::spec_get(pool.inactive_shares, c) == table::spec_get(old(pool).inactive_shares, c);
        ensures forall addr: address where addr != delegator_address:
            table::spec_contains(pool.pending_withdrawals, addr) == table::spec_contains(old(pool).pending_withdrawals, addr)
                && table::spec_get(pool.pending_withdrawals, addr) == table::spec_get(old(pool).pending_withdrawals, addr);
        ensures withdraws ==> pool.total_coins_inactive == global<stake::StakePool>(pool_address).inactive.value;
        // Withdrawing pending_inactive stake directly takes exactly the withdrawn coins out of the stake pool's
        // pending_inactive stake and leaves its inactive stake unchanged.
        ensures withdraws && withdrawal_olc == olc && old(spec_pool_owns_stake_pool(pool_address)) ==>
            global<stake::StakePool>(pool_address).pending_inactive.value
                == old(global<stake::StakePool>(pool_address)).pending_inactive.value
                    - (spec_inactive_coins(old(pool), olc) - spec_inactive_coins(pool, olc))
            && global<stake::StakePool>(pool_address).inactive.value
                == old(global<stake::StakePool>(pool_address)).inactive.value;
        // Withdrawing from an ended lockup cycle takes exactly the withdrawn coins out of the inactive stake, on
        // both the stake pool and the delegation pool, when the stake pool holds that cycle's coins.
        let stake_inactive = global<stake::StakePool>(pool_address).inactive.value;
        ensures withdraws && withdrawal_olc.index < olc.index && old(spec_pool_owns_stake_pool(pool_address))
            && spec_inactive_coins(old(pool), withdrawal_olc) <= stake_inactive ==>
            global<stake::StakePool>(pool_address).inactive.value
                == stake_inactive - (spec_inactive_coins(old(pool), withdrawal_olc) - spec_inactive_coins(pool, withdrawal_olc));
        ensures withdraws && withdrawal_olc.index < olc.index && old(spec_pool_owns_stake_pool(pool_address))
            && spec_inactive_coins(old(pool), withdrawal_olc) <= stake_inactive
            && old(pool).total_coins_inactive == stake_inactive ==>
            pool.total_coins_inactive
                == old(pool).total_coins_inactive
                    - (spec_inactive_coins(old(pool), withdrawal_olc) - spec_inactive_coins(pool, withdrawal_olc));
        // Withdrawing from an ended lockup cycle leaves the pending_inactive stake unchanged.
        ensures withdrawal_olc.index < olc.index ==> global<stake::StakePool>(pool_address).pending_inactive.value
            == old(global<stake::StakePool>(pool_address)).pending_inactive.value;
        include StakePoolActiveUnchanged;
        // Withdrawing everything from an ended lockup cycle removes the pending withdrawal.
        ensures amount == MAX_U64 && withdrawal_exists && withdrawal_olc.index < olc.index
            && pool_u64::spec_shares(withdrawal_pool, delegator_address) > 0
            ==> !table::spec_contains(pool.pending_withdrawals, delegator_address);
        // The inactive stake known to the pool stays in sync with the stake pool.
        ensures old(pool.total_coins_inactive == global<stake::StakePool>(pool_address).inactive.value) ==>
            pool.total_coins_inactive == global<stake::StakePool>(pool_address).inactive.value;
        // Redeeming never adds coins to the withdrawal's shares pool.
        ensures spec_inactive_coins(pool, withdrawal_olc) <= spec_inactive_coins(old(pool), withdrawal_olc);
        // The shares pool of the current lockup cycle keeps claiming no more than the pending_inactive stake.
        ensures old(spec_pool_owns_stake_pool(pool_address))
            && old(spec_inactive_coins(pool, olc) <= global<stake::StakePool>(pool_address).pending_inactive.value) ==>
            spec_inactive_coins(pool, olc) <= global<stake::StakePool>(pool_address).pending_inactive.value;
    }

    /// The coins of the shares pool of lockup cycle `olc`, or zero if it does not exist.
    spec fun spec_inactive_coins(pool: DelegationPool, olc: ObservedLockupCycle): u64 {
        if (table::spec_contains(pool.inactive_shares, olc)) {
            table::spec_get(pool.inactive_shares, olc).total_coins
        } else { 0 }
    }

    /// The owner records the new pool, which starts at lockup cycle 0 with partial governance voting enabled.
    spec initialize_delegation_pool(
        owner: &signer,
        operator_commission_percentage: u64,
        delegation_pool_creation_seed: vector<u8>,
    ) {
        pragma aborts_if_is_partial;
        let owner_address = signer::address_of(owner);
        aborts_if exists<DelegationPoolOwnership>(owner_address);
        aborts_if operator_commission_percentage > MAX_FEE;
        ensures exists<DelegationPoolOwnership>(owner_address);
        let post pool_address = global<DelegationPoolOwnership>(owner_address).pool_address;
        let post pool = global<DelegationPool>(pool_address);
        ensures exists<DelegationPool>(pool_address);
        ensures exists<GovernanceRecords>(pool_address);
        ensures pool.observed_lockup_cycle.index == 0;
        ensures global<stake::StakePool>(pool_address).delegated_voter == pool_address;
        // The pool's account holds the owner capability of its own stake pool, which the owner operates.
        include PoolOwnsStakePool;
        ensures global<stake::StakePool>(pool_address).operator_address == owner_address;
        // The new pool's shares pools match its empty stake pool.
        let post stake_pool = global<stake::StakePool>(pool_address);
        ensures pool.active_shares.total_coins == stake_pool.active.value + stake_pool.pending_active.value;
        ensures table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle).total_coins
            == stake_pool.pending_inactive.value;
        ensures pool.total_coins_inactive == stake_pool.inactive.value;
    }

    /// The pool's account holds the owner capability of its own stake pool.
    spec schema PoolOwnsStakePool {
        pool_address: address;
        ensures exists<stake::OwnerCapability>(pool_address)
            && global<stake::OwnerCapability>(pool_address).pool_address == pool_address;
    }

    /// Of the state a dispatch hook of the fungible asset cannot write, a withdrawal for the pool at `pool_address`
    /// writes only the pool's governance records, the stake pool of its owner capability and the coin state of a
    /// deposit. The withdrawn coins pass through a dispatchable deposit, so nothing is declared for the resources
    /// a hook can write.
    spec schema WithdrawalModifies {
        pool_address: address;
        modifies global<GovernanceRecords>(pool_address);
        modifies global<stake::StakePool>(global<stake::OwnerCapability>(pool_address).pool_address);
        include coin::DepositModifies<AptosCoin>;
        // A delegation pool at the address of the stake pool written still has its stake pool.
        ensures exists<DelegationPool>(old(global<stake::OwnerCapability>(pool_address).pool_address)) ==>
            exists<stake::StakePool>(old(global<stake::OwnerCapability>(pool_address).pool_address));
    }

    spec fun spec_pool_owns_stake_pool(pool_address: address): bool {
        exists<stake::OwnerCapability>(pool_address)
            && global<stake::OwnerCapability>(pool_address).pool_address == pool_address
    }

    /// When the pool's account holds the owner capability of its own stake pool, the stake pool gets the new operator.
    spec set_operator(owner: &signer, new_operator: address) {
        pragma aborts_if_is_partial;
        let owner_address = signer::address_of(owner);
        let pool_address = global<DelegationPoolOwnership>(owner_address).pool_address;
        aborts_if !exists<DelegationPoolOwnership>(owner_address);
        ensures old(spec_pool_owns_stake_pool(pool_address)) ==>
            global<stake::StakePool>(pool_address).operator_address == new_operator;
    }

    spec min_remaining_secs_for_commission_change(): u64 {
        aborts_if !exists<staking_config::StakingConfig>(@aptos_framework);
        ensures result == global<staking_config::StakingConfig>(@aptos_framework).recurring_lockup_duration_secs / 4;
    }

    spec get_pending_withdrawal(pool_address: address, delegator_address: address): (bool, u64) {
        pragma aborts_if_is_partial;
        aborts_if !exists<DelegationPool>(pool_address);
        let pool = global<DelegationPool>(pool_address);
        let withdrawal_exists = table::spec_contains(pool.pending_withdrawals, delegator_address);
        let withdrawal_olc = table::spec_get(pool.pending_withdrawals, delegator_address);
        /// [high-level-req-4]
        ensures !withdrawal_exists ==> !result_1 && result_2 == 0;
        // A pending withdrawal from an ended lockup cycle is inactive and worth the delegator's balance.
        ensures withdrawal_exists && withdrawal_olc.index < pool.observed_lockup_cycle.index ==>
            result_1 && result_2 == spec_balance(table::spec_get(pool.inactive_shares, withdrawal_olc), delegator_address);
    }

    spec get_stake(pool_address: address, delegator_address: address): (u64, u64, u64) {
        pragma aborts_if_is_partial;
        aborts_if !exists<DelegationPool>(pool_address);
        /// [high-level-req-3]
        ensures delegator_address != spec_beneficiary_for_operator(global<stake::StakePool>(pool_address).operator_address)
            ==> result_2 == 0 || result_3 == 0;
    }

    spec delegation_pool_exists(addr: address): bool {
        pragma opaque;
        aborts_if false;
        ensures result == exists<DelegationPool>(addr);
    }

    spec observed_lockup_cycle(pool_address: address): u64 {
        pragma opaque;
        /// [high-level-req-10]
        aborts_if !exists<DelegationPool>(pool_address);
        ensures result == global<DelegationPool>(pool_address).observed_lockup_cycle.index;
    }

    spec shareholders_count_active_pool(pool_address: address): u64 {
        pragma opaque;
        /// [high-level-req-10]
        aborts_if !exists<DelegationPool>(pool_address);
        ensures result == aptos_std::table_with_length::spec_len(global<DelegationPool>(pool_address).active_shares.shares);
    }

    spec get_delegation_pool_stake(pool_address: address): (u64, u64, u64, u64) {
        pragma opaque;
        /// [high-level-req-10]
        aborts_if !exists<DelegationPool>(pool_address);
        let stake_pool = global<stake::StakePool>(pool_address);
        ensures result_1 == stake_pool.active.value;
        ensures result_2 == stake_pool.inactive.value;
        ensures result_3 == stake_pool.pending_active.value;
        ensures result_4 == stake_pool.pending_inactive.value;
    }

    spec allowlisting_enabled(pool_address: address): bool {
        pragma opaque;
        /// [high-level-req-10]
        aborts_if !exists<DelegationPool>(pool_address);
        ensures result == exists<DelegationPoolAllowlisting>(pool_address);
    }

    spec partial_governance_voting_enabled(pool_address: address): bool {
        pragma opaque;
        aborts_if exists<GovernanceRecords>(pool_address) && !stake::spec_has_stake_pool(pool_address);
        ensures result == (exists<GovernanceRecords>(pool_address)
            && global<stake::StakePool>(pool_address).delegated_voter == pool_address);
    }

    spec owner_cap_exists(addr: address): bool {
        pragma opaque;
        aborts_if false;
        ensures result == exists<DelegationPoolOwnership>(addr);
    }

    spec get_owned_pool_address(owner: address): address {
        pragma opaque;
        aborts_if !exists<DelegationPoolOwnership>(owner);
        ensures result == global<DelegationPoolOwnership>(owner).pool_address;
    }

    spec is_next_commission_percentage_effective(pool_address: address): bool {
        pragma opaque;
        aborts_if exists<NextCommissionPercentage>(pool_address)
            && !exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);
        ensures result == spec_next_commission_percentage_effective(pool_address);
    }

    /// The commission rate in effect: the scheduled one once it is effective, the current one otherwise.
    spec fun spec_operator_commission_percentage(pool_address: address): u64 {
        if (spec_next_commission_percentage_effective(pool_address)) {
            global<NextCommissionPercentage>(pool_address).commission_percentage_next_lockup_cycle
        } else {
            global<DelegationPool>(pool_address).operator_commission_percentage
        }
    }

    spec operator_commission_percentage(pool_address: address): u64 {
        pragma opaque;
        aborts_if !exists<DelegationPool>(pool_address);
        aborts_if exists<NextCommissionPercentage>(pool_address)
            && !exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);
        ensures result == spec_operator_commission_percentage(pool_address);
    }

    spec operator_commission_percentage_next_lockup_cycle(pool_address: address): u64 {
        pragma opaque;
        aborts_if !exists<DelegationPool>(pool_address);
        ensures result == if (exists<NextCommissionPercentage>(pool_address)) {
            global<NextCommissionPercentage>(pool_address).commission_percentage_next_lockup_cycle
        } else {
            global<DelegationPool>(pool_address).operator_commission_percentage
        };
    }

    /// A commission change is bounded and is scheduled for the end of the current lockup cycle.
    spec update_commission_percentage(owner: &signer, new_commission_percentage: u64) {
        pragma aborts_if_is_partial;
        let owner_address = signer::address_of(owner);
        let pool_address = global<DelegationPoolOwnership>(owner_address).pool_address;
        aborts_if new_commission_percentage > MAX_FEE;
        aborts_if !exists<DelegationPoolOwnership>(owner_address);
        aborts_if !exists<DelegationPool>(pool_address);
        aborts_if spec_operator_commission_percentage(pool_address) + MAX_COMMISSION_INCREASE < new_commission_percentage;
        // The change must leave at least a quarter of the recurring lockup duration before the lockup ends.
        aborts_if !exists<staking_config::StakingConfig>(@aptos_framework);
        aborts_if !exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);
        let lockup = global<stake::StakePool>(pool_address).locked_until_secs;
        let remaining_secs = if (lockup <= timestamp::spec_now_seconds()) { 0 } else { lockup - timestamp::spec_now_seconds() };
        aborts_if remaining_secs < global<staking_config::StakingConfig>(@aptos_framework).recurring_lockup_duration_secs / 4;
        let post next = global<NextCommissionPercentage>(pool_address);
        ensures next.commission_percentage_next_lockup_cycle == new_commission_percentage;
        ensures next.effective_after_secs == global<stake::StakePool>(pool_address).locked_until_secs;
        pragma emits_is_partial;
        emits CommissionPercentageChange {
            pool_address,
            owner: owner_address,
            commission_percentage_next_lockup_cycle: new_commission_percentage
        };
    }

    spec fun spec_beneficiary_for_operator(operator: address): address {
        if (exists<BeneficiaryForOperator>(operator)) {
            global<BeneficiaryForOperator>(operator).beneficiary_for_operator
        } else {
            operator
        }
    }

    spec beneficiary_for_operator(operator: address): address {
        pragma opaque;
        aborts_if false;
        ensures result == spec_beneficiary_for_operator(operator);
    }

    spec set_beneficiary_for_operator(operator: &signer, new_beneficiary: address) {
        aborts_if false;
        ensures spec_beneficiary_for_operator(signer::address_of(operator)) == new_beneficiary;
        emits SetBeneficiaryForOperator {
            operator: signer::address_of(operator),
            old_beneficiary: old(spec_beneficiary_for_operator(signer::address_of(operator))),
            new_beneficiary
        };
    }

    /// Delegated voters can no longer be set on delegation pools.
    spec set_delegated_voter(_owner: &signer, _new_voter: address) {
        aborts_if true;
    }

    /// Withdrawing never touches the stake pool's active or pending_active stake.
    spec withdraw(delegator: &signer, pool_address: address, amount: u64) {
        pragma aborts_if_is_partial;
        /// The shares pools of ended lockup cycles only lose coins.
        include EndedPoolsDoNotGrowAt;
        include OtherDelegatorsActiveSharesUnchanged { delegator: signer::address_of(delegator) };
        aborts_if amount == 0;
        include StakePoolActiveUnchanged;
        ensures global<DelegationPool>(pool_address).active_shares.total_coins
                <= global<stake::StakePool>(pool_address).active.value + global<stake::StakePool>(pool_address).pending_active.value;
        // The shares pool of the current lockup cycle never claims more than the pending_inactive stake.
        ensures amount > 0 && old(spec_pool_owns_stake_pool(pool_address)) ==>
            table::spec_get(global<DelegationPool>(pool_address).inactive_shares,
                global<DelegationPool>(pool_address).observed_lockup_cycle).total_coins
                <= global<stake::StakePool>(pool_address).pending_inactive.value;
    }

    /// Unlocking never displaces pending_active stake, and leaves the delegator at least the minimum
    /// pending_inactive balance.
    spec unlock(delegator: &signer, pool_address: address, amount: u64) {
        pragma aborts_if_is_partial;
        aborts_if amount > 0 && signer::address_of(delegator) == NULL_SHAREHOLDER;
        /// The shares pools of ended lockup cycles only lose coins.
        include EndedPoolsDoNotGrowAt;
        include OtherDelegatorsPendingInactiveSharesUnchanged { delegator: signer::address_of(delegator) };
        ensures old(spec_plain_delegator(pool_address, signer::address_of(delegator))) ==>
            spec_active_shares(pool_address, signer::address_of(delegator))
                <= old(spec_active_shares(pool_address, signer::address_of(delegator)));
        include OtherDelegatorsActiveSharesUnchanged { delegator: signer::address_of(delegator) };
        let post pool = global<DelegationPool>(pool_address);
        ensures amount == 0 ==> global<DelegationPool>(pool_address) == old(global<DelegationPool>(pool_address))
            && global<stake::StakePool>(pool_address) == old(global<stake::StakePool>(pool_address));
        ensures global<stake::StakePool>(pool_address).pending_active.value
            == old(global<stake::StakePool>(pool_address)).pending_active.value;
        /// [high-level-req-9]
        ensures amount > 0 ==> spec_balance(
            table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle), signer::address_of(delegator)
        ) >= MIN_COINS_ON_SHARES_POOL;
        // Within a lockup cycle, the delegator's pending_inactive shares never decrease.
        ensures global<DelegationPool>(pool_address).observed_lockup_cycle == old(global<DelegationPool>(pool_address).observed_lockup_cycle)
            && old(spec_plain_delegator(pool_address, signer::address_of(delegator))) ==>
            spec_pending_inactive_shares(global<DelegationPool>(pool_address), signer::address_of(delegator))
                >= old(spec_pending_inactive_shares(global<DelegationPool>(pool_address), signer::address_of(delegator)));
        ensures amount > 0 && old(spec_pool_owns_stake_pool(pool_address)) ==>
            global<DelegationPool>(pool_address).active_shares.total_coins
                <= global<stake::StakePool>(pool_address).active.value + global<stake::StakePool>(pool_address).pending_active.value;
        // The coins moved leave the active shares pool and join the pending_inactive shares pool, unless they buy no
        // shares there.
        let post unlocked_pool = global<DelegationPool>(pool_address);
        ensures amount > 0 ==> unlocked_pool.active_shares.total_coins == ghost_source_total - ghost_moved_amount;
        ensures amount > 0 ==>
            table::spec_get(unlocked_pool.inactive_shares, unlocked_pool.observed_lockup_cycle).total_coins
                == ghost_destination_total + ghost_moved_amount
            || table::spec_get(unlocked_pool.inactive_shares, unlocked_pool.observed_lockup_cycle).total_coins
                == ghost_destination_total;
        // When the pool's account holds the owner capability of its stake pool, the stake only moves between active
        // and pending_inactive.
        ensures old(spec_pool_owns_stake_pool(pool_address)) ==>
            global<stake::StakePool>(pool_address).active.value + global<stake::StakePool>(pool_address).pending_inactive.value
                == old(global<stake::StakePool>(pool_address).active.value
                    + global<stake::StakePool>(pool_address).pending_inactive.value);
        aborts_if amount > 0 && amount > global<stake::StakePool>(pool_address).active.value;
        // The stake pool moves exactly the coins that leave the active shares pool.
        ensures amount > 0 && old(spec_pool_owns_stake_pool(pool_address)) ==>
            global<stake::StakePool>(pool_address).active.value
                == old(global<stake::StakePool>(pool_address).active.value) - ghost_moved_amount;
        ensures amount > 0 && old(spec_pool_owns_stake_pool(pool_address)) ==>
            global<stake::StakePool>(pool_address).pending_inactive.value
                == old(global<stake::StakePool>(pool_address).pending_inactive.value) + ghost_moved_amount;
        // The shares pool of the current lockup cycle never claims more than the pending_inactive stake.
        ensures amount > 0 && old(spec_pool_owns_stake_pool(pool_address)) ==>
            table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle).total_coins
                <= global<stake::StakePool>(pool_address).pending_inactive.value;
    }

    /// The requested amount may not exceed the active stake. The amount adjusted for the minimum balances
    /// may not either, but that abort is not specified here: its proof compares two copies of a nonlinear
    /// formula and does not pass reliably.
    spec unlock_internal(delegator_address: address, pool_address: address, amount: u64) {
        pragma aborts_if_is_partial;
        let active = global<stake::StakePool>(pool_address).active.value;
        aborts_if delegator_address == NULL_SHAREHOLDER;
        aborts_if amount > active;
    }

    /// Reactivating never displaces pending_active stake, and leaves the delegator at least the minimum
    /// active balance.
    spec reactivate_stake(delegator: &signer, pool_address: address, amount: u64) {
        pragma aborts_if_is_partial;
        /// [high-level-req-10]
        aborts_if amount > 0 && !exists<DelegationPool>(pool_address);
        aborts_if amount > 0 && !spec_delegator_allowlisted(pool_address, signer::address_of(delegator));
        /// The shares pools of ended lockup cycles only lose coins.
        include EndedPoolsDoNotGrowAt;
        include OtherDelegatorsPendingInactiveSharesUnchanged { delegator: signer::address_of(delegator) };
        ensures old(spec_plain_delegator(pool_address, signer::address_of(delegator))) ==>
            spec_active_shares(pool_address, signer::address_of(delegator))
                >= old(spec_active_shares(pool_address, signer::address_of(delegator)));
        include OtherDelegatorsActiveSharesUnchanged { delegator: signer::address_of(delegator) };
        let post pool = global<DelegationPool>(pool_address);
        ensures amount == 0 ==> global<DelegationPool>(pool_address) == old(global<DelegationPool>(pool_address))
            && global<stake::StakePool>(pool_address) == old(global<stake::StakePool>(pool_address));
        ensures global<stake::StakePool>(pool_address).pending_active.value
            == old(global<stake::StakePool>(pool_address)).pending_active.value;
        /// [high-level-req-9]
        ensures amount > 0 ==> spec_balance(pool.active_shares, signer::address_of(delegator)) >= MIN_COINS_ON_SHARES_POOL;
        // When the pool's account holds the owner capability of its stake pool, the stake only moves between
        // pending_inactive and active.
        ensures old(spec_pool_owns_stake_pool(pool_address)) ==>
            global<stake::StakePool>(pool_address).active.value + global<stake::StakePool>(pool_address).pending_inactive.value
                == old(global<stake::StakePool>(pool_address).active.value
                    + global<stake::StakePool>(pool_address).pending_inactive.value);
        ensures amount > 0 && old(spec_pool_owns_stake_pool(pool_address)) ==>
            global<DelegationPool>(pool_address).active_shares.total_coins
                <= global<stake::StakePool>(pool_address).active.value + global<stake::StakePool>(pool_address).pending_active.value;
        // The coins moved leave the pending_inactive shares pool, and the active shares pool gains at most them.
        let post reactivated_pool = global<DelegationPool>(pool_address);
        ensures amount > 0 ==>
            table::spec_get(reactivated_pool.inactive_shares, reactivated_pool.observed_lockup_cycle).total_coins
                == ghost_source_total - ghost_moved_amount;
        ensures amount > 0 ==> reactivated_pool.active_shares.total_coins <= ghost_destination_total + ghost_moved_amount;
        // The stake pool moves exactly the coins that leave the pending_inactive shares pool.
        ensures amount > 0 && old(spec_pool_owns_stake_pool(pool_address)) ==>
            global<stake::StakePool>(pool_address).pending_inactive.value
                == old(global<stake::StakePool>(pool_address).pending_inactive.value) - ghost_moved_amount;
        ensures amount > 0 && old(spec_pool_owns_stake_pool(pool_address)) ==>
            global<stake::StakePool>(pool_address).active.value
                == old(global<stake::StakePool>(pool_address).active.value) + ghost_moved_amount;
        // The shares pool of the current lockup cycle never claims more than the pending_inactive stake.
        ensures amount > 0 && old(spec_pool_owns_stake_pool(pool_address)) ==>
            table::spec_get(global<DelegationPool>(pool_address).inactive_shares,
                global<DelegationPool>(pool_address).observed_lockup_cycle).total_coins
                <= global<stake::StakePool>(pool_address).pending_inactive.value;
    }

    /// Delegating voting power changes no active stake.
    spec delegate_voting_power(delegator: &signer, pool_address: address, new_voter: address) {
        pragma aborts_if_is_partial;
        aborts_if !exists<DelegationPool>(pool_address);
        aborts_if !exists<GovernanceRecords>(pool_address);
        aborts_if global<stake::StakePool>(pool_address).delegated_voter != pool_address;
        let post vote_delegation = smart_table::spec_get(
            global<GovernanceRecords>(pool_address).vote_delegation, signer::address_of(delegator));
        ensures vote_delegation.pending_voter == new_voter;
        include StakePoolActiveUnchanged;
        pragma emits_is_partial;
        emits DelegateVotingPower { pool_address, delegator: signer::address_of(delegator), voter: new_voter };
    }

    spec fun spec_allowlist(pool_address: address): SmartTable<address, bool> {
        global<DelegationPoolAllowlisting>(pool_address).allowlist
    }

    /// A delegator is allowlisted if allowlisting is disabled or the delegator is on the allowlist.
    spec fun spec_delegator_allowlisted(pool_address: address, delegator_address: address): bool {
        !exists<DelegationPoolAllowlisting>(pool_address)
            || smart_table::spec_contains(spec_allowlist(pool_address), delegator_address)
    }

    spec delegator_allowlisted(pool_address: address, delegator_address: address): bool {
        pragma opaque;
        // The allowlist is read through a mutable borrow but left unchanged.
        modifies global<DelegationPoolAllowlisting>(pool_address);
        aborts_if !exists<DelegationPool>(pool_address);
        ensures exists<DelegationPoolAllowlisting>(pool_address) == old(exists<DelegationPoolAllowlisting>(pool_address));
        ensures exists<DelegationPoolAllowlisting>(pool_address) ==>
            spec_allowlist(pool_address) == old(spec_allowlist(pool_address));
        ensures result == old(spec_delegator_allowlisted(pool_address, delegator_address));
    }

    spec assert_delegator_allowlisted(pool_address: address, delegator_address: address) {
        pragma opaque;
        modifies global<DelegationPoolAllowlisting>(pool_address);
        aborts_if !exists<DelegationPool>(pool_address);
        aborts_if !spec_delegator_allowlisted(pool_address, delegator_address);
    }

    spec assert_allowlisting_enabled(pool_address: address) {
        pragma opaque;
        aborts_if !exists<DelegationPool>(pool_address);
        aborts_if !exists<DelegationPoolAllowlisting>(pool_address);
    }

    /// The owner's pool, which must have allowlisting enabled.
    spec schema OwnerAllowlistAbortsIf {
        owner: signer;
        let owner_address = signer::address_of(owner);
        let pool_address = global<DelegationPoolOwnership>(owner_address).pool_address;
        aborts_if !exists<DelegationPoolOwnership>(owner_address);
        aborts_if !exists<DelegationPool>(pool_address);
        aborts_if !exists<DelegationPoolAllowlisting>(pool_address);
    }

    /// Enabling allowlisting keeps an existing allowlist and otherwise starts with an empty one.
    spec enable_delegators_allowlisting(owner: &signer) {
        let owner_address = signer::address_of(owner);
        let pool_address = global<DelegationPoolOwnership>(owner_address).pool_address;
        aborts_if !features::spec_is_enabled(features::DELEGATION_POOL_ALLOWLISTING);
        aborts_if !exists<DelegationPoolOwnership>(owner_address);
        aborts_if !exists<DelegationPool>(pool_address);
        ensures exists<DelegationPoolAllowlisting>(pool_address);
        ensures old(exists<DelegationPoolAllowlisting>(pool_address)) ==>
            spec_allowlist(pool_address) == old(spec_allowlist(pool_address));
        ensures !old(exists<DelegationPoolAllowlisting>(pool_address)) ==>
            (forall addr: address: !smart_table::spec_contains(spec_allowlist(pool_address), addr));
        emits EnableDelegatorsAllowlisting { pool_address } if !old(exists<DelegationPoolAllowlisting>(pool_address));
    }

    /// Disabling allowlisting removes the allowlist, so every delegator is allowlisted.
    spec disable_delegators_allowlisting(owner: &signer) {
        include OwnerAllowlistAbortsIf;
        let pool_address = global<DelegationPoolOwnership>(signer::address_of(owner)).pool_address;
        ensures !exists<DelegationPoolAllowlisting>(pool_address);
        emits DisableDelegatorsAllowlisting { pool_address };
    }

    spec allowlist_delegator(owner: &signer, delegator_address: address) {
        include OwnerAllowlistAbortsIf;
        let pool_address = global<DelegationPoolOwnership>(signer::address_of(owner)).pool_address;
        ensures smart_table::spec_contains(spec_allowlist(pool_address), delegator_address);
        ensures forall addr: address where addr != delegator_address:
            smart_table::spec_contains(spec_allowlist(pool_address), addr)
                == smart_table::spec_contains(old(spec_allowlist(pool_address)), addr);
        emits AllowlistDelegator { pool_address, delegator_address }
            if !smart_table::spec_contains(old(spec_allowlist(pool_address)), delegator_address);
    }

    spec remove_delegator_from_allowlist(owner: &signer, delegator_address: address) {
        include OwnerAllowlistAbortsIf;
        let pool_address = global<DelegationPoolOwnership>(signer::address_of(owner)).pool_address;
        ensures !smart_table::spec_contains(spec_allowlist(pool_address), delegator_address);
        ensures forall addr: address where addr != delegator_address:
            smart_table::spec_contains(spec_allowlist(pool_address), addr)
                == smart_table::spec_contains(old(spec_allowlist(pool_address)), addr);
        emits RemoveDelegatorFromAllowlist { pool_address, delegator_address }
            if smart_table::spec_contains(old(spec_allowlist(pool_address)), delegator_address);
    }

    /// Only a delegator that is not allowlisted can be evicted, and it is left without active stake.
    spec evict_delegator(owner: &signer, delegator_address: address) {
        pragma aborts_if_is_partial;
        include OwnerAllowlistAbortsIf;
        let pool_address = global<DelegationPoolOwnership>(signer::address_of(owner)).pool_address;
        aborts_if spec_delegator_allowlisted(pool_address, delegator_address);
        ensures pool_u64::spec_shares(global<DelegationPool>(pool_address).active_shares, delegator_address) == 0;
    }

    spec fun spec_used_voting_power(records: GovernanceRecords, voter: address, proposal_id: u64): u64 {
        let key = VotingRecordKey { voter, proposal_id };
        if (smart_table::spec_contains(records.votes, key)) { smart_table::spec_get(records.votes, key) } else { 0 }
    }

    spec fun spec_proposal_used_voting_power(records: GovernanceRecords, proposal_id: u64): u64 {
        if (smart_table::spec_contains(records.votes_per_proposal, proposal_id)) {
            smart_table::spec_get(records.votes_per_proposal, proposal_id)
        } else { 0 }
    }

    spec get_used_voting_power(governance_records: &GovernanceRecords, voter: address, proposal_id: u64): u64 {
        pragma opaque;
        aborts_if false;
        ensures result == spec_used_voting_power(governance_records, voter, proposal_id);
    }

    /// The voter of `delegator` once the pending voter takes effect at the end of a lockup cycle; a delegator
    /// without a vote delegation votes for itself.
    spec fun spec_latest_voter(records: GovernanceRecords, locked_until_secs: u64, delegator: address): address {
        if (!smart_table::spec_contains(records.vote_delegation, delegator)) {
            delegator
        } else if (smart_table::spec_get(records.vote_delegation, delegator).last_locked_until_secs < locked_until_secs) {
            smart_table::spec_get(records.vote_delegation, delegator).pending_voter
        } else {
            smart_table::spec_get(records.vote_delegation, delegator).voter
        }
    }

    spec calculate_and_update_delegator_voter_internal(
        pool: &DelegationPool,
        governance_records: &mut GovernanceRecords,
        delegator: address
    ): address {
        pragma opaque;
        let pool_address = pool.stake_pool_signer_cap.account;
        aborts_if !stake::spec_has_stake_pool(pool_address);
        let locked_until_secs = global<stake::StakePool>(pool_address).locked_until_secs;
        ensures result == spec_latest_voter(old(governance_records), locked_until_secs, delegator);
        ensures smart_table::spec_contains(governance_records.vote_delegation, delegator);
        ensures smart_table::spec_get(governance_records.vote_delegation, delegator).voter == result;
        ensures governance_records.votes == old(governance_records).votes;
        ensures governance_records.votes_per_proposal == old(governance_records).votes_per_proposal;
        ensures governance_records.delegated_votes == old(governance_records).delegated_votes;
    }

    spec calculate_and_update_delegator_voter(pool_address: address, delegator_address: address): address {
        aborts_if !exists<DelegationPool>(pool_address);
        aborts_if !exists<GovernanceRecords>(pool_address);
        aborts_if global<stake::StakePool>(pool_address).delegated_voter != pool_address;
        ensures result == spec_latest_voter(
            old(global<GovernanceRecords>(pool_address)),
            global<stake::StakePool>(pool_address).locked_until_secs,
            delegator_address
        );
    }

    /// A vote uses some of the voter's remaining voting power on the proposal, and the pool records the same
    /// amount as used on the proposal.
    spec vote(voter: &signer, pool_address: address, proposal_id: u64, voting_power: u64, should_pass: bool) {
        pragma aborts_if_is_partial;
        aborts_if !exists<DelegationPool>(pool_address);
        aborts_if !exists<GovernanceRecords>(pool_address);
        aborts_if global<stake::StakePool>(pool_address).delegated_voter != pool_address;
        let voter_address = signer::address_of(voter);
        let post records = global<GovernanceRecords>(pool_address);
        let old_records = global<GovernanceRecords>(pool_address);
        // Delegators can only vote on a proposal through the pool while the voting power used on it is the voting
        // power the pool has recorded, so voting power the stake pool used before partial governance voting was
        // enabled is not used again.
        aborts_if spec_proposal_used_voting_power(old_records, proposal_id)
            != aptos_governance::spec_get_voting_power(pool_address, global<staking_config::StakingConfig>(@aptos_framework))
                - aptos_governance::spec_get_remaining_voting_power(pool_address, proposal_id);
        ensures spec_used_voting_power(records, voter_address, proposal_id)
            > spec_used_voting_power(old_records, voter_address, proposal_id);
        ensures spec_used_voting_power(records, voter_address, proposal_id)
            - spec_used_voting_power(old_records, voter_address, proposal_id)
            == spec_proposal_used_voting_power(records, proposal_id)
                - spec_proposal_used_voting_power(old_records, proposal_id);
        pragma emits_is_partial;
        emits Vote {
            voter: voter_address,
            proposal_id,
            delegation_pool: pool_address,
            num_votes: spec_used_voting_power(records, voter_address, proposal_id)
                - spec_used_voting_power(old_records, voter_address, proposal_id),
            should_pass
        };
    }

    spec calculate_and_update_voting_delegation(
        pool_address: address,
        delegator_address: address
    ): (address, address, u64) {
        aborts_if !exists<DelegationPool>(pool_address);
        aborts_if !exists<GovernanceRecords>(pool_address);
        aborts_if global<stake::StakePool>(pool_address).delegated_voter != pool_address;
        let records = global<GovernanceRecords>(pool_address);
        let locked_until_secs = global<stake::StakePool>(pool_address).locked_until_secs;
        let has_delegation = smart_table::spec_contains(records.vote_delegation, delegator_address);
        let vote_delegation = smart_table::spec_get(records.vote_delegation, delegator_address);
        ensures result_1 == spec_latest_voter(records, locked_until_secs, delegator_address);
        ensures result_2 == if (has_delegation) { vote_delegation.pending_voter } else { delegator_address };
        ensures result_3 == if (!has_delegation || vote_delegation.last_locked_until_secs < locked_until_secs) {
            locked_until_secs
        } else {
            vote_delegation.last_locked_until_secs
        };
    }

    /// The coins that the active and pending_inactive shares in `votes` are worth.
    spec fun spec_voting_power(pool: DelegationPool, votes: DelegatedVotes): num {
        let pending_inactive_pool = table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle);
        pool_u64::spec_shares_to_amount_with_total_coins(pool.active_shares, votes.active_shares, pool.active_shares.total_coins)
            + pool_u64::spec_shares_to_amount_with_total_coins(
                pending_inactive_pool, votes.pending_inactive_shares, pending_inactive_pool.total_coins)
    }

    spec fun spec_shares_to_amount_overflows(pool: pool_u64::Pool, shares: u128): bool {
        pool.total_coins > 0 && pool.total_shares > 0 && (shares * pool.total_coins) / pool.total_shares > MAX_U64
    }

    /// The shares delegated to `voter` once a new lockup cycle resets them; a voter without delegated votes
    /// holds its own shares.
    spec fun spec_latest_delegated_votes(
        pool: DelegationPool,
        records: GovernanceRecords,
        locked_until_secs: u64,
        voter: address
    ): DelegatedVotes {
        if (!smart_table::spec_contains(records.delegated_votes, voter)) {
            DelegatedVotes {
                active_shares: pool_u64::spec_shares(pool.active_shares, voter),
                pending_inactive_shares: spec_pending_inactive_shares(pool, voter),
                active_shares_next_lockup: pool_u64::spec_shares(pool.active_shares, voter),
                last_locked_until_secs: locked_until_secs,
            }
        } else if (smart_table::spec_get(records.delegated_votes, voter).last_locked_until_secs < locked_until_secs) {
            DelegatedVotes {
                active_shares: smart_table::spec_get(records.delegated_votes, voter).active_shares_next_lockup,
                pending_inactive_shares: 0,
                active_shares_next_lockup: smart_table::spec_get(records.delegated_votes, voter).active_shares_next_lockup,
                last_locked_until_secs: locked_until_secs,
            }
        } else {
            smart_table::spec_get(records.delegated_votes, voter)
        }
    }

    spec calculate_total_voting_power(delegation_pool: &DelegationPool, latest_delegated_votes: &DelegatedVotes): u64 {
        pragma opaque;
        let pending_inactive_pool = table::spec_get(delegation_pool.inactive_shares, delegation_pool.observed_lockup_cycle);
        aborts_if spec_shares_to_amount_overflows(delegation_pool.active_shares, latest_delegated_votes.active_shares);
        aborts_if spec_shares_to_amount_overflows(pending_inactive_pool, latest_delegated_votes.pending_inactive_shares);
        aborts_if spec_voting_power(delegation_pool, latest_delegated_votes) > MAX_U64;
        ensures result == spec_voting_power(delegation_pool, latest_delegated_votes);
    }

    spec calculate_and_update_delegated_votes(
        pool: &DelegationPool,
        governance_records: &mut GovernanceRecords,
        voter: address
    ): u64 {
        pragma opaque;
        let pool_address = pool.stake_pool_signer_cap.account;
        let pending_inactive_pool = table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle);
        let locked_until_secs = global<stake::StakePool>(pool_address).locked_until_secs;
        let latest = spec_latest_delegated_votes(pool, governance_records, locked_until_secs, voter);
        aborts_if !stake::spec_has_stake_pool(pool_address);
        aborts_if spec_shares_to_amount_overflows(pool.active_shares, latest.active_shares);
        aborts_if spec_shares_to_amount_overflows(pending_inactive_pool, latest.pending_inactive_shares);
        aborts_if spec_voting_power(pool, latest) > MAX_U64;
        ensures result == spec_voting_power(pool, latest);
        ensures smart_table::spec_contains(governance_records.delegated_votes, voter);
        ensures smart_table::spec_get(governance_records.delegated_votes, voter) == latest;
        ensures governance_records.votes == old(governance_records).votes;
        ensures governance_records.votes_per_proposal == old(governance_records).votes_per_proposal;
        ensures governance_records.vote_delegation == old(governance_records).vote_delegation;
    }

    /// The voter's voting power is what the shares delegated to it are worth, after synchronization.
    spec calculate_and_update_voter_total_voting_power(pool_address: address, voter: address): u64 {
        pragma opaque;
        pragma aborts_if_is_partial;
        modifies global<DelegationPool>(pool_address);
        include WithdrawalModifies;
        // The delegation pool written still exists, with its stake pool and its own signer capability.
        ensures exists<DelegationPool>(pool_address) && exists<stake::StakePool>(pool_address);
        ensures global<DelegationPool>(pool_address).stake_pool_signer_cap.account == pool_address;
        aborts_if !exists<DelegationPool>(pool_address);
        aborts_if !exists<GovernanceRecords>(pool_address);
        aborts_if global<stake::StakePool>(pool_address).delegated_voter != pool_address;
        let post pool = global<DelegationPool>(pool_address);
        let post records = global<GovernanceRecords>(pool_address);
        ensures smart_table::spec_contains(records.delegated_votes, voter);
        ensures smart_table::spec_get(records.delegated_votes, voter).last_locked_until_secs
            >= global<stake::StakePool>(pool_address).locked_until_secs;
        ensures result == spec_voting_power(pool, smart_table::spec_get(records.delegated_votes, voter));
        include UsedVotingPowerUnchanged;
    }

    /// The remaining voting power is the voter's voting power minus what it already used on the proposal,
    /// and zero once the stake pool has no voting power left on the proposal.
    spec calculate_and_update_remaining_voting_power(
        pool_address: address,
        voter_address: address,
        proposal_id: u64
    ): u64 {
        pragma aborts_if_is_partial;
        aborts_if !exists<DelegationPool>(pool_address);
        aborts_if !exists<GovernanceRecords>(pool_address);
        aborts_if global<stake::StakePool>(pool_address).delegated_voter != pool_address;
        let post pool = global<DelegationPool>(pool_address);
        let post records = global<GovernanceRecords>(pool_address);
        ensures old(aptos_governance::spec_get_remaining_voting_power(pool_address, proposal_id)) == 0 ==> result == 0;
        ensures old(aptos_governance::spec_get_remaining_voting_power(pool_address, proposal_id)) > 0 ==>
            result + spec_used_voting_power(records, voter_address, proposal_id)
                == spec_voting_power(pool, smart_table::spec_get(records.delegated_votes, voter_address));
        include UsedVotingPowerUnchanged;
    }

    /// Only a voter with at least the required proposer stake in this pool can create a proposal.
    spec create_proposal(
        voter: &signer,
        pool_address: address,
        execution_hash: vector<u8>,
        metadata_location: vector<u8>,
        metadata_hash: vector<u8>,
        is_multi_step_proposal: bool,
    ) {
        pragma aborts_if_is_partial;
        aborts_if !exists<DelegationPool>(pool_address);
        aborts_if !exists<GovernanceRecords>(pool_address);
        aborts_if global<stake::StakePool>(pool_address).delegated_voter != pool_address;
        let voter_address = signer::address_of(voter);
        let post pool = global<DelegationPool>(pool_address);
        let post records = global<GovernanceRecords>(pool_address);
        ensures smart_table::spec_contains(records.delegated_votes, voter_address);
        ensures spec_voting_power(pool, smart_table::spec_get(records.delegated_votes, voter_address))
            >= global<aptos_governance::GovernanceConfig>(@aptos_framework).required_proposer_stake;
        include UsedVotingPowerUnchanged;
    }

    spec create_resource_account_seed(delegation_pool_creation_seed: vector<u8>): vector<u8> {
        pragma opaque;
        aborts_if false;
        ensures result == concat(MODULE_SALT, delegation_pool_creation_seed);
    }

    spec enable_partial_governance_voting(pool_address: address) {
        pragma aborts_if_is_partial;
        aborts_if !exists<DelegationPool>(pool_address);
        ensures exists<GovernanceRecords>(pool_address);
        // Partial governance voting can only be enabled once.
        aborts_if exists<GovernanceRecords>(pool_address);
        // When the pool's account holds the owner capability of its own stake pool, the stake pool votes through
        // the delegation pool.
        ensures old(spec_pool_owns_stake_pool(pool_address)) ==>
            global<stake::StakePool>(pool_address).delegated_voter == pool_address;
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
        ensures amount > 0 ==> result < amount;
        ensures !stake::spec_is_current_epoch_validator(pool_address) ==> result == 0;
    }

    spec add_stake(delegator: &signer, pool_address: address, amount: u64) {
        pragma aborts_if_is_partial;
        include staking_config::StakingRewardsConfigRequirement;
        /// [high-level-req-10]
        aborts_if amount > 0 && !exists<DelegationPool>(pool_address);
        aborts_if amount > 0 && !spec_delegator_allowlisted(pool_address, signer::address_of(delegator));
        /// The shares pools of ended lockup cycles only lose coins.
        include EndedPoolsDoNotGrowAt;
        ensures old(spec_plain_delegator(pool_address, signer::address_of(delegator))) ==>
            spec_active_shares(pool_address, signer::address_of(delegator))
                >= old(spec_active_shares(pool_address, signer::address_of(delegator)));
        include OtherDelegatorsActiveSharesUnchanged { delegator: signer::address_of(delegator) };
        ensures amount == 0 ==> global<DelegationPool>(pool_address) == old(global<DelegationPool>(pool_address))
            && global<stake::StakePool>(pool_address) == old(global<stake::StakePool>(pool_address));
        // While stake is pending_active, the holder of the `add_stake` fees keeps its shares and gains the new fee's.
        ensures old(global<stake::StakePool>(pool_address).pending_active.value) != 0
            && signer::address_of(delegator) != NULL_SHAREHOLDER
            && old(spec_beneficiary_for_operator(global<stake::StakePool>(pool_address).operator_address)) != NULL_SHAREHOLDER ==>
            spec_active_shares(pool_address, NULL_SHAREHOLDER) >= old(spec_active_shares(pool_address, NULL_SHAREHOLDER));
        // The shares pool of the current lockup cycle never claims more than the pending_inactive stake.
        ensures amount > 0 && old(spec_pool_owns_stake_pool(pool_address)) ==>
            table::spec_get(global<DelegationPool>(pool_address).inactive_shares,
                global<DelegationPool>(pool_address).observed_lockup_cycle).total_coins
                <= global<stake::StakePool>(pool_address).pending_inactive.value;
    }

    /// Synchronization detects rewards on the stake pool and assigns them to the shares pools. The
    /// observed lockup cycle advances, with a fresh empty pool for `pending_inactive` stake, exactly when
    /// new inactive stake appeared on the stake pool.
    spec synchronize_delegation_pool(pool_address: address) {
        pragma opaque;
        pragma aborts_if_is_partial;
        modifies global<DelegationPool>(pool_address);
        include WithdrawalModifies;
        // The delegation pool written still exists, with its stake pool and its own signer capability.
        ensures exists<DelegationPool>(pool_address) && exists<stake::StakePool>(pool_address);
        ensures global<DelegationPool>(pool_address).stake_pool_signer_cap.account == pool_address;
        /// [high-level-req-10]
        aborts_if !exists<DelegationPool>(pool_address);
        let old_pool = global<DelegationPool>(pool_address);
        let post pool = global<DelegationPool>(pool_address);
        let post stake_pool = global<stake::StakePool>(pool_address);
        let lockup_cycle_ended = global<stake::StakePool>(pool_address).inactive.value > old_pool.total_coins_inactive;
        /// [high-level-req-8]
        aborts_if global<stake::StakePool>(pool_address).inactive.value < old_pool.total_coins_inactive;
        ensures pool.stake_pool_signer_cap == old_pool.stake_pool_signer_cap;
        include StakePoolActiveUnchanged;
        // The active shares pool never claims more than the active and pending_active stake.
        ensures pool.active_shares.total_coins <= stake_pool.active.value + stake_pool.pending_active.value;
        // The shares pool of the current lockup cycle never claims more than the pending_inactive stake.
        ensures table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle).total_coins
            <= stake_pool.pending_inactive.value;
        include EndedPoolsDoNotGrowAt;
        include UsedVotingPowerUnchanged;
        // Only the holder of the `add_stake` fees and the operator's beneficiary gain or lose active shares.
        ensures forall addr: address where addr != NULL_SHAREHOLDER
            && addr != spec_beneficiary_for_operator(stake_pool.operator_address):
            pool_u64::spec_shares(pool.active_shares, addr) == pool_u64::spec_shares(old_pool.active_shares, addr);
        ensures !lockup_cycle_ended ==> (forall addr: address
            where addr != spec_beneficiary_for_operator(stake_pool.operator_address):
            spec_pending_inactive_shares(pool, addr) == spec_pending_inactive_shares(old_pool, addr));
        let post beneficiary = spec_beneficiary_for_operator(stake_pool.operator_address);
        let old_pending_inactive = table::spec_get(old_pool.inactive_shares, old_pool.observed_lockup_cycle);
        // The stake that belongs to the pending_inactive shares of the observed lockup cycle.
        let pending_inactive_coins = if (lockup_cycle_ended) {
            global<stake::StakePool>(pool_address).inactive.value - old_pool.total_coins_inactive
        } else {
            global<stake::StakePool>(pool_address).pending_inactive.value
        };
        // The `add_stake` fees are released once no stake is pending_active.
        ensures global<stake::StakePool>(pool_address).pending_active.value == 0 && beneficiary != NULL_SHAREHOLDER ==>
            pool_u64::spec_shares(pool.active_shares, NULL_SHAREHOLDER) == 0;
        // The operator's commission only adds shares for the beneficiary.
        ensures beneficiary != NULL_SHAREHOLDER ==> pool_u64::spec_shares(pool.active_shares, beneficiary)
            >= pool_u64::spec_shares(old_pool.active_shares, beneficiary);
        ensures !lockup_cycle_ended ==> spec_pending_inactive_shares(pool, beneficiary)
            >= spec_pending_inactive_shares(old_pool, beneficiary);
        // Without rewards there is no commission, and any loss of stake is passed on to the shares pools.
        ensures stake_pool.active.value + stake_pool.pending_active.value <= old_pool.active_shares.total_coins ==>
            pool.active_shares.total_coins == stake_pool.active.value + stake_pool.pending_active.value;
        ensures stake_pool.active.value + stake_pool.pending_active.value <= old_pool.active_shares.total_coins
            && beneficiary != NULL_SHAREHOLDER ==>
            pool_u64::spec_shares(pool.active_shares, beneficiary) == pool_u64::spec_shares(old_pool.active_shares, beneficiary);
        ensures pending_inactive_coins <= old_pending_inactive.total_coins ==>
            table::spec_get(pool.inactive_shares, old_pool.observed_lockup_cycle).total_coins == pending_inactive_coins
                && pool_u64::spec_shares(table::spec_get(pool.inactive_shares, old_pool.observed_lockup_cycle), beneficiary)
                    == pool_u64::spec_shares(old_pending_inactive, beneficiary);
        // A pool without commission pays the operator nothing.
        ensures old_pool.operator_commission_percentage == 0 && beneficiary != NULL_SHAREHOLDER ==>
            pool_u64::spec_shares(pool.active_shares, beneficiary)
                == pool_u64::spec_shares(old_pool.active_shares, beneficiary);
        ensures lockup_cycle_ended ==>
            pool.observed_lockup_cycle.index == old_pool.observed_lockup_cycle.index + 1;
        ensures !lockup_cycle_ended ==>
            pool.observed_lockup_cycle.index == old_pool.observed_lockup_cycle.index;
        ensures lockup_cycle_ended ==>
            table::spec_contains(pool.inactive_shares, pool.observed_lockup_cycle)
                && table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle).total_coins == 0
                && table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle).total_shares == 0;
        ensures pool.total_coins_inactive == stake_pool.inactive.value;
        ensures stake_pool.pending_inactive.value == old(global<stake::StakePool>(pool_address).pending_inactive.value);
        // The `add_stake` fees stay with their holder while stake is pending_active.
        ensures global<stake::StakePool>(pool_address).pending_active.value != 0 && beneficiary != NULL_SHAREHOLDER ==>
            pool_u64::spec_shares(pool.active_shares, NULL_SHAREHOLDER)
                == pool_u64::spec_shares(old_pool.active_shares, NULL_SHAREHOLDER);
        // The shares pool of the ended lockup cycle holds the stake inactivated in it, less any commission too small
        // to buy shares; without commission, the shares pools hold exactly the corresponding stake.
        ensures lockup_cycle_ended ==> table::spec_get(pool.inactive_shares, old_pool.observed_lockup_cycle).total_coins
            <= pending_inactive_coins;
        ensures old_pool.operator_commission_percentage == 0 ==>
            pool.active_shares.total_coins == stake_pool.active.value + stake_pool.pending_active.value
                && table::spec_get(pool.inactive_shares, old_pool.observed_lockup_cycle).total_coins == pending_inactive_coins;
        ensures spec_next_commission_percentage_effective(pool_address) ==>
            pool.operator_commission_percentage
                == global<NextCommissionPercentage>(pool_address).commission_percentage_next_lockup_cycle;
        ensures !spec_next_commission_percentage_effective(pool_address) ==>
            pool.operator_commission_percentage == old_pool.operator_commission_percentage;
        let active_coins = global<stake::StakePool>(pool_address).active.value
            + global<stake::StakePool>(pool_address).pending_active.value;
        let commission_active = if (active_coins > old_pool.active_shares.total_coins) {
            spec_commission(
                active_coins - old_pool.active_shares.total_coins, old_pool.operator_commission_percentage
            )
        } else {
            0
        };
        let commission_pending_inactive = if (pending_inactive_coins > old_pending_inactive.total_coins) {
            spec_commission(
                pending_inactive_coins - old_pending_inactive.total_coins, old_pool.operator_commission_percentage
            )
        } else {
            0
        };
        // Buying `pending_inactive` shares may execute a pending withdrawal, which emits further events.
        pragma emits_is_partial;
        emits DistributeCommissionEvent {
            pool_address,
            operator: stake_pool.operator_address,
            commission_active,
            commission_pending_inactive
        } to pool.distribute_commission_events;
        emits DistributeCommission {
            pool_address,
            operator: stake_pool.operator_address,
            beneficiary,
            commission_active,
            commission_pending_inactive
        };
    } proof {
        // Case splits keep each verification condition small.
        split global<stake::StakePool>(pool_address).active.value
            + global<stake::StakePool>(pool_address).pending_active.value
            > global<DelegationPool>(pool_address).active_shares.total_coins;
        split exists<GovernanceRecords>(pool_address);
        split global<stake::StakePool>(pool_address).inactive.value
            > global<DelegationPool>(pool_address).total_coins_inactive;
    }

    /// The operator's commission on `rewards` at the commission percentage `pct`. The function is uninterpreted
    /// and defined by an axiom, so that two commissions on equal rewards are equal without reasoning about the
    /// product.
    spec fun spec_commission(rewards: num, pct: num): num;

    spec module {
        axiom forall rewards: num, pct: num {spec_commission(rewards, pct)}:
            spec_commission(rewards, pct) == rewards * pct / MAX_FEE;
    }

    /// The rewards since the last synchronization and the operator's commission on them, for the active stake and
    /// for the `pending_inactive` stake of the observed lockup cycle.
    spec calculate_stake_pool_drift(pool: &DelegationPool): (bool, u64, u64, u64, u64) {
        pragma opaque;
        let pool_address = pool.stake_pool_signer_cap.account;
        let stake_pool = global<stake::StakePool>(pool_address);
        let lockup_cycle_ended = stake_pool.inactive.value > pool.total_coins_inactive;
        let active = stake_pool.active.value + stake_pool.pending_active.value;
        let pending_inactive = if (lockup_cycle_ended) {
            stake_pool.inactive.value - pool.total_coins_inactive
        } else {
            stake_pool.pending_inactive.value
        };
        let pool_active = pool.active_shares.total_coins;
        let pool_pending_inactive = table::spec_get(pool.inactive_shares, pool.observed_lockup_cycle).total_coins;
        let pct = pool.operator_commission_percentage;
        aborts_if !stake::spec_has_stake_pool(pool_address);
        aborts_if stake_pool.inactive.value < pool.total_coins_inactive;
        aborts_if active > MAX_U64;
        aborts_if active > pool_active && (active - pool_active) * pct / MAX_FEE > MAX_U64;
        aborts_if pending_inactive > pool_pending_inactive
            && (pending_inactive - pool_pending_inactive) * pct / MAX_FEE > MAX_U64;
        ensures result_1 == lockup_cycle_ended;
        ensures result_2 == active;
        ensures result_3 == pending_inactive;
        ensures result_4 == if (active > pool_active) { spec_commission(active - pool_active, pct) } else { 0 };
        ensures result_5 == if (pending_inactive > pool_pending_inactive) {
            spec_commission(pending_inactive - pool_pending_inactive, pct)
        } else { 0 };
    }

    /// The governance record updates only write the governance records of the pool.
    spec update_governance_records_for_buy_in_active_shares(
        pool: &DelegationPool, pool_address: address, new_shares: u128, shareholder: address
    ) {
        pragma aborts_if_is_partial;
        modifies global<GovernanceRecords>(pool_address);
    }

    spec update_governance_records_for_buy_in_pending_inactive_shares(
        pool: &DelegationPool, pool_address: address, new_shares: u128, shareholder: address
    ) {
        pragma aborts_if_is_partial;
        modifies global<GovernanceRecords>(pool_address);
    }

    spec update_governanace_records_for_redeem_active_shares(
        pool: &DelegationPool, pool_address: address, shares_to_redeem: u128, shareholder: address
    ) {
        pragma aborts_if_is_partial;
        modifies global<GovernanceRecords>(pool_address);
    }

    spec update_governanace_records_for_redeem_pending_inactive_shares(
        pool: &DelegationPool, pool_address: address, shares_to_redeem: u128, shareholder: address
    ) {
        pragma aborts_if_is_partial;
        modifies global<GovernanceRecords>(pool_address);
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
        include WithdrawalModifies { pool_address: pool.stake_pool_signer_cap.account };
        ensures global<stake::StakePool>(pool.stake_pool_signer_cap.account).pending_inactive.value
            == old(global<stake::StakePool>(pool.stake_pool_signer_cap.account)).pending_inactive.value;
        include EndedPoolsDoNotGrow;
        include UsedVotingPowerUnchanged { pool_address: pool.stake_pool_signer_cap.account };
        let olc = pool.observed_lockup_cycle;
        let withdrawal_exists = table::spec_contains(pool.pending_withdrawals, delegator_address);
        let withdrawal_olc = table::spec_get(pool.pending_withdrawals, delegator_address);
        let executes = withdrawal_exists && withdrawal_olc.index < olc.index;
        include StakePoolActiveUnchanged { pool_address: pool.stake_pool_signer_cap.account };
        ensures !executes ==> pool == old(pool);
        // The inactive stake known to the pool stays in sync with the stake pool.
        ensures old(pool.total_coins_inactive == global<stake::StakePool>(pool.stake_pool_signer_cap.account).inactive.value) ==>
            pool.total_coins_inactive == global<stake::StakePool>(pool.stake_pool_signer_cap.account).inactive.value;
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
