// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::common::types::{CliCommand, CliError, CliTypedResult, ProfileOptions};
use aptos_types::transaction::RawTransaction;
use async_trait::async_trait;
use clap::Parser;
use serde::Serialize;
use std::{
    io::Write,
    path::{Path, PathBuf},
};

/// Sign a BCS-encoded raw transaction offline using local keys in a profile.
///
/// The resulting BCS file is a SignedTransaction. This command does not submit
/// the transaction or check the profile against the account's on-chain key.
#[derive(Debug, Parser)]
pub struct SignTransaction {
    /// Path to a BCS-encoded RawTransaction
    #[clap(long)]
    raw_transaction: PathBuf,
    /// Output path for the signed BCS transaction; must not already exist
    #[clap(long)]
    output: PathBuf,
    /// Chain ID independently selected by the operator (never inferred from the raw file).
    #[clap(long)]
    expected_chain_id: u8,
    #[clap(flatten)]
    profile_options: ProfileOptions,
}

#[derive(Serialize)]
pub struct SignTransactionSummary {
    sender: String,
    chain_id: u8,
    transaction_hash: String,
    output: PathBuf,
}

#[async_trait]
impl CliCommand<SignTransactionSummary> for SignTransaction {
    fn command_name(&self) -> &'static str {
        "SignTransaction"
    }

    async fn execute(self) -> CliTypedResult<SignTransactionSummary> {
        let bytes = aptos_cli_common::read_from_file(&self.raw_transaction)?;
        let raw: RawTransaction =
            bcs::from_bytes(&bytes).map_err(|err| CliError::BCS("raw transaction", err))?;
        check_chain_id(&raw, self.expected_chain_id)?;
        let sender = raw.sender();
        let signed = self.profile_options.profile()?.sign_raw_transaction(raw)?;
        let bytes =
            bcs::to_bytes(&signed).map_err(|err| CliError::BCS("signed transaction", err))?;
        write_signed_output(&self.output, &bytes)?;
        Ok(SignTransactionSummary {
            sender: sender.to_string(),
            chain_id: self.expected_chain_id,
            transaction_hash: signed.committed_hash().to_string(),
            output: self.output,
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
