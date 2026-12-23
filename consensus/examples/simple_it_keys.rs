// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

#[cfg(unix)]
fn main() -> anyhow::Result<()> {
    use aptos_consensus::simple_it::provision;
    use aptos_types::PeerId;
    use clap::Parser;
    use std::path::PathBuf;

    #[derive(Parser)]
    enum Command {
        /// Generate a single validator's keys and print its public roster line.
        Generate {
            #[arg(long)]
            root: PathBuf,
            #[arg(long)]
            author: PeerId,
            #[arg(long)]
            epoch: u64,
        },
        /// Check public registrations against the trusted roster and print the governance digest.
        Assemble {
            #[arg(long)]
            roster: PathBuf,
            #[arg(long)]
            output: PathBuf,
            #[arg(long)]
            epoch: u64,
            #[arg(long)]
            interval: u64,
            #[arg(required = true)]
            registrations: Vec<PathBuf>,
        },
    }
    match Command::parse() {
        Command::Generate {
            root,
            author,
            epoch,
        } => {
            let hash = provision::generate(&root, author, epoch)?;
            println!("{author} {}", hex::encode(hash.as_ref()));
        },
        Command::Assemble {
            roster,
            output,
            epoch,
            interval,
            registrations,
        } => {
            let digest = provision::assemble(&roster, &registrations, epoch, interval, &output)?;
            println!("{}", hex::encode(digest.as_ref()));
        },
    }
    Ok(())
}

#[cfg(not(unix))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("independent Simple-IT key generation requires Unix file permissions")
}
