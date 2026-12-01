// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{db_debugger::common::DbDir, state_kv_db};
use aptos_storage_interface::Result;
use aptos_types::{
    state_store::{state_key::StateKey, state_value::StateValue},
    transaction::Version,
};
use clap::Parser;
use move_core_types::{account_address::AccountAddress, language_storage::StructTag};
use owo_colors::OwoColorize;
use std::str::FromStr;

#[derive(Parser)]
#[clap(about = "Print state value by given key and version.")]
pub struct Cmd {
    #[clap(flatten)]
    db_dir: DbDir,

    #[clap(long)]
    key_hex: Option<String>,

    #[clap(long)]
    address: String,

    #[clap(long)]
    struct_tag: String,

    #[clap(long)]
    version: Version,
}

impl Cmd {
    pub fn run(self) -> Result<()> {
        /*
        let key_vec = hex::decode(&self.key_hex).unwrap();
        let key: StateKey = bcs::from_bytes(&key_vec)?;
        println!(
            "{}",
            format!(
                "* Get state value for key {:?} at version {}. \n",
                key, self.version,
            )
            .yellow()
        );*/

        let address = AccountAddress::from_hex_literal(&self.address).unwrap();
        let struct_tag = StructTag::from_str(&self.struct_tag)?;
        let key = StateKey::resource(&address, &struct_tag)?;

        let ledger_db = self.db_dir.open_ledger_db()?;
        let hot_state_kv_db = self.db_dir.open_hot_state_kv_db()?;
        let state_kv_db = self.db_dir.open_state_kv_db()?;
        let latest_version = ledger_db
            .metadata_db()
            .get_synced_version()?
            .expect("DB is empty.");
        println!("latest version: {latest_version}");
        // Reads past the ledger tip fail since they can't check write sets.
        let version = if self.version == Version::MAX {
            latest_version
        } else if self.version > latest_version {
            println!(
                "{}",
                format!(
                    "Version {} is beyond the ledger tip. Rerun with `--version {latest_version}`.",
                    self.version
                )
                .red()
            );
            return Ok(());
        } else {
            self.version
        };

        let mut start_version = version;
        let mut count = 0;
        while count < 10 {
            match state_kv_db::get_latest_state_value(
                &ledger_db,
                &hot_state_kv_db,
                &state_kv_db,
                &key,
                start_version,
                |_, _| Ok(()),
            )? {
                None => {
                    if count == 0 {
                        println!("{}", "Value not found.".to_string().yellow());
                    }
                    break;
                },
                Some((version, value)) => {
                    Self::print_value(version, value);
                    count += 1;
                    if version == 0 {
                        break;
                    }
                    start_version = version - 1;
                },
            }
        }

        Ok(())
    }

    pub fn print_value(version: u64, value: StateValue) {
        println!("{}", "Value found:".to_string().yellow());
        println!("   version: {version}");
        if value.bytes().len() > 1024 {
            println!("     value: {} bytes", value.bytes().len())
        } else {
            println!("     value: {:?}", value.bytes())
        }
        println!("  metadata: {:?}", value.into_metadata());
    }
}
