// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Converts the transaction's output into both the storage format (`TransactionOutput`)
//! and the legacy `VMStatus`.

mod group_view;
mod txn_output;
mod vm_status;

pub use group_view::GroupView;
pub use txn_output::TransactionOutputWithoutGroups;
pub(crate) use txn_output::{
    discarded_output, empty_success_output, executed_output, group_writes,
};
pub(crate) use vm_status::{discard_to_vm_status, executed_vm_status};
