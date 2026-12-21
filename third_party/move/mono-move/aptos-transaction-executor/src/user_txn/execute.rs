// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The user-transaction execution flow: one session hosting the pre-execution
//! checks, the prologue, the payload, and the epilogue.

use super::{
    entry_func::call_entry_function,
    keyless::validate_keyless_authenticators,
    metadata::TxnMetadata,
    pre_execution_checks::PreExecutionChecker,
    script::run_script,
    validation::{run_epilogue, run_metered_prologue, run_prologue, ValidationSigners},
};
use crate::{
    errors::{call_result, DiscardReason, ExecutionStage, ExecutionStatus, MoveExecutionFailure},
    executor::AptosTransactionExecutor,
    natives::extensions_with,
    outcome::TxnOutcome,
    providers::{read_config, read_creation_time_usecs},
};
use aptos_types::{
    fee_statement::FeeStatement,
    on_chain_config::ApprovedExecutionHashes,
    state_store::state_storage_usage::StateStorageUsage,
    transaction::{
        AuxiliaryInfo, EntryFunction, Script, SignedTransaction, TransactionExecutableRef,
    },
};
use mono_move_core::{
    intern_type_tag, native::NativeExtensions, storage::resource_provider::ResourceProviderError,
    types::InternedTypeList, GasMeter, Interner, InterruptListener, INTERRUPT_INTERVAL_GAS_UNITS,
};
use mono_move_loader::{Loader, LoadingPolicy, LoweringPolicy};
use mono_move_natives::TransactionContextExtension;
use mono_move_runtime::{FinishMode, InterpreterContext};
use move_core_types::language_storage::TypeTag;

impl<'guard> AptosTransactionExecutor<'guard> {
    /// Executes one user transaction, returning its side effects unmaterialized (see [`TxnOutcome`]).
    /// `aux_info` carries the transaction's index in its block, which seeds
    /// `monotonically_increasing_number`.
    //
    // TODO(completeness): add logging. Should warn on unexpected errors/discards.
    pub fn execute_user_transaction(
        &self,
        txn: &SignedTransaction,
        aux_info: &AuxiliaryInfo,
    ) -> TxnOutcome {
        let guard = self.guard;
        let txn_data = TxnMetadata::new(txn, aux_info);

        // ========================== Session setup ===========================
        // One session hosts the whole transaction: pre-execution checks,
        // prologue, payload, epilogue.
        // TODO(completeness): make the loading policy configurable.
        let loader = Loader::new_with_policy(
            guard,
            self.module_provider,
            LoadingPolicy::Lazy(LoweringPolicy::Lazy),
            self.natives,
        );

        let extensions = transaction_extensions(&txn_data, self.usage);

        // TODO(metering): charge the transaction's base cost: intrinsic gas
        // plus the keyless, SLH-DSA, and decryption surcharges.
        let mut interp = InterpreterContext::new(
            loader,
            // TODO(metering): MonoMove gas units are uncalibrated; budgeting
            // 1:1 against the transaction's gas units is a placeholder.
            GasMeter::new(txn_data.max_gas_amount).with_interrupt_listener(InterruptListener::new(
                self.interrupts,
                INTERRUPT_INTERVAL_GAS_UNITS,
            )),
            self.data_provider,
            self.natives,
        )
        .with_extensions(extensions);

        // ========================== Session run =============================
        // A session that commits is finished, which publishes its effects. Any
        // other session is discarded, which keeps only its reads: Block-STM
        // validates a discarded parallel transaction against them. Both park
        // the worker's stack and heap for reuse.
        match self.run_session(&mut interp, txn, &txn_data) {
            Ok((status, fee_statement)) => match interp.finish(FinishMode::AfterFeePass) {
                Ok(effects) => TxnOutcome::Executed {
                    status,
                    fee_statement,
                    effects,
                },
                Err(e) => TxnOutcome::Panic(e),
            },
            Err(DiscardReason::Interrupted) => {
                interp.discard();
                TxnOutcome::Interrupted
            },
            Err(
                reason @ (DiscardReason::InvalidSignature
                | DiscardReason::KeylessValidationFailure(_)
                | DiscardReason::Unsupported(_)
                | DiscardReason::Deprecated(_)
                | DiscardReason::EmptyPayload
                | DiscardReason::PreExecutionCheck(_)
                | DiscardReason::InvalidTypeArgument(_)
                | DiscardReason::Failure { .. }
                | DiscardReason::InvariantViolation(_)),
            ) => TxnOutcome::Discarded {
                reason,
                effects: Some(interp.discard()),
            },
        }
    }

