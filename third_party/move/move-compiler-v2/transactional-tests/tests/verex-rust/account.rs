// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses account=0x42

//# publish

/// Balances under an address, with entry functions.
pub mod account {
    use mv::{entry, Address, Key, Linear, Signer, Store};

    #[derive(Clone, Store)]
    struct BalanceValue {
        value: u64,
    }

    /// The balance resource.
    #[derive(Key, Linear)]
    struct Balance {
        balance: BalanceValue,
    }

    const E_INSUFFICIENT_BALANCE: u64 = 1;

    #[entry]
    pub fn deposit(addr: Address, amount: u64) {
        let mut balance = mv::borrow_mut::<Balance>(addr);
        let value = &mut balance.balance.value;
        *value = *value + amount;
    }

    #[entry]
    pub fn withdraw(addr: Address, amount: u64) {
        let mut balance = mv::borrow_mut::<Balance>(addr);
        let value = &mut balance.balance.value;
        let current = *value;
        if current < amount {
            mv::abort(E_INSUFFICIENT_BALANCE);
        }
        *value = *value - amount;
    }

    #[entry]
    pub fn publish(account: &Signer, amount: u64) {
        mv::move_to(account, Balance {
            balance: BalanceValue { value: amount },
        });
    }

    pub fn is_published(addr: Address) -> bool {
        mv::exists::<Balance>(addr)
    }

    pub fn remove(addr: Address) -> u64 {
        let Balance { balance } = mv::move_from::<Balance>(addr);
        balance.value
    }

    pub fn balance_of(addr: Address) -> u64 {
        mv::borrow::<Balance>(addr).balance.value
    }
}

//# run 0x42::account::is_published --args @0x42

//# run 0x42::account::publish --signers 0x42 --args 100u64

//# run 0x42::account::is_published --args @0x42

//# run 0x42::account::balance_of --args @0x42

//# run 0x42::account::deposit --args @0x42 50u64

//# run 0x42::account::balance_of --args @0x42

//# run 0x42::account::withdraw --args @0x42 30u64

//# run 0x42::account::balance_of --args @0x42

//# run 0x42::account::withdraw --args @0x42 1000u64

//# run 0x42::account::deposit --args @0x42 18446744073709551615u64

//# run 0x42::account::publish --signers 0x42 --args 7u64

//# run 0x42::account::remove --args @0x42

//# run 0x42::account::is_published --args @0x42
