// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Common utilities shared by all system transactions.

use crate::{
    calls::call_system_function_unmetered,
    errors::{call_result, invariant_violation, ExecutionStatus, MoveExecutionFailure},
    executor::AptosTransactionExecutor,
    natives::extensions_with,
    outcome::TxnOutcome,
    providers::read_creation_time_usecs,
};
use aptos_types::{
    block_metadata::BlockMetadata,
    block_metadata_ext::BlockMetadataExt,
    fee_statement::FeeStatement,
    transaction::{BlockEpiloguePayload, SessionId},
};
use mono_move_core::{
    interner::InternedIdentifier, types::EMPTY_TYPE_LIST, FrameworkSymbols, GasMeter,
    VMInternalError,
};
use mono_move_loader::{Loader, LoadingPolicy, LoweringPolicy};
use mono_move_natives::TransactionContextExtension;
use mono_move_runtime::{CallBuilder, FinishMode, InterpreterContext};
use move_core_types::account_address::AccountAddress;

/// The VM's signer (`0x0`), which every `0x1::block` call runs as.
pub(super) const VM_SIGNER: AccountAddress = AccountAddress::ZERO;

/// A system transaction's session identity: what seeds its transaction
/// context in place of user-transaction metadata.
pub(super) struct SystemTxnMetadata {
    pub txn_hash: [u8; 32],
    pub session_counter: u8,
}

impl SystemTxnMetadata {
    /// The session identity of a block-metadata transaction.
    pub fn for_block_metadata(block_metadata: &BlockMetadata) -> Self {
        Self::from_session_id(SessionId::block_meta(block_metadata))
    }

    /// The session identity of an extended block-metadata transaction.
    pub fn for_block_metadata_ext(block_metadata_ext: &BlockMetadataExt) -> Self {
        Self::from_session_id(SessionId::block_meta_ext(block_metadata_ext))
    }

    /// The session identity of a block-epilogue transaction.
    pub fn for_block_epilogue(block_epilogue: &BlockEpiloguePayload) -> Self {
        let block_id = match block_epilogue {
            BlockEpiloguePayload::V0 { block_id, .. }
            | BlockEpiloguePayload::V1 { block_id, .. }
            | BlockEpiloguePayload::V2 { block_id, .. } => *block_id,
        };
        Self::from_session_id(SessionId::block_epilogue(block_id))
    }

    fn from_session_id(session_id: SessionId) -> Self {
        Self {
            txn_hash: session_id.txn_hash(),
            session_counter: session_id.session_counter(),
        }
    }
}

impl<'a> AptosTransactionExecutor<'a> {
    /// A session for one system transaction, which runs everything unmetered,
    /// and the chain's time before the transaction.
    pub(super) fn system_session(
        &self,
        txn_data: &SystemTxnMetadata,
    ) -> Result<(InterpreterContext<'a>, u64), VMInternalError> {
        // TODO(cleanup): make the loading policy configurable.
        let loader = Loader::new_with_policy(
            self.guard,
            self.module_provider,
            LoadingPolicy::Lazy(LoweringPolicy::Lazy),
            self.natives,
        );
        // A system transaction has no user transaction context and no script,
        // like the legacy VM's system sessions.
        let txn_context = TransactionContextExtension::new(
            txn_data.txn_hash,
            vec![],
            self.env.chain_id().id(),
            txn_data.session_counter,
            None,
        );
        // TODO(perf): give system sessions a smaller heap; block metadata
        // does not need the default size.
        //
        // Note: the zero-budget gas meter here acts as a tripwire: system code
        // is supposed to run through `call_system_function_unmetered`, which
        // grants free execution, and in case it is not and anything accidentally
        // gets metered, it fails on the first charge.
        let mut interp =
            InterpreterContext::new(loader, GasMeter::new(0), self.data_provider, self.natives)
                .with_extensions(extensions_with(txn_context, self.usage));
        match read_creation_time_usecs(&mut interp, self.guard, self.symbols) {
            Ok(creation_time_usecs) => Ok((interp, creation_time_usecs)),
            Err(e) => {
                // Closing the session is what returns the worker's stack and
                // heap. The read's failure is the one reported.
                let _ = discard_system_session(interp);
                Err(invariant_violation(format!(
                    "the chain's time is unreadable: {e}"
                )))
            },
        }
    }
}

/// The outcome of a completed system transaction: fee-free and successful.
pub(super) fn system_txn_outcome(
    interp: InterpreterContext<'_>,
    creation_time_usecs: u64,
) -> TxnOutcome {
    match interp.finish(FinishMode::NoFeePass {
        creation_time_usecs,
    }) {
        Ok(effects) => TxnOutcome::Executed {
            status: ExecutionStatus::Success,
            fee_statement: FeeStatement::zero(),
            effects,
        },
        Err(e) => TxnOutcome::Panic(e),
    }
}

/// Closes a system session whose effects are not published. The block either
/// aborts or absorbs the failure, so the effects are dropped; finishing is what
/// returns the worker's stack and heap.
///
/// Closing can still fail on its own — evacuation runs here — so the caller
/// decides what a second failure means.
pub(super) fn discard_system_session(
    interp: InterpreterContext<'_>,
) -> Result<(), VMInternalError> {
    // The effects are dropped, so the creation time does not matter.
    interp
        .finish(FinishMode::NoFeePass {
            creation_time_usecs: 0,
        })
        .map(drop)
}

/// Calls `0x1::block::<function>` as the VM, with `place` filling the call
/// args after the VM signer.
pub(super) fn call_block_function<'a>(
    interp: &mut InterpreterContext<'a>,
    symbols: &FrameworkSymbols,
    function: InternedIdentifier,
    place: impl FnOnce(&mut CallBuilder<'_, '_>) -> Result<(), VMInternalError>,
) -> Result<(), MoveExecutionFailure> {
    let status = call_system_function_unmetered(
        interp,
        symbols.block,
        function,
        EMPTY_TYPE_LIST,
        &[VM_SIGNER],
        place,
    )
    .map_err(MoveExecutionFailure::RuntimeError)?;
    call_result(status)
}