    /// Runs the pre-execution checks, the prologue, the payload, and the
    /// epilogue in one session. Slots the session creates are stamped with
    /// the chain's time before the transaction.
    ///
    /// Returns the transaction's status and fee on any path that commits, and a
    /// discard reason on any path that does not. The caller closes the session.
    fn run_session(
        &self,
        interp: &mut InterpreterContext<'guard>,
        txn: &SignedTransaction,
        txn_data: &TxnMetadata,
    ) -> Result<(ExecutionStatus, FeeStatement), DiscardReason> {
        let guard = self.guard;
        let max_gas = txn_data.max_gas_amount;
        let creation_time_usecs =
            read_creation_time_usecs(interp, guard, self.symbols).map_err(|e| match e {
                ResourceProviderError::Interrupted => DiscardReason::Interrupted,
                ResourceProviderError::InvariantViolation(_)
                | ResourceProviderError::VMInternal(_) => DiscardReason::InvariantViolation(
                    format!("the chain's time is unreadable: {e}"),
                ),
            })?;

        // ======================== Pre-execution checks ========================
        // Reject what this executor cannot execute, before any Move code runs.
        //
        // A keyless authenticator is proved here, in Rust: the Move prologue
        // only ever sees the auth key it resolves to. The reads are unmetered,
        // like V1's.
        interp.unmetered(|interp| {
            validate_keyless_authenticators(txn, self.env, interp, guard, self.symbols)
        })?;
        let gas_params = self.env.gas_params().as_ref().map_err(|e| {
            DiscardReason::InvariantViolation(format!("the gas schedule is unavailable: {e}"))
        })?;
        // Only a script can be one governance has approved. The read is
        // unmetered, like V1's config reads.
        let approved_gov_scripts = if txn_data.script_hash.is_empty() {
            None
        } else {
            interp
                .unmetered(|interp| {
                    read_config::<ApprovedExecutionHashes>(
                        interp,
                        guard,
                        self.symbols.approved_execution_hashes,
                    )
                })
                .map_err(|e| match e {
                    ResourceProviderError::Interrupted => DiscardReason::Interrupted,
                    ResourceProviderError::InvariantViolation(_)
                    | ResourceProviderError::VMInternal(_) => DiscardReason::InvariantViolation(
                        format!("the approved script hashes are unreadable: {e}"),
                    ),
                })?
        };
        PreExecutionChecker::new(
            gas_params,
            self.env.gas_feature_version(),
            approved_gov_scripts.as_ref(),
            txn_data,
        )
        .run_checks()
        .map_err(DiscardReason::PreExecutionCheck)?;

        // TODO(completeness): multisig payloads. Refused for now, since the
        // inner executable must run as the multisig account, not the sender.
        if txn.multisig_address().is_some() {
            return Err(DiscardReason::Unsupported("multisig payloads"));
        }
        let executable = match txn.payload().executable_ref() {
            Ok(TransactionExecutableRef::EntryFunction(entry)) => Executable::EntryFunction(entry),
            Ok(TransactionExecutableRef::Script(script)) => Executable::Script(script),
            Ok(TransactionExecutableRef::Encrypted) => Executable::Encrypted,
            // Only a multisig transaction may leave the executable out.
            Ok(TransactionExecutableRef::Empty) => return Err(DiscardReason::EmptyPayload),
            Err(_) => return Err(DiscardReason::Deprecated("module-bundle payload")),
        };
        // TODO(security): these type arguments are user supplied, so interning
        // them can pollute the global caches. Needs a bound.
        let interned_ty_args = executable
            .ty_args()
            .iter()
            .map(|tag| intern_type_tag(tag, guard))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| DiscardReason::InvalidTypeArgument(format!("{e:#}")))?;
        let ty_args = guard.type_list_of(&interned_ty_args);

        let signers = ValidationSigners::new(txn_data);

        // ============================ Prologue ==============================
        // Validate the transaction (auth key, sequence number or nonce, fee coverage etc.)
        run_prologue(interp, self.symbols, &signers, txn_data)
            .map_err(|failure| stage_failure(ExecutionStage::Prologue, failure))?;

