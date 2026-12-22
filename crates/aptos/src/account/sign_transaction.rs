// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::common::types::{CliCommand, CliError, CliTypedResult, ProfileOptions};
use aptos_types::transaction::RawTransaction;
use async_trait::async_trait;
use clap::Parser;
use serde::Serialize;
use std::{fs::OpenOptions, io::Write, path::PathBuf};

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
    #[clap(flatten)]
    profile_options: ProfileOptions,
}

#[derive(Serialize)]
pub struct SignTransactionSummary {
    sender: String,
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
        let sender = raw.sender();
        let signed = self.profile_options.profile()?.sign_raw_transaction(raw)?;
        let bytes =
            bcs::to_bytes(&signed).map_err(|err| CliError::BCS("signed transaction", err))?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.output)
            .map_err(|err| CliError::IO("signed transaction output".to_string(), err))?;
        file.write_all(&bytes)
            .map_err(|err| CliError::IO("signed transaction output".to_string(), err))?;
        Ok(SignTransactionSummary {
            sender: sender.to_string(),
            transaction_hash: signed.committed_hash().to_string(),
            output: self.output,
        })
    }
}
