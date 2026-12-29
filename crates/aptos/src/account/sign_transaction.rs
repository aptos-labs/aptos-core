// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::common::types::{CliCommand, CliError, CliTypedResult, ProfileOptions};
use aptos_crypto::HashValue;
use aptos_types::transaction::{
    RawTransaction, ReplayProtector, TransactionExecutableRef, TransactionPayload,
    UserTxnLimitsRequest,
};
use async_trait::async_trait;
use clap::Parser;
use serde::Serialize;
use std::{
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

/// Inspect or sign a BCS RawTransaction offline. Never submits a transaction.
/// Review the exact raw-file SHA3-256 digest before using non-interactive signing.
#[derive(Debug, Parser)]
pub struct SignTransaction {
    /// Path to a BCS-encoded RawTransaction.
    #[clap(long)]
    raw_transaction: PathBuf,
    /// Output path for the signed BCS transaction; must not already exist.
    #[clap(
        long,
        required_unless_present = "inspect_only",
        conflicts_with = "inspect_only"
    )]
    output: Option<PathBuf>,
    /// Only show the transaction. Does not load a signing profile or create a file.
    #[clap(long)]
    inspect_only: bool,
    /// Sign non-interactively only if the file matches this independently approved
    /// full SHA3-256 digest (64 hex characters, as returned by --inspect-only).
    #[clap(long, conflicts_with = "inspect_only")]
    approve_raw_hash: Option<HashValue>,
    /// Chain ID independently selected by the operator (never inferred from the raw file).
    #[clap(long)]
    expected_chain_id: u8,
    #[clap(flatten)]
    profile_options: ProfileOptions,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum SignTransactionResult {
    Inspection(TransactionPreview),
    Signed {
        sender: String,
        chain_id: u8,
        transaction_hash: String,
        output: PathBuf,
    },
}

#[derive(Serialize)]
pub struct TransactionPreview {
    raw_bcs_sha3_256: String,
    sender: String,
    chain_id: u8,
    replay_protector: ReplayProtector,
    max_gas_amount: u64,
    gas_unit_price_octas: u64,
    max_gas_fee_octas: String,
    expiration_timestamp_secs: u64,
    multisig_account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    txn_limits_request: Option<UserTxnLimitsRequest>,
    payload: PayloadPreview,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PayloadPreview {
    EntryFunction {
        function: String,
        type_arguments: Vec<String>,
        // Argument types depend on the chain's module ABI. Do not guess offline.
        arguments_bcs_hex: Vec<String>,
    },
    Script {
        bytecode_sha3_256: String,
        bytecode_length: usize,
        type_arguments: Vec<String>,
        // Unlike an entry function, script args carry a type tag in BCS.
        typed_arguments_bcs_hex: Vec<String>,
    },
    Opaque {
        reason: &'static str,
    },
}

impl TransactionPreview {
    fn new(raw: &RawTransaction, digest: HashValue) -> CliTypedResult<Self> {
        let config = raw.extra_config();
        let multisig_account = config.multisig_address().map(|a| a.to_standard_string());
        // Do not mistake an on-chain proposal lookup for an empty/no-op transaction.
        // An encrypted envelope is also opaque offline, even if carrying a claimed plaintext.
        let payload = if matches!(raw.payload_ref(), TransactionPayload::EncryptedPayload(_)) {
            PayloadPreview::Opaque {
                reason: "Encrypted transaction cannot be verified offline",
            }
        } else {
            match raw.executable_ref() {
                Ok(TransactionExecutableRef::EntryFunction(entry)) => {
                    PayloadPreview::EntryFunction {
                        function: format!("{}::{}", entry.module(), entry.function()),
                        type_arguments: entry
                            .ty_args()
                            .iter()
                            .map(|ty| ty.to_canonical_string())
                            .collect(),
                        arguments_bcs_hex: entry.args().iter().map(hex::encode).collect(),
                    }
                },
                Ok(TransactionExecutableRef::Script(script)) => PayloadPreview::Script {
                    bytecode_sha3_256: HashValue::sha3_256_of(script.code()).to_hex(),
                    bytecode_length: script.code().len(),
                    type_arguments: script
                        .ty_args()
                        .iter()
                        .map(|ty| ty.to_canonical_string())
                        .collect(),
                    typed_arguments_bcs_hex: script
                        .args()
                        .iter()
                        .map(|arg| {
                            bcs::to_bytes(arg)
                                .map(hex::encode)
                                .map_err(|err| CliError::BCS("script argument", err))
                        })
                        .collect::<CliTypedResult<_>>()?,
                },
                Ok(TransactionExecutableRef::Empty) if multisig_account.is_some() => {
                    PayloadPreview::Opaque {
                        reason: "Stored multisig proposal content is not available offline",
                    }
                },
                Ok(TransactionExecutableRef::Empty) => PayloadPreview::Opaque {
                    reason: "No embedded executable to review",
                },
                Ok(TransactionExecutableRef::Encrypted) => PayloadPreview::Opaque {
                    reason: "Encrypted executable cannot be verified offline",
                },
                Err(_) => PayloadPreview::Opaque {
                    reason: "Unsupported transaction payload",
                },
            }
        };
        Ok(Self {
            raw_bcs_sha3_256: digest.to_hex(),
            sender: raw.sender().to_standard_string(),
            chain_id: raw.chain_id().id(),
            replay_protector: raw.replay_protector(),
            max_gas_amount: raw.max_gas_amount(),
            gas_unit_price_octas: raw.gas_unit_price(),
            max_gas_fee_octas: (u128::from(raw.max_gas_amount())
                * u128::from(raw.gas_unit_price()))
            .to_string(),
            expiration_timestamp_secs: raw.expiration_timestamp_secs(),
            multisig_account,
            txn_limits_request: config.txn_limits_request().cloned(),
            payload,
        })
    }
}

#[async_trait]
impl CliCommand<SignTransactionResult> for SignTransaction {
    fn command_name(&self) -> &'static str {
        "SignTransaction"
    }