        // ======================== Metered prologue ==========================
        // State setup that costs real gas (today: creating the sender's
        // account on its first transaction). Runs after the fee payer is
        // validated and before the checkpoint, so it is paid for and survives
        // a failed payload. A failure here discards, as in AptosVM: the
        // epilogue needs the account to bump the sequence number.
        //
        // TODO(correctness): right now the metered prologue only does account
        // creation, so the transaction is discarded when there is an error.
        //
        // When additional checks or setup get added, we should make it so that
        // 1. Account creation is the first thing done in the metered prologue
        // 2. The transaction is discard only if account creation fails (as we
        //    don't have a sequence number to increment)
        // 3. Other errors, after account creation, should result in gas being
        //    charged and the transaction being committed.
        self.run_metered(interp, |interp| {
            run_metered_prologue(interp, self.symbols, &signers, txn_data)
        })
        .map_err(|failure| stage_failure(ExecutionStage::MeteredPrologue, failure))?;

        // ===================== Prologue storage fees ========================
        // The prologue's writes commit whether or not the payload succeeds,
        // so they are priced here, before the checkpoint. A failure discards
        // the transaction.
        self.process_storage_fees(interp, creation_time_usecs)
            .map_err(|failure| stage_failure(ExecutionStage::MeteredPrologue, failure))?;

        // A failed payload rolls back to here, so the effects of both prologue
        // halves (e.g. nonce insertion, the created account) survive, with
        // the sizes and metadata computed above.
        checkpoint(interp)?;

        // ========================== User payload ============================
        // An unmetered payload leaves the balance untouched, making the
        // epilogue charge nothing.
        //
        // The storage fee pass then runs over all writes, the prologue's
        // included, since the payload may have changed them. If it fails, the
        // payload failed.
        let payload_result = self
            .run_metered(interp, |interp| {
                self.execute_payload(interp, txn_data, &executable, ty_args)
            })
            .and_then(|()| self.process_storage_fees(interp, creation_time_usecs));
        let gas_remaining = interp.gas_balance();
        let gas_used = max_gas.saturating_sub(gas_remaining);

        // TODO(metering): charge gas for events.

        // A failed payload keeps only the prologue's effects; the epilogue below
        // still charges the fee.
        let payload_succeeded = payload_result.is_ok();
        let execution_status = match payload_result {
            Ok(()) => ExecutionStatus::Success,
            // Nothing of an interrupted transaction is kept, so there is no
            // point in rolling back or running the epilogue.
            Err(failure) if failure.is_interrupted() => return Err(DiscardReason::Interrupted),
            Err(failure) => {
                rollback(interp, 1)?;
                ExecutionStatus::Failure {
                    stage: ExecutionStage::Payload,
                    failure,
                }
            },
        };

