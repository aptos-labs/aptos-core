// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright © Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//# init --addresses enums=0x42

//# publish

/// Enums on the MoveVM: each kind of variant constructed and matched by
/// value, a match through `&mut` that updates a variant's field in place, a
/// default arm, and explicit discriminant values.
pub mod enums {
    pub enum Action {
        Idle,
        Transfer(u64),
        Split { left: u64, right: u64 },
    }

    #[repr(u8)]
    pub enum Tag {
        Low = 4,
        High = 9,
    }

    pub fn total(action: Action) -> u64 {
        match action {
            Action::Idle => 0,
            Action::Transfer(amount) => amount,
            Action::Split { left, right } => left + right,
        }
    }

    pub fn transferred(action: Action) -> u64 {
        match action {
            Action::Transfer(amount) => amount,
            _ => 0,
        }
    }

    pub fn bump(action: &mut Action) {
        match action {
            Action::Transfer(amount) => *amount = *amount + 1,
            Action::Split { left, right } => {
                *left = *left + 1;
                *right = *right + 1;
            }
            Action::Idle => {}
        }
    }

    pub fn weight(tag: Tag) -> u64 {
        match tag {
            Tag::Low => 1,
            Tag::High => 2,
        }
    }

    pub fn idle_total() -> u64 {
        total(Action::Idle)
    }

    pub fn transfer_total(amount: u64) -> u64 {
        total(Action::Transfer(amount))
    }

    pub fn split_total(left: u64, right: u64) -> u64 {
        total(Action::Split { left, right })
    }

    pub fn transferred_split(left: u64, right: u64) -> u64 {
        transferred(Action::Split { left, right })
    }

    pub fn transferred_transfer(amount: u64) -> u64 {
        transferred(Action::Transfer(amount))
    }

    pub fn bumped_transfer(amount: u64) -> u64 {
        let mut action = Action::Transfer(amount);
        bump(&mut action);
        total(action)
    }

    pub fn bumped_split(left: u64, right: u64) -> u64 {
        let mut action = Action::Split { left, right };
        bump(&mut action);
        total(action)
    }

    pub fn bumped_idle() -> u64 {
        let mut action = Action::Idle;
        bump(&mut action);
        total(action)
    }

    pub fn low_weight() -> u64 {
        weight(Tag::Low)
    }

    pub fn high_weight() -> u64 {
        weight(Tag::High)
    }
}

//# run 0x42::enums::idle_total

//# run 0x42::enums::transfer_total --args 9u64

//# run 0x42::enums::split_total --args 4u64 5u64

//# run 0x42::enums::transferred_transfer --args 7u64

//# run 0x42::enums::transferred_split --args 4u64 5u64

//# run 0x42::enums::bumped_transfer --args 9u64

//# run 0x42::enums::bumped_split --args 4u64 5u64

//# run 0x42::enums::bumped_idle

//# run 0x42::enums::low_weight

//# run 0x42::enums::high_weight