    async fn execute(self) -> CliTypedResult<SignTransactionResult> {
        // Hash, decode, display and sign the *same* input. Never reopen it after review.
        let bytes = aptos_cli_common::read_from_file(&self.raw_transaction)?;
        let digest = HashValue::sha3_256_of(&bytes);
        let raw: RawTransaction =
            bcs::from_bytes(&bytes).map_err(|err| CliError::BCS("raw transaction", err))?;
        check_chain_id(&raw, self.expected_chain_id)?;
        let preview = TransactionPreview::new(&raw, digest)?;
        if self.inspect_only {
            return Ok(SignTransactionResult::Inspection(preview));
        }

        let output = self.output.ok_or_else(|| {
            CliError::CommandArgumentError("--output is required for signing".into())
        })?;
        let display = serde_json::to_string_pretty(&preview)
            .map_err(|err| CliError::UnexpectedError(err.to_string()))?;
        eprintln!("{display}");
        if let PayloadPreview::Opaque { reason } = preview.payload {
            return Err(CliError::CommandArgumentError(format!(
                "Refusing offline signature: {reason}"
            )));
        }
        match self.approve_raw_hash {
            Some(approved) if approved != digest => {
                return Err(CliError::CommandArgumentError(
                    "Raw BCS digest differs from --approve-raw-hash; nothing was signed".into(),
                ))
            },
            Some(_) => {},
            None => {
                if !(io::stdin().is_terminal() && io::stderr().is_terminal()) {
                    return Err(CliError::CommandArgumentError("Non-interactive signing needs the reviewed digest from --inspect-only in --approve-raw-hash".into()));
                }
                eprint!("Sign this transaction? [yes/NO] ");
                io::stderr()
                    .flush()
                    .map_err(|e| CliError::IO("confirmation".into(), e))?;
                if !aptos_cli_common::read_line("confirmation")?
                    .trim()
                    .eq_ignore_ascii_case("yes")
                {
                    return Err(CliError::AbortedError);
                }
            },
        }
        let signed = self.profile_options.profile()?.sign_raw_transaction(raw)?;
        let bytes =
            bcs::to_bytes(&signed).map_err(|err| CliError::BCS("signed transaction", err))?;
        write_signed_output(&output, &bytes)?;
        Ok(SignTransactionResult::Signed {
            sender: preview.sender,
            chain_id: self.expected_chain_id,
            transaction_hash: signed.committed_hash().to_hex_literal(),
            output,
        })
    }
}

fn check_chain_id(raw: &RawTransaction, expected: u8) -> CliTypedResult<()> {
    if raw.chain_id().id() != expected {
        return Err(CliError::CommandArgumentError(format!(
            "Raw transaction chain ID {} does not match expected chain ID {}",
            raw.chain_id().id(),
            expected
        )));
    }
    Ok(())
}

fn write_signed_output(path: &Path, bytes: &[u8]) -> CliTypedResult<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let io_error = |err| CliError::IO("signed transaction output".to_string(), err);
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(io_error)?;
    file.write_all(bytes).map_err(io_error)?;
    file.as_file().sync_all().map_err(io_error)?;
    file.persist_noclobber(path)
        .map_err(|err| io_error(err.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_types::{account_address::AccountAddress, chain_id::ChainId, transaction::Script};

    #[test]
    fn offline_chain_id_must_match_before_signing() {
        let raw = RawTransaction::new_script(
            AccountAddress::ONE,
            0,
            Script::new(vec![], vec![], vec![]),
            1000,
            100,
            1000,
            ChainId::new(2),
        );
        assert!(check_chain_id(&raw, 1).is_err());
        assert!(check_chain_id(&raw, 2).is_ok());
    }

    #[test]
    fn output_is_complete_and_does_not_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("signed.bcs");
        write_signed_output(&path, b"first").unwrap();
        assert!(write_signed_output(&path, b"second").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
    }
}
