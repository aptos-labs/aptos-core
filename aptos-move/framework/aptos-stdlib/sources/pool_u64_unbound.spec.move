// This file specifies the module `pool_u64_unbound`.
// It specifies the pre/post-conditions of the functions.
spec aptos_std::pool_u64_unbound {

    // -----------------------
    // Function specifications
    // -----------------------

    spec Pool {
        // Explicit trigger: an inferred one matches every address term.
        invariant forall addr: address {table::spec_contains(shares, addr)}:
            table::spec_contains(shares, addr) ==> (table::spec_get(shares, addr) > 0);
    }

    spec fun spec_contains(pool: Pool, shareholder: address): bool {
        table::spec_contains(pool.shares, shareholder)
    }

    spec fun spec_shares(pool: Pool, shareholder: address): u128 {
        if (spec_contains(pool, shareholder)) {
            table::spec_get(pool.shares, shareholder)
        }
        else {
            0
        }
    }

    /// The shares table after `shareholder` gains `new_shares` shares.
    spec fun spec_add_shares(shares: Table<address, u128>, shareholder: address, new_shares: u128): Table<address, u128> {
        if (table::spec_contains(shares, shareholder)) {
            table::spec_set(shares, shareholder, table::spec_get(shares, shareholder) + new_shares)
        } else if (new_shares > 0) {
            table::spec_set(shares, shareholder, new_shares)
        } else {
            shares
        }
    }

    /// `shareholder` lost `num_shares` of its shares; every other shareholder is unchanged.
    spec schema SharesDeducted {
        self: Pool;
        shareholder: address;
        num_shares: u128;
        ensures forall addr: address:
            spec_shares(self, addr) == if (addr == shareholder) {
                spec_shares(old(self), addr) - num_shares
            } else {
                spec_shares(old(self), addr)
            };
    }

    spec new(): Pool {
        pragma opaque;
        aborts_if false;
        include NewPoolEnsures { scaling_factor: 1 };
    }

    spec create(): Pool {
        pragma opaque;
        aborts_if false;
        include NewPoolEnsures { scaling_factor: 1 };
    }

    spec create_with_scaling_factor(scaling_factor: u64): Pool {
        pragma opaque;
        aborts_if false;
        include NewPoolEnsures;
    }

    spec schema NewPoolEnsures {
        scaling_factor: u64;
        result: Pool;
        ensures result.total_coins == 0;
        ensures result.total_shares == 0;
        ensures result.scaling_factor == scaling_factor;
        ensures table::spec_len(result.shares) == 0;
        ensures forall addr: address: !table::spec_contains(result.shares, addr);
    }

    spec destroy_empty(self: Pool) {
        pragma opaque;
        aborts_if self.total_coins != 0;
        aborts_if table::spec_len(self.shares) != 0;
    }

    spec total_coins(self: &Pool): u64 {
        pragma opaque;
        aborts_if false;
        ensures result == self.total_coins;
    }

    spec total_shares(self: &Pool): u128 {
        pragma opaque;
        aborts_if false;
        ensures result == self.total_shares;
    }

    spec contains(self: &Pool, shareholder: address): bool {
        pragma opaque;
        aborts_if false;
        ensures result == spec_contains(self, shareholder);
    }

    spec shares(self: &Pool, shareholder: address): u128 {
        pragma opaque;
        aborts_if false;
        ensures result == spec_shares(self, shareholder);
    }

    spec balance(self: &Pool, shareholder: address): u64 {
        pragma opaque;
        let shares = spec_shares(self, shareholder);
        aborts_if self.total_coins > 0 && self.total_shares > 0
            && (shares * self.total_coins) / self.total_shares > MAX_U64;
        ensures result == spec_shares_to_amount_with_total_coins(self, shares, self.total_coins);
    }

    spec shareholders_count(self: &Pool): u64 {
        pragma opaque;
        aborts_if false;
        ensures result == table::spec_len(self.shares);
    }

    spec update_total_coins(self: &mut Pool, new_total_coins: u64) {
        pragma opaque;
        aborts_if false;
        ensures self == Pool {
            total_coins: new_total_coins,
            total_shares: old(self).total_shares,
            shares: old(self).shares,
            scaling_factor: old(self).scaling_factor,
        };
    }

    spec buy_in(self: &mut Pool, shareholder: address, coins_amount: u64): u128 {
        pragma opaque;
        let new_shares = spec_amount_to_shares_with_total_coins(self, coins_amount, self.total_coins);
        include coins_amount > 0 ==> AmountToSharesAbortsIf { total_coins: self.total_coins };
        aborts_if coins_amount > 0 && self.total_coins + coins_amount > MAX_U64;
        aborts_if coins_amount > 0 && self.total_shares + new_shares > MAX_U128;
        aborts_if coins_amount > 0 && spec_contains(self, shareholder)
            && spec_shares(self, shareholder) + new_shares > MAX_U128;
        ensures coins_amount == 0 ==> self == old(self) && result == 0;
        ensures coins_amount > 0 ==> self == Pool {
            total_coins: old(self).total_coins + coins_amount,
            total_shares: old(self).total_shares + new_shares,
            shares: spec_add_shares(old(self).shares, shareholder, new_shares),
            scaling_factor: old(self).scaling_factor,
        };
        ensures coins_amount > 0 ==> result == new_shares;
    }

    spec add_shares(self: &mut Pool, shareholder: address, new_shares: u128): u128 {
        pragma opaque;
        aborts_if spec_contains(self, shareholder) && spec_shares(self, shareholder) + new_shares > MAX_U128;
        ensures self == Pool {
            total_coins: old(self).total_coins,
            total_shares: old(self).total_shares,
            shares: spec_add_shares(old(self).shares, shareholder, new_shares),
            scaling_factor: old(self).scaling_factor,
        };
        ensures result == if (spec_contains(old(self), shareholder)) {
            spec_shares(old(self), shareholder) + new_shares
        } else {
            new_shares
        };
    }

    spec fun spec_amount_to_shares_with_total_coins(pool: Pool, coins_amount: u64, total_coins: u64): u128 {
        if (pool.total_coins == 0 || pool.total_shares == 0) {
            coins_amount * pool.scaling_factor
        }
        else {
            (coins_amount * pool.total_shares) / total_coins
        }
    }

    spec schema AmountToSharesAbortsIf {
        self: Pool;
        coins_amount: u64;
        total_coins: u64;
        aborts_if self.total_coins > 0 && self.total_shares > 0 && total_coins == 0;
        aborts_if self.total_coins > 0 && self.total_shares > 0 && total_coins > 0
            && (coins_amount * self.total_shares) / total_coins > MAX_U128;
        aborts_if (self.total_coins == 0 || self.total_shares == 0)
            && coins_amount * self.scaling_factor > MAX_U128;
    }

    spec amount_to_shares(self: &Pool, coins_amount: u64): u128 {
        pragma opaque;
        include AmountToSharesAbortsIf { total_coins: self.total_coins };
        ensures result == spec_amount_to_shares_with_total_coins(self, coins_amount, self.total_coins);
    }

    spec amount_to_shares_with_total_coins(self: &Pool, coins_amount: u64, total_coins: u64): u128 {
        pragma opaque;
        include AmountToSharesAbortsIf;
        ensures result == spec_amount_to_shares_with_total_coins(self, coins_amount, total_coins);
    }

    spec fun spec_shares_to_amount_with_total_coins(pool: Pool, shares: u128, total_coins: u64): u64 {
        if (pool.total_coins == 0 || pool.total_shares == 0) {
            0
        }
        else {
            (shares * total_coins) / pool.total_shares
        }
    }

    spec shares_to_amount(self: &Pool, shares: u128): u64 {
        pragma opaque;
        aborts_if self.total_coins > 0 && self.total_shares > 0
            && (shares * self.total_coins) / self.total_shares > MAX_U64;
        ensures result == spec_shares_to_amount_with_total_coins(self, shares, self.total_coins);
    }

    spec shares_to_amount_with_total_coins(self: &Pool, shares: u128, total_coins: u64): u64 {
        pragma opaque;
        aborts_if self.total_coins > 0 && self.total_shares > 0
            && (shares * total_coins) / self.total_shares > MAX_U64;
        ensures result == spec_shares_to_amount_with_total_coins(self, shares, total_coins);
    }

    spec shares_to_amount_with_total_stats(
        self: &Pool,
        shares: u128,
        total_coins: u64,
        total_shares: u128,
    ): u64 {
        pragma opaque;
        aborts_if self.total_coins > 0 && total_shares > 0
            && (shares * total_coins) / total_shares > MAX_U64;
        ensures result == if (self.total_coins == 0 || total_shares == 0) { 0 }
            else { (shares * total_coins) / total_shares };
    }

    spec multiply_then_divide(self: &Pool, x: u128, y: u128, z: u128): u128 {
        pragma opaque;
        aborts_if z == 0;
        aborts_if (x * y) / z > MAX_U128;
        ensures result == (x * y) / z;
    }

    spec redeem_shares(self: &mut Pool, shareholder: address, shares_to_redeem: u128): u64 {
        pragma opaque;
        let redeemed_coins = spec_shares_to_amount_with_total_coins(self, shares_to_redeem, self.total_coins);
        aborts_if !spec_contains(self, shareholder);
        aborts_if spec_shares(self, shareholder) < shares_to_redeem;
        aborts_if shares_to_redeem > 0 && self.total_coins > 0 && self.total_shares > 0
            && (shares_to_redeem * self.total_coins) / self.total_shares > MAX_U64;
        aborts_if shares_to_redeem > 0 && self.total_coins < redeemed_coins;
        aborts_if shares_to_redeem > 0 && self.total_shares < shares_to_redeem;
        ensures shares_to_redeem == 0 ==> self == old(self) && result == 0;
        ensures shares_to_redeem > 0 ==> self.total_coins == old(self).total_coins - redeemed_coins;
        ensures shares_to_redeem > 0 ==> self.total_shares == old(self).total_shares - shares_to_redeem;
        ensures self.scaling_factor == old(self).scaling_factor;
        include SharesDeducted { num_shares: shares_to_redeem };
        ensures shares_to_redeem > 0 ==> result == redeemed_coins;
    }

    spec transfer_shares(
        self: &mut Pool,
        shareholder_1: address,
        shareholder_2: address,
        shares_to_transfer: u128
    ) {
        pragma opaque;
        aborts_if !spec_contains(self, shareholder_1);
        aborts_if spec_shares(self, shareholder_1) < shares_to_transfer;
        aborts_if shares_to_transfer > 0 && shareholder_1 != shareholder_2 && spec_contains(self, shareholder_2)
            && spec_shares(self, shareholder_2) + shares_to_transfer > MAX_U128;
        ensures self.total_coins == old(self).total_coins;
        ensures self.total_shares == old(self).total_shares;
        ensures self.scaling_factor == old(self).scaling_factor;
        ensures forall addr: address:
            spec_shares(self, addr) == spec_shares(old(self), addr)
                - (if (addr == shareholder_1) { shares_to_transfer } else { 0 })
                + (if (addr == shareholder_2) { shares_to_transfer } else { 0 });
    }

    spec deduct_shares(self: &mut Pool, shareholder: address, num_shares: u128): u128 {
        pragma opaque;
        aborts_if !spec_contains(self, shareholder);
        aborts_if spec_shares(self, shareholder) < num_shares;
        ensures self.total_coins == old(self).total_coins;
        ensures self.total_shares == old(self).total_shares;
        ensures self.scaling_factor == old(self).scaling_factor;
        include SharesDeducted;
        ensures result == spec_shares(old(self), shareholder) - num_shares;
    }
}