        // ============================ Epilogue ==============================
        // Transaction cleanup -- charge gas, bump sequence number etc.
        //
        // TODO(correctness): remove the redundant account creation logic in the
        // epilogue once the metered prologue ensures its existence.
        let fee_statement = placeholder_fee_statement(gas_used);
        let epilogue = |interp: &mut InterpreterContext<'guard>| {
            run_epilogue(
                interp,
                self.symbols,
                &signers,
                txn_data,
                fee_statement,
                gas_remaining,
            )
        };
        let execution_status = match epilogue(interp) {
            Ok(()) => execution_status,
            // A retry might finish before it polls again, so it must not run.
            Err(failure) if failure.is_interrupted() => return Err(DiscardReason::Interrupted),
            // Payload failed + epilogue failed => no choice but to discard.
            // This should not happen unless there is a bug in the executor.
            Err(failure) if !payload_succeeded => {
                return Err(stage_failure(
                    ExecutionStage::EpilogueAfterRollback,
                    failure,
                ))
            },
            // Payload succeeded + epilogue failed => rollback payload effects and
            // retry. The transaction still commits, charging the fee; which
            // epilogue failures are legitimate is decided when the status is
            // converted.
            //
            // TODO(correctness): audit this against the legacy VM, which may
            // discard here instead.
            Err(failure) => {
                rollback(interp, 1)?;
                epilogue(interp)
                    .map_err(|failure| stage_failure(ExecutionStage::EpilogueRetry, failure))?;
                ExecutionStatus::Failure {
                    stage: ExecutionStage::Epilogue,
                    failure,
                }
            },
        };

        // TODO(completeness): resolve a pending `code::request_publish` into
        // module writes, as AptosVM does when finishing the session.
        Ok((execution_status, fee_statement))
    }

    fn execute_payload(
        &self,
        interp: &mut InterpreterContext<'guard>,
        txn_data: &TxnMetadata,
        executable: &Executable<'_>,
        ty_args: InternedTypeList,
    ) -> Result<(), MoveExecutionFailure> {
        // TODO(completeness): multi-agent transactions are untested.
        let status = match executable {
            Executable::EntryFunction(entry) => call_entry_function(
                self.guard,
                interp,
                &entry.module().address,
                entry.module().name(),
                entry.function(),
                ty_args,
                &txn_data.sender,
                &txn_data.secondary_signers,
                entry.args(),
            )?,
            Executable::Script(script) => run_script(
                self.guard,
                interp,
                self.env.chain_id(),
                script.code(),
                ty_args,
                &txn_data.sender,
                &txn_data.secondary_signers,
                script.args(),
            )?,
            // Decryption failed upstream: nothing runs, the fee is still charged.
            Executable::Encrypted => return Err(MoveExecutionFailure::UndecryptedPayload),
        };

        call_result(status)
    }

    /// Runs the storage fee pass at the executor's prices.
    fn process_storage_fees(
        &self,
        interp: &mut InterpreterContext<'guard>,
        creation_time_usecs: u64,
    ) -> Result<(), MoveExecutionFailure> {
        interp
            .process_storage_fees(&self.storage_prices, creation_time_usecs)
            .map_err(MoveExecutionFailure::RuntimeError)
    }

    /// Runs `f` metered against the transaction's budget, or unmetered if the
    /// executor was built `without_metering`.
    fn run_metered<R>(
        &self,
        interp: &mut InterpreterContext<'guard>,
        f: impl FnOnce(&mut InterpreterContext<'guard>) -> R,
    ) -> R {
        if self.unmetered {
            interp.unmetered(f)
        } else {
            f(interp)
        }
    }
}

/// Discards the transaction after `stage` failed, or reports the interrupt that
/// stopped it. Every stage that runs Move code reports its failure through
/// this.
fn stage_failure(stage: ExecutionStage, failure: MoveExecutionFailure) -> DiscardReason {
    if failure.is_interrupted() {
        DiscardReason::Interrupted
    } else {
        DiscardReason::Failure { stage, failure }
    }
}

/// The payloads this executor runs.
enum Executable<'a> {
    EntryFunction(&'a EntryFunction),
    Script(&'a Script),
    /// An encrypted payload that was not decrypted, so there is nothing to run.
    Encrypted,
}

impl Executable<'_> {
    fn ty_args(&self) -> &[TypeTag] {
        match self {
            Executable::EntryFunction(entry) => entry.ty_args(),
            Executable::Script(script) => script.ty_args(),
            Executable::Encrypted => &[],
        }
    }
}

/// The native extensions a user transaction runs with.
fn transaction_extensions(txn_data: &TxnMetadata, usage: StateStorageUsage) -> NativeExtensions {
    extensions_with(
        TransactionContextExtension::new(
            txn_data.txn_hash,
            txn_data.script_hash.clone(),
            txn_data.chain_id,
            txn_data.session_counter,
            Some(txn_data.as_user_transaction_context()),
        ),
        usage,
    )
}

/// The fee statement for a transaction that consumed `gas_used` units.
//
// TODO(metering): IO gas, storage fees, and refunds are all zero until they
// are charged; `gas_used` is in uncalibrated MonoMove units.
fn placeholder_fee_statement(gas_used: u64) -> FeeStatement {
    FeeStatement::builder()
        .total_charge_gas_units(gas_used)
        .execution_gas_units(gas_used)
        .io_gas_units(0)
        .storage_fee_octas(0)
        .storage_fee_refund_octas(0)
        .build()
}

fn checkpoint(interp: &mut InterpreterContext<'_>) -> Result<(), DiscardReason> {
    interp
        .checkpoint()
        .map_err(|e| DiscardReason::InvariantViolation(format!("checkpoint failed: {e}")))
}

fn rollback(interp: &mut InterpreterContext<'_>, n: usize) -> Result<(), DiscardReason> {
    interp
        .rollback(n)
        .map_err(|e| DiscardReason::InvariantViolation(format!("rollback failed: {e}")))
}
