// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Implementation of [`aptos_move_cli::AptosContext`] for the full Aptos CLI.
//!
//! This bridges `aptos-move-cli` commands (which use `aptos_cli_common::TransactionOptions`)
//! to the full Aptos CLI environment for network operations, local simulation,
//! gas profiling, benchmarking, and session-based execution.

use crate::common::types::TransactionOptionsExt;
use aptos_cli_common::{
    format_txn_status, get_account_with_state, CliError, CliTypedResult, ReplayProtectionType,
    TransactionOptions, TransactionSummary,
};
use aptos_move_debugger::aptos_debugger::AptosDebugger;
use aptos_sdk::transaction_builder::TransactionFactory;
use aptos_types::{
    account_config::AccountResource,
    chain_id::ChainId,
    transaction::{
        PersistedAuxiliaryInfo, SignedTransaction, TransactionPayload, TransactionStatus,
    },
};
use aptos_vm_types::output::VMOutput;
use async_trait::async_trait;
use move_core_types::vm_status::VMStatus;

/// Real implementation of [`aptos_move_cli::AptosContext`] for the full Aptos CLI.
///
/// Routes transactions to the appropriate backend: local simulation, benchmarking,
/// gas profiling, session-based execution, or remote chain submission.
pub struct RealAptosContext;

#[async_trait]
impl aptos_move_cli::AptosContext for RealAptosContext {
    async fn submit_transaction(
        &self,
        options: &TransactionOptions,
        payload: TransactionPayload,
    ) -> CliTypedResult<TransactionSummary> {
        // Validation
        if options.profile_gas && options.benchmark {
            return Err(CliError::UnexpectedError(
                "Cannot perform benchmarking and gas profiling at the same time.".to_string(),
            ));
        }
        if options.session.is_some() && options.profile_gas {
            return Err(CliError::UnexpectedError(
                "`--profile-gas` cannot be used with `--session` yet".to_string(),
            ));
        }
        if options.session.is_some() && options.benchmark {
            return Err(CliError::UnexpectedError(
                "`--benchmark` cannot be used with `--session` yet".to_string(),
            ));
        }

        // Route to the appropriate backend.
        if let Some(session_path) = &options.session {
            simulate_using_session(options, session_path, payload).await
        } else if options.profile_gas {
            println!();
            println!("Simulating transaction locally using the gas profiler...");
            let fold_unique_stack = options.fold_unique_stack;
            let skip_gas_profiler_consistency_check = options.skip_gas_profiler_consistency_check;
            simulate_using_debugger(
                options,
                payload,
                |debugger, version, txn, hash, aux_info| {
                    aptos_move_cli::local_simulation::profile_transaction_using_debugger(
                        debugger,
                        version,
                        txn,
                        hash,
                        aux_info,
                        fold_unique_stack,
                        skip_gas_profiler_consistency_check,
                    )
                },
            )
            .await
        } else if options.benchmark {
            println!();
            println!("Benchmarking transaction locally...");
            simulate_using_debugger(
                options,
                payload,
                |debugger, version, txn, hash, aux_info| {
                    aptos_move_cli::local_simulation::benchmark_transaction_using_debugger(
                        debugger, version, txn, hash, aux_info,
                    )
                },
            )
            .await
        } else if options.local {
            println!();
            println!("Simulating transaction locally...");
            simulate_using_debugger(
                options,
                payload,
                |debugger, version, txn, hash, aux_info| {
                    aptos_move_cli::local_simulation::run_transaction_using_debugger(
                        debugger, version, txn, hash, aux_info,
                    )
                },
            )
            .await
        } else {
            submit_to_chain(options, payload).await
        }
    }

    async fn view(
        &self,
        options: &TransactionOptions,
        request: aptos_rest_client::aptos_api_types::ViewFunction,
    ) -> CliTypedResult<Vec<serde_json::Value>> {
        match &options.session {
            Some(session_path) => {
                let mut sess = aptos_transaction_simulation_session::Session::load(session_path)?;
                let output = sess.execute_view_function(
                    request.module,
                    request.function,
                    request.ty_args,
                    request.args,
                    options.profile_gas,
                    options.skip_gas_profiler_consistency_check,
                )?;
                Ok(output)
            },
            None => {
                let client = options.rest_client()?;
                Ok(client
                    .view_bcs_with_json_response(&request, None)
                    .await
                    .map_err(|err| CliError::ApiError(err.to_string()))?
                    .into_inner())
            },
        }
    }
}

// ── Local simulation using AptosDebugger ──

