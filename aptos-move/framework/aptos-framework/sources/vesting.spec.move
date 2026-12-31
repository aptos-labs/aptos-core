spec aptos_framework::vesting {
    /// <high-level-req>
    /// No.: 1
    /// Requirement: In order to retrieve the address of the underlying stake pool, the vesting start timestamp of the
    /// vesting contract, the duration of the vesting period, the remaining grant of a vesting contract, the beneficiary
    /// account of a shareholder in a vesting contract, the percentage of accumulated rewards that is paid to the
    /// operator as commission, the operator who runs the validator, the voter who will be voting on-chain, and the
    /// vesting schedule of a vesting contract, the supplied vesting contract should exist.
    /// Criticality: Low
    /// Implementation: The vesting_start_secs, period_duration_secs, remaining_grant, beneficiary,
    /// operator_commission_percentage, operator, voter, and vesting_schedule functions ensure that the supplied vesting
    /// contract address exists by calling the assert_vesting_contract_exists function.
    /// Enforcement: Formally verified via [high-level-req-1](assert_vesting_contract_exists).
    ///
    /// No.: 2
    /// Requirement: The vesting pool should not exceed a maximum of 30 shareholders.
    /// Criticality: Medium
    /// Implementation: The maximum number of shareholders a vesting pool can support is stored as a constant in
    /// MAXIMUM_SHAREHOLDERS which is passed to the pool_u64::create function.
    /// Enforcement: Formally verified via a [high-level-spec-2](global invariant).
    ///
    /// No.: 3
    /// Requirement: Retrieving all the vesting contracts of a given address and retrieving the list of beneficiaries from
    /// a vesting contract should never fail.
    /// Criticality: Medium
    /// Implementation: The function vesting_contracts checks if the supplied admin address contains an AdminStore
    /// resource and returns all the vesting contracts as a vector<address>. Otherwise it returns an empty vector. The
    /// function get_beneficiary checks for a given vesting contract, a specific shareholder exists, and if so, the
    /// beneficiary will be returned, otherwise it will simply return the address of the shareholder.
    /// Enforcement: Formally verified via [high-level-spec-3.1](vesting_contracts) and
    /// [high-level-spec-3.2](get_beneficiary).
    ///
    /// No.: 4
    /// Requirement: The shareholders should be able to start vesting only after the vesting cliff and the first vesting
    /// period have transpired.
    /// Criticality: High
    /// Implementation: The end of the vesting cliff is stored under VestingContract.vesting_schedule.start_timestamp_secs.
    /// The vest function always checks that timestamp::now_seconds is greater or equal to the end of the vesting cliff
    /// period.
    /// Enforcement: Formally verified via [high-level-req-4](vest) that before the cliff ends or before the next period
    /// completes, vest leaves the vesting schedule and the remaining grant unchanged.
    ///
    /// No.: 5
    /// Requirement: In order to retrieve the total accumulated rewards that have not been distributed, the accumulated
    /// rewards of a given beneficiary, the list of al shareholders in a vesting contract,the shareholder address given
    /// the beneficiary address in a given vesting contract, to terminate a vesting contract and to distribute any
    /// withdrawable stake from the stake pool, the supplied vesting contract should exist and be active.
    /// Criticality: Low
    /// Implementation: The distribute, terminate_vesting_contract, shareholder, shareholders, accumulated_rewards,
    /// and total_accumulated_rewards functions ensure that the supplied vesting contract address exists and is active
    /// by calling the assert_active_vesting_contract function.
    /// Enforcement: Formally verified via [high-level-spec-5](ActiveVestingContractAbortsIf).
    ///
    /// No.: 6
    /// Requirement: A new vesting schedule should not be allowed to start vesting in the past or to supply an empty
    /// schedule or for the period duration to be zero.
    /// Criticality: High
    /// Implementation: The create_vesting_schedule function ensures that the length of the schedule vector is greater
    /// than 0, that the period duration is greater than 0 and that the start_timestamp_secs is greater or equal to
    /// timestamp::now_seconds.
    /// Enforcement: Formally verified via [high-level-req-6](create_vesting_schedule).
    ///
    /// No.: 7
    /// Requirement: The shareholders should be able to vest the tokens from previous periods.
    /// Criticality: High
    /// Implementation: When vesting, the last_completed_period is checked against the next period to vest. This allows
    /// to unlock vested tokens for the next period since last vested, in case they didn't call vest for some periods.
    /// Enforcement: Formally verified via [high-level-req-7](vest) that each vest advances last_vested_period by exactly
    /// one once a period is due, so no period is skipped.
    ///
    /// No.: 8
    /// Requirement: Actions such as obtaining a list of shareholders, calculating accrued rewards, distributing
    /// withdrawable stake, and terminating the vesting contract should be accessible exclusively while the vesting
    /// contract remains active.
    /// Criticality: Low
    /// Implementation: Restricting access to inactive vesting contracts is achieved through the
    /// assert_active_vesting_contract function.
    /// Enforcement: Formally verified via [high-level-spec-8](ActiveVestingContractAbortsIf).
    ///
    /// No.: 9
    /// Requirement: The ability to terminate a vesting contract should only be available to the owner.
    /// Criticality: High
    /// Implementation: Limiting the access of accounts to specific function, is achieved by asserting that the signer
    /// matches the admin of the VestingContract.
    /// Enforcement: Formally verified via [high-level-req-9](verify_admin).
    ///
    /// No.: 10
    /// Requirement: A new vesting contract should not be allowed to have an empty list of shareholders, have a different
    /// amount of shareholders than buy-ins, and provide a withdrawal address which is either reserved or not registered
    /// for apt.
    /// Criticality: High
    /// Implementation: The create_vesting_contract function ensures that the withdrawal_address is not a reserved
    /// address, that it is registered for apt, that the list of shareholders is non-empty, and that the amount of
    /// shareholders matches the amount of buy_ins.
    /// Enforcement: Audited that create_vesting_contract performs these checks. Its
    /// [high-level-req-10](create_vesting_contract) spec is not verified: the grant pool built by the shareholder loop
    /// is not tracked, so the pool's shareholder limit cannot be established for the new contract.
    ///
    /// No.: 11
    /// Requirement: Creating a vesting contract account should require the signer (admin) to own an admin store and should
    /// enforce that the seed of the resource account is composed of the admin store's nonce, the vesting pool salt,
    /// and the custom contract creation seed.
    /// Criticality: Medium
    /// Implementation: The create_vesting_contract_account concatenates to the seed first the admin_store.nonce then
    /// the VESTING_POOL_SALT then the contract_creation_seed and then it is passed to the create_resource_account
    /// function.
    /// Enforcement: Enforced via [high-level-req-11](create_vesting_contract_account).
    /// </high-level-req>
    spec module {
        pragma verify = true;
        // property 2: The vesting pool should not exceed a maximum of 30 shareholders.
        /// [high-level-spec-2]
        // Explicit trigger: an inferred one matches every address term.
        invariant forall a: address {exists<VestingContract>(a)} where exists<VestingContract>(a):
            global<VestingContract>(a).grant_pool.shareholders_limit <= MAXIMUM_SHAREHOLDERS;
    }

    spec stake_pool_address(vesting_contract_address: address): address {
        aborts_if !exists<VestingContract>(vesting_contract_address);
    }

    spec vesting_start_secs(vesting_contract_address: address): u64 {
        aborts_if !exists<VestingContract>(vesting_contract_address);
    }

    spec period_duration_secs(vesting_contract_address: address): u64 {
        aborts_if !exists<VestingContract>(vesting_contract_address);
    }

    spec remaining_grant(vesting_contract_address: address): u64 {
        aborts_if !exists<VestingContract>(vesting_contract_address);
    }

    spec beneficiary(vesting_contract_address: address, shareholder: address): address {
        aborts_if !exists<VestingContract>(vesting_contract_address);
    }

    spec operator_commission_percentage(vesting_contract_address: address): u64 {
        aborts_if !exists<VestingContract>(vesting_contract_address);
    }

    spec vesting_contracts(admin: address): vector<address> {
        /// [high-level-spec-3.1]
        aborts_if false;
    }

    spec operator(vesting_contract_address: address): address {
        aborts_if !exists<VestingContract>(vesting_contract_address);
    }

    spec voter(vesting_contract_address: address): address {
        aborts_if !exists<VestingContract>(vesting_contract_address);
    }

    spec vesting_schedule(vesting_contract_address: address): VestingSchedule {
        aborts_if !exists<VestingContract>(vesting_contract_address);
    }

    spec total_accumulated_rewards(vesting_contract_address: address): u64 {
        include TotalAccumulatedRewardsAbortsIf;
        ensures result == spec_total_accumulated_rewards(vesting_contract_address);
    }

    /// The active stake minus the remaining grant and the unpaid commission.
    spec fun spec_total_accumulated_rewards(vesting_contract_address: address): u64 {
        let vesting_contract = global<VestingContract>(vesting_contract_address);
        let staking_contract = simple_map::spec_get(
            global<staking_contract::Store>(vesting_contract_address).staking_contracts,
            vesting_contract.staking.operator
        );
        let stake_pool = global<stake::StakePool>(staking_contract.pool_address);
        let total_active_stake = coin::value(stake_pool.active) + coin::value(stake_pool.pending_active);
        let commission_amount = (total_active_stake - staking_contract.principal)
            * staking_contract.commission_percentage / 100;
        total_active_stake - vesting_contract.remaining_grant - commission_amount
    }

    spec schema TotalAccumulatedRewardsAbortsIf {
        vesting_contract_address: address;

        include ActiveVestingContractAbortsIf{contract_address: vesting_contract_address};
        let vesting_contract = global<VestingContract>(vesting_contract_address);

        let staker = vesting_contract_address;
        let operator = vesting_contract.staking.operator;
        let staking_contracts = global<staking_contract::Store>(staker).staking_contracts;
        let staking_contract = simple_map::spec_get(staking_contracts, operator);

        aborts_if !exists<staking_contract::Store>(staker);
        aborts_if !simple_map::spec_contains_key(staking_contracts, operator);

        let pool_address = staking_contract.pool_address;
        let stake_pool = global<stake::StakePool>(pool_address);
        let active = coin::value(stake_pool.active);
        let pending_active = coin::value(stake_pool.pending_active);
        let total_active_stake = active + pending_active;
        let accumulated_rewards = total_active_stake - staking_contract.principal;
        aborts_if !exists<stake::StakePool>(pool_address);
        aborts_if active + pending_active > MAX_U64;
        aborts_if total_active_stake < staking_contract.principal;
        aborts_if accumulated_rewards * staking_contract.commission_percentage > MAX_U64;
        aborts_if total_active_stake < vesting_contract.remaining_grant;
        aborts_if total_active_stake - vesting_contract.remaining_grant
            < accumulated_rewards * staking_contract.commission_percentage / 100;
    }

    spec accumulated_rewards(vesting_contract_address: address, shareholder_or_beneficiary: address): u64 {
        include TotalAccumulatedRewardsAbortsIf;
        let total_rewards = spec_total_accumulated_rewards(vesting_contract_address);
        let grant_pool = global<VestingContract>(vesting_contract_address).grant_pool;
        let shares = pool_u64::spec_shares(
            grant_pool, spec_shareholder(vesting_contract_address, shareholder_or_beneficiary)
        );
        aborts_if grant_pool.total_coins > 0 && grant_pool.total_shares > 0
            && (shares * total_rewards) / grant_pool.total_shares > MAX_U64;
        ensures result == pool_u64::spec_shares_to_amount_with_total_coins(grant_pool, shares, total_rewards);
    }

    spec shareholders(vesting_contract_address: address): vector<address> {
        include ActiveVestingContractAbortsIf{contract_address: vesting_contract_address};
    }

    spec fun spec_shareholder(vesting_contract_address: address, shareholder_or_beneficiary: address): address;

    spec shareholder(vesting_contract_address: address, shareholder_or_beneficiary: address): address {
        pragma opaque;
        include ActiveVestingContractAbortsIf{contract_address: vesting_contract_address};
        ensures [abstract] result == spec_shareholder(vesting_contract_address, shareholder_or_beneficiary);
    }

    spec create_vesting_schedule(
        schedule: vector<FixedPoint32>,
        start_timestamp_secs: u64,
        period_duration: u64,
    ): VestingSchedule {
        /// [high-level-req-6]
        aborts_if !(len(schedule) > 0);
        aborts_if !(period_duration > 0);
        aborts_if !exists<timestamp::CurrentTimeMicroseconds>(@aptos_framework);
        aborts_if !(start_timestamp_secs >= timestamp::now_seconds());
    }

    spec create_vesting_contract {
        pragma aborts_if_is_partial;
        // TODO: Data invariant does not hold.
        pragma verify = false;
        /// [high-level-req-10]
        aborts_if withdrawal_address == @aptos_framework || withdrawal_address == @vm_reserved;
        aborts_if !exists<account::Account>(withdrawal_address);
        aborts_if !exists<coin::CoinStore<AptosCoin>>(withdrawal_address);
        aborts_if len(shareholders) == 0;
        // property 2: The vesting pool should not exceed a maximum of 30 shareholders.
        aborts_if simple_map::spec_len(buy_ins) != len(shareholders);
        ensures global<VestingContract>(result).grant_pool.shareholders_limit == 30;
    }

    spec unlock_rewards(contract_address: address) {
        pragma aborts_if_is_partial;
        include UnlockRewardsAbortsIf;
    }

    spec schema UnlockRewardsAbortsIf {
        contract_address: address;

        // Partial: the aborts of unlocking the rewards from the staking contract are not specified.
        include TotalAccumulatedRewardsAbortsIf { vesting_contract_address: contract_address };
    }

    spec unlock_rewards_many(contract_addresses: vector<address>) {
        pragma aborts_if_is_partial;
        aborts_if len(contract_addresses) == 0;
    }

    spec vest(contract_address: address) {
        pragma aborts_if_is_partial;
        include UnlockRewardsAbortsIf;
        let pre = global<VestingContract>(contract_address);
        let post post_vc = global<VestingContract>(contract_address);
        let schedule = pre.vesting_schedule;
        let now = timestamp::spec_now_seconds();
        let not_due = schedule.start_timestamp_secs > now
            || (now - schedule.start_timestamp_secs) / schedule.period_duration < schedule.last_vested_period + 1;
        /// [high-level-req-4]
        ensures not_due ==> post_vc.vesting_schedule == schedule && post_vc.remaining_grant == pre.remaining_grant;
        /// [high-level-req-7]
        ensures !not_due ==> post_vc.vesting_schedule.last_vested_period == schedule.last_vested_period + 1;
        ensures post_vc.remaining_grant <= pre.remaining_grant;
        pragma emits_is_partial;
        emits Vest {
            admin: pre.admin,
            vesting_contract_address: contract_address,
            staking_pool_address: pre.staking.pool_address,
            period_vested: schedule.last_vested_period + 1,
            amount: pre.remaining_grant - post_vc.remaining_grant
        } if !not_due;
    }

    spec vest_many(contract_addresses: vector<address>) {
        pragma aborts_if_is_partial;
        aborts_if len(contract_addresses) == 0;
    }

    spec distribute(contract_address: address) {
        pragma aborts_if_is_partial;
        // Partial: the aborts of the distribution loops and of depositing the coins are not specified.
        include ActiveVestingContractAbortsIf;

        let vesting_contract = global<VestingContract>(contract_address);
        include WithdrawStakeAbortsIf { vesting_contract };
    }

    spec distribute_many(contract_addresses: vector<address>) {
        pragma aborts_if_is_partial;
        aborts_if len(contract_addresses) == 0;
    }

    spec terminate_vesting_contract(admin: &signer, contract_address: address) {
        pragma aborts_if_is_partial;
        // Partial: the aborts of the distribution loop, of reading the stake and of unlocking it are not specified.
        include ActiveVestingContractAbortsIf;

        let vesting_contract = global<VestingContract>(contract_address);
        include WithdrawStakeAbortsIf { vesting_contract };
        aborts_if signer::address_of(admin) != vesting_contract.admin;
        let post post_vesting_contract = global<VestingContract>(contract_address);
        ensures post_vesting_contract.state == VESTING_POOL_TERMINATED;
        ensures post_vesting_contract.remaining_grant == 0;
        pragma emits_is_partial;
        emits Terminate { admin: vesting_contract.admin, vesting_contract_address: contract_address };
    }

    spec admin_withdraw(admin: &signer, contract_address: address) {
        pragma aborts_if_is_partial;
        // Partial: the aborts of the distribution loop and of moving the coins to the withdrawal address are not
        // specified.
        let vesting_contract = global<VestingContract>(contract_address);
        aborts_if vesting_contract.state != VESTING_POOL_TERMINATED;

        include VerifyAdminAbortsIf;
        include WithdrawStakeAbortsIf { vesting_contract };
    }

    spec update_operator(
        admin: &signer,
        contract_address: address,
        new_operator: address,
        commission_percentage: u64,
    ) {
        pragma aborts_if_is_partial;
        // Partial: the aborts of the distribution loop and of paying the commission are not specified.
        include VerifyAdminAbortsIf;

        let vesting_contract = global<VestingContract>(contract_address);
        let acc = vesting_contract.signer_cap.account;
        let old_operator = vesting_contract.staking.operator;
        include staking_contract::ContractExistsAbortsIf { staker: acc, operator: old_operator };
        aborts_if commission_percentage > 100;
        let store = global<staking_contract::Store>(acc);
        let staking_contracts = store.staking_contracts;
        aborts_if simple_map::spec_contains_key(staking_contracts, new_operator);

        let staking_contract = simple_map::spec_get(staking_contracts, old_operator);
        include staking_contract::DistributeInternalAbortsIf { staker: acc, operator: old_operator, staking_contract };

        let post post_vesting_contract = global<VestingContract>(contract_address);
        ensures post_vesting_contract.staking.operator == new_operator;
        ensures post_vesting_contract.staking.commission_percentage == commission_percentage;
        pragma emits_is_partial;
        emits UpdateOperator {
            admin: vesting_contract.admin,
            vesting_contract_address: contract_address,
            staking_pool_address: vesting_contract.staking.pool_address,
            old_operator,
            new_operator,
            commission_percentage
        };
    }

    /// Switches the operator and keeps the commission percentage.
    spec update_operator_with_same_commission(
        admin: &signer,
        contract_address: address,
        new_operator: address,
    ) {
        pragma aborts_if_is_partial;
        // Partial: the aborts of the distribution loop and of paying the commission are not specified.
        include VerifyAdminAbortsIf;

        let vesting_contract = global<VestingContract>(contract_address);
        let acc = vesting_contract.signer_cap.account;
        let old_operator = vesting_contract.staking.operator;
        let commission_percentage = vesting_contract.staking.commission_percentage;
        include staking_contract::ContractExistsAbortsIf { staker: acc, operator: old_operator };
        aborts_if commission_percentage > 100;
        let staking_contracts = global<staking_contract::Store>(acc).staking_contracts;
        aborts_if simple_map::spec_contains_key(staking_contracts, new_operator);

        let staking_contract = simple_map::spec_get(staking_contracts, old_operator);
        include staking_contract::DistributeInternalAbortsIf { staker: acc, operator: old_operator, staking_contract };

        let post post_vesting_contract = global<VestingContract>(contract_address);
        ensures post_vesting_contract.staking.operator == new_operator;
        ensures post_vesting_contract.staking.commission_percentage == commission_percentage;
    }

    spec update_commission_percentage(
        admin: &signer,
        contract_address: address,
        new_commission_percentage: u64,
    ) {
        pragma aborts_if_is_partial;
        // Partial: the aborts of distributing the unlocked stake and of paying the commission are not specified.
        include VerifyAdminAbortsIf;
        aborts_if new_commission_percentage > 100;

        let vesting_contract = global<VestingContract>(contract_address);
        include staking_contract::ContractExistsAbortsIf {
            staker: vesting_contract.signer_cap.account,
            operator: vesting_contract.staking.operator,
        };

        let post post_vesting_contract = global<VestingContract>(contract_address);
        ensures post_vesting_contract.staking.commission_percentage == new_commission_percentage;
    }

    spec update_voter(
        admin: &signer,
        contract_address: address,
        new_voter: address,
    ) {
        include VerifyAdminAbortsIf;

        let vesting_contract = global<VestingContract>(contract_address);
        let operator = vesting_contract.staking.operator;
        let staker = vesting_contract.signer_cap.account;

        include staking_contract::UpdateVoterSchema;
        let staking_pool_address =
            simple_map::spec_get(global<staking_contract::Store>(staker).staking_contracts, operator).pool_address;
        emits staking_contract::UpdateVoter {
            operator,
            pool_address: staking_pool_address,
            old_voter: old(global<stake::StakePool>(staking_pool_address).delegated_voter),
            new_voter
        };
        emits UpdateVoter {
            admin: vesting_contract.admin,
            vesting_contract_address: contract_address,
            staking_pool_address: vesting_contract.staking.pool_address,
            old_voter: vesting_contract.staking.voter,
            new_voter
        };
    }

    spec reset_lockup(
        admin: &signer,
        contract_address: address,
    ) {
        aborts_if !exists<VestingContract>(contract_address);
        let vesting_contract = global<VestingContract>(contract_address);
        aborts_if signer::address_of(admin) != vesting_contract.admin;

        let operator = vesting_contract.staking.operator;
        let staker = vesting_contract.signer_cap.account;

        include staking_contract::ContractExistsAbortsIf {staker, operator};
        include staking_contract::IncreaseLockupWithCapAbortsIf {staker, operator};

        let store = global<staking_contract::Store>(staker);
        let staking_contract = simple_map::spec_get(store.staking_contracts, operator);
        let pool_address = staking_contract.owner_cap.pool_address;
        aborts_if !exists<stake::StakePool>(vesting_contract.staking.pool_address);
        let staking_pool_address =
            simple_map::spec_get(global<staking_contract::Store>(staker).staking_contracts, operator).pool_address;
        emits stake::IncreaseLockup {
            pool_address: staking_pool_address,
            old_locked_until_secs: old(global<stake::StakePool>(staking_pool_address).locked_until_secs),
            new_locked_until_secs: global<stake::StakePool>(staking_pool_address).locked_until_secs
        };
        emits staking_contract::ResetLockup { operator, pool_address: staking_pool_address };
        emits ResetLockup {
            admin: vesting_contract.admin,
            vesting_contract_address: contract_address,
            staking_pool_address: vesting_contract.staking.pool_address,
            new_lockup_expiration_secs: global<stake::StakePool>(vesting_contract.staking.pool_address).locked_until_secs
        };
    }

    spec set_beneficiary(
        admin: &signer,
        contract_address: address,
        shareholder: address,
        new_beneficiary: address,
    ) {
        aborts_if !account::spec_exists_at(new_beneficiary);
        aborts_if !exists<coin::CoinInfo<AptosCoin>>(@aptos_framework);
        include VerifyAdminAbortsIf;
        let post vesting_contract = global<VestingContract>(contract_address);
        ensures simple_map::spec_contains_key(vesting_contract.beneficiaries,shareholder);
        let old_contract = global<VestingContract>(contract_address);
        emits SetBeneficiary {
            admin: old_contract.admin,
            vesting_contract_address: contract_address,
            shareholder,
            old_beneficiary: if (simple_map::spec_contains_key(old_contract.beneficiaries, shareholder)) {
                simple_map::spec_get(old_contract.beneficiaries, shareholder)
            } else {
                shareholder
            },
            new_beneficiary
        };
    }

    spec reset_beneficiary(
        account: &signer,
        contract_address: address,
        shareholder: address,
    ) {
        aborts_if !exists<VestingContract>(contract_address);

        let addr = signer::address_of(account);
        let vesting_contract = global<VestingContract>(contract_address);
        aborts_if addr != vesting_contract.admin && !std::string::spec_internal_check_utf8(ROLE_BENEFICIARY_RESETTER);
        aborts_if addr != vesting_contract.admin && !exists<VestingAccountManagement>(contract_address);
        let roles = global<VestingAccountManagement>(contract_address).roles;
        let role = std::string::spec_utf8(ROLE_BENEFICIARY_RESETTER);
        aborts_if addr != vesting_contract.admin && !simple_map::spec_contains_key(roles, role);
        aborts_if addr != vesting_contract.admin && addr != simple_map::spec_get(roles, role);

        let post post_vesting_contract = global<VestingContract>(contract_address);
        ensures !simple_map::spec_contains_key(post_vesting_contract.beneficiaries,shareholder);
    }

    spec set_management_role(
        admin: &signer,
        contract_address: address,
        role: String,
        role_holder: address,
    ) {
        include SetManagementRoleAbortsIf;
    }

    spec set_beneficiary_resetter(
        admin: &signer,
        contract_address: address,
        beneficiary_resetter: address,
    ) {
        aborts_if !std::string::spec_internal_check_utf8(ROLE_BENEFICIARY_RESETTER);
        include SetManagementRoleAbortsIf;
    }

    spec get_role_holder(contract_address: address, role: String): address {
        aborts_if !exists<VestingAccountManagement>(contract_address);
        let roles = global<VestingAccountManagement>(contract_address).roles;
        aborts_if !simple_map::spec_contains_key(roles,role);
    }

    spec get_vesting_account_signer(admin: &signer, contract_address: address): signer {
        pragma opaque;
        include VerifyAdminAbortsIf;
        ensures signer::address_of(result)
            == global<VestingContract>(contract_address).signer_cap.account;
    }

    spec get_vesting_account_signer_internal(vesting_contract: &VestingContract): signer {
        aborts_if false;
        ensures signer::address_of(result) == vesting_contract.signer_cap.account;
    }

    spec create_vesting_contract_account(
        admin: &signer,
        contract_creation_seed: vector<u8>,
    ): (signer, SignerCapability) {
        let admin_addr = signer::address_of(admin);
        let admin_store = global<AdminStore>(admin_addr);
        let seed = bcs::to_bytes(admin_addr);
        let nonce = bcs::to_bytes(admin_store.nonce);

        let first = concat(seed, nonce);
        let second = concat(first, VESTING_POOL_SALT);
        let end = concat(second, contract_creation_seed);

        /// [high-level-req-11]
        let resource_addr = account::spec_create_resource_address(admin_addr, end);
        aborts_if !exists<AdminStore>(admin_addr);
        aborts_if len(account::ZERO_AUTH_KEY) != 32;
        aborts_if admin_store.nonce + (1 as u64) > (MAX_U64 as u64);
        aborts_if exists<account::Account>(resource_addr);
        include account::EnsureResourceExistsAbortsIf { addr: resource_addr };

        let post post_acc = global<account::Account>(resource_addr);
        // `coin::register` only checks that the coin is initialized.
        aborts_if !aptos_std::type_info::spec_is_struct<AptosCoin>();
        aborts_if !exists<coin::CoinInfo<AptosCoin>>(@aptos_framework);
        ensures exists<account::Account>(resource_addr) && post_acc.authentication_key == account::ZERO_AUTH_KEY;
        ensures signer::address_of(result_1) == resource_addr;
        ensures result_2.account == resource_addr;
    }

    spec verify_admin(admin: &signer, vesting_contract: &VestingContract) {
        /// [high-level-req-9]
        aborts_if signer::address_of(admin) != vesting_contract.admin;
    }

    spec assert_vesting_contract_exists(contract_address: address) {
        /// [high-level-req-1]
        aborts_if !exists<VestingContract>(contract_address);
    }

    spec assert_active_vesting_contract(contract_address: address) {
        pragma opaque;
        include ActiveVestingContractAbortsIf;
    }

    spec unlock_stake(vesting_contract: &VestingContract, amount: u64) {
        pragma aborts_if_is_partial;
        // Partial: the aborts of the distribution loop, of paying the commission and of unlocking the stake are not
        // specified.
        include UnlockStakeAbortsIf;
    }

    spec schema UnlockStakeAbortsIf {
        vesting_contract: &VestingContract;
        amount: u64;

        // verify staking_contract::unlock_stake()
        let acc = vesting_contract.signer_cap.account;
        let operator = vesting_contract.staking.operator;
        include amount != 0 ==> staking_contract::ContractExistsAbortsIf { staker: acc, operator };

        // verify staking_contract::distribute_internal()
        let store = global<staking_contract::Store>(acc);
        let staking_contract = simple_map::spec_get(store.staking_contracts, operator);
        include amount != 0 ==> staking_contract::DistributeInternalAbortsIf { staker: acc, operator, staking_contract };
    }

    spec withdraw_stake(vesting_contract: &VestingContract, contract_address: address): Coin<AptosCoin> {
        pragma aborts_if_is_partial;
        // Partial: the aborts of the distribution loop and of withdrawing the coins are not specified.
        include WithdrawStakeAbortsIf;
    }

    spec schema WithdrawStakeAbortsIf {
        vesting_contract: &VestingContract;
        contract_address: address;

        let operator = vesting_contract.staking.operator;
        include staking_contract::ContractExistsAbortsIf { staker: contract_address, operator };

        // verify staking_contract::distribute_internal()
        let store = global<staking_contract::Store>(contract_address);
        let staking_contract = simple_map::spec_get(store.staking_contracts, operator);
        include staking_contract::DistributeInternalAbortsIf { staker: contract_address, operator, staking_contract };
    }

    spec get_beneficiary(contract: &VestingContract, shareholder: address): address {
        /// [high-level-spec-3.2]
        aborts_if false;
    }

    spec schema SetManagementRoleAbortsIf {
        contract_address: address;
        admin: signer;
        aborts_if !exists<VestingContract>(contract_address);
        let vesting_contract = global<VestingContract>(contract_address);
        aborts_if signer::address_of(admin) != vesting_contract.admin;
        // A missing role store is created at the account of the signer capability.
        let cap_account = vesting_contract.signer_cap.account;
        aborts_if !exists<VestingAccountManagement>(contract_address)
            && (exists<VestingAccountManagement>(cap_account) || cap_account != contract_address);
    }

    spec schema VerifyAdminAbortsIf {
        contract_address: address;
        admin: signer;

        aborts_if !exists<VestingContract>(contract_address);
        let vesting_contract = global<VestingContract>(contract_address);
        aborts_if signer::address_of(admin) != vesting_contract.admin;
    }

    spec schema ActiveVestingContractAbortsIf {
        contract_address: address;
        /// [high-level-spec-5]
        aborts_if !exists<VestingContract>(contract_address);
        let vesting_contract = global<VestingContract>(contract_address);
        /// [high-level-spec-8]
        aborts_if vesting_contract.state != VESTING_POOL_ACTIVE;
    }
}