async fn simulate_using_debugger<F>(
    options: &TransactionOptions,
    payload: TransactionPayload,
    execute: F,
) -> CliTypedResult<TransactionSummary>
where
    F: FnOnce(
        &AptosDebugger,
        u64,
        SignedTransaction,
        aptos_crypto::HashValue,
        PersistedAuxiliaryInfo,
    ) -> CliTypedResult<(VMStatus, VMOutput)>,
{
    let resolved = options.resolve_account()?;
    let signer = resolved.signing_plan()?;
    signer.require_local_signers()?;
    let sender_address = resolved.address();
    let client = resolved.rest_client(&options.rest_options)?;

    const DEFAULT_GAS_UNIT_PRICE: u64 = 100;
    const DEFAULT_MAX_GAS: u64 = 2_000_000;

    let gas_unit_price = options
        .gas_options
        .gas_unit_price
        .unwrap_or(DEFAULT_GAS_UNIT_PRICE);
    let (account, state) = get_account_with_state(&client, sender_address).await?;
    signer.check_on_chain_authentication_key(account.authentication_key)?;
    let version = state.version;
    let chain_id = ChainId::new(state.chain_id);
    let sequence_number = account.sequence_number;

    let balance = client
        .view_apt_account_balance_at_version(sender_address, version)
        .await
        .map_err(|err| CliError::ApiError(err.to_string()))?
        .into_inner();

    let max_gas = options.gas_options.max_gas.unwrap_or_else(|| {
        if gas_unit_price == 0 {
            DEFAULT_MAX_GAS
        } else {
            std::cmp::min(balance / gas_unit_price, DEFAULT_MAX_GAS)
        }
    });

    let transaction_factory = TransactionFactory::new(chain_id)
        .with_gas_unit_price(gas_unit_price)
        .with_max_gas_amount(max_gas)
        .with_transaction_expiration_time(options.gas_options.expiration_secs);
    let mut builder = transaction_factory
        .payload(payload)
        .sender(sender_address)
        .sequence_number(sequence_number)
        .auth_key(Some(signer.authentication_key()));
    if options.replay_protection_type == ReplayProtectionType::Nonce {
        builder = builder.upgrade_payload_with_rng(&mut rand::thread_rng(), true, true);
    }
    let transaction = signer.sign_raw_transaction(builder.build())?;
    let hash = transaction.committed_hash();

    let debugger = AptosDebugger::rest_client(client)?;
    let next_version = version + 1;
    let (vm_status, vm_output) = execute(
        &debugger,
        next_version,
        transaction,
        hash,
        PersistedAuxiliaryInfo::V1 {
            transaction_index: 0,
        },
    )?;

    let success = match vm_output.status() {
        TransactionStatus::Keep(exec_status) => Some(exec_status.is_success()),
        TransactionStatus::Discard(_) | TransactionStatus::Retry => None,
    };

    Ok(TransactionSummary {
        transaction_hash: hash.into(),
        gas_used: Some(vm_output.gas_used()),
        gas_unit_price: Some(gas_unit_price),
        pending: None,
        sender: Some(sender_address),
        sequence_number: None,
        replay_protector: None,
        success,
        timestamp_us: None,
        version: Some(version),
        vm_status: Some(format_txn_status(vm_output.status(), &vm_status)),
        deployed_object_address: None,
        events: None,
        changes: None,
    })
}

// ── Session-based local simulation ──

async fn simulate_using_session(
    options: &TransactionOptions,
    session_path: &std::path::Path,
    payload: TransactionPayload,
) -> CliTypedResult<TransactionSummary> {
    use aptos_transaction_simulation::SimulationStateStore;
    use aptos_transaction_simulation_session::Session;

    let mut sess = Session::load(session_path)?;
    let state_store = sess.state_store();

    const DEFAULT_GAS_UNIT_PRICE: u64 = 100;
    const DEFAULT_MAX_GAS: u64 = 2_000_000;

    let resolved = options.resolve_account()?;
    let signer = resolved.signing_plan()?;
    signer.require_local_signers()?;
    let sender_address = resolved.address();

    let account = state_store.get_resource::<AccountResource>(sender_address)?;
    let seq_num = account.as_ref().map(|a| a.sequence_number).unwrap_or(0);
    if let Some(account) = &account {
        // A present resource must agree with the explicitly described scheme.
        let auth = aptos_types::transaction::authenticator::AuthenticationKey::try_from(
            account.authentication_key(),
        )?;
        signer.check_on_chain_authentication_key(auth)?;
    }

    let gas_unit_price = options
        .gas_options
        .gas_unit_price
        .unwrap_or(DEFAULT_GAS_UNIT_PRICE);
    let balance = state_store.get_apt_balance(sender_address)?;
    let max_gas = options.gas_options.max_gas.unwrap_or_else(|| {
        if gas_unit_price == 0 {
            DEFAULT_MAX_GAS
        } else {
            std::cmp::min(balance / gas_unit_price, DEFAULT_MAX_GAS)
        }
    });

    let transaction_factory = TransactionFactory::new(state_store.get_chain_id()?)
        .with_gas_unit_price(gas_unit_price)
        .with_max_gas_amount(max_gas)
        .with_transaction_expiration_time(options.gas_options.expiration_secs);
    let mut builder = transaction_factory
        .payload(payload)
        .sender(sender_address)
        .sequence_number(seq_num)
        .auth_key(Some(signer.authentication_key()));
    if options.replay_protection_type == ReplayProtectionType::Nonce {
        builder = builder.upgrade_payload_with_rng(&mut rand::thread_rng(), true, true);
    }
    let transaction = signer.sign_raw_transaction(builder.build())?;
    let hash = transaction.committed_hash();
    let replay_protector = transaction.replay_protector();

    let (vm_status, txn_output) = sess.execute_transaction(transaction, false, false)?;

    let success = match txn_output.status() {
        TransactionStatus::Keep(exec_status) => Some(exec_status.is_success()),
        TransactionStatus::Discard(_) | TransactionStatus::Retry => None,
    };

    Ok(TransactionSummary {
        transaction_hash: hash.into(),
        gas_used: Some(txn_output.gas_used()),
        gas_unit_price: Some(gas_unit_price),
        pending: None,
        sender: Some(sender_address),
        sequence_number: replay_protector.get_sequence_number(),
        replay_protector: Some(replay_protector),
        success,
        timestamp_us: None,
        version: None,
        vm_status: Some(format_txn_status(txn_output.status(), &vm_status)),
        deployed_object_address: None,
        events: None,
        changes: None,
    })
}

// ── Remote chain submission ──

async fn submit_to_chain(
    options: &TransactionOptions,
    payload: TransactionPayload,
) -> CliTypedResult<TransactionSummary> {
    Ok(TransactionSummary::from(
        options.submit_transaction(payload).await?,
    ))
}
