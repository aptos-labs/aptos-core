// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use anyhow::{bail, Context, Result};
use aptos_config::network_id::NetworkId;
use aptos_types::{chain_id::ChainId, network_address::NetworkAddress};
use clap::Parser;
use serde::{Deserialize, Serialize};
use std::str::FromStr;

#[derive(Clone, Debug, Deserialize, Parser, Serialize)]
pub struct NodeAddressArgs {
    /// `NetworkAddress` of remote server interface
    #[clap(long, value_parser = validate_address)]
    pub address: NetworkAddress,
    /// `ChainId` of remote server
    #[clap(long)]
    pub chain_id: ChainId,
}

#[derive(Clone, Debug, Deserialize, Parser, Serialize)]
pub struct HandshakeArgs {
    /// `NetworkId` of remote server interface
    #[clap(long, default_value_t = NetworkId::Public)]
    #[serde(default)]
    pub network_id: NetworkId,
    /// Optional number of seconds to timeout attempting to connect to endpoint
    #[clap(long, default_value_t = 5)]
    #[serde(default = "HandshakeArgs::default_timeout_seconds")]
    pub timeout_seconds: u64,
    /// Skip handshake for network checking
    #[clap(long)]
    #[serde(default)]
    pub no_handshake: bool,
    /// Optional encoded post-quantum ML-KEM public key of the remote endpoint (`pq-pub-...`)
    /// to test a hybrid `pqIK` handshake.
    #[clap(long)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_public_key: Option<String>,
}

impl HandshakeArgs {
    fn default_timeout_seconds() -> u64 {
        5
    }
}

impl Default for HandshakeArgs {
    fn default() -> Self {
        Self {
            network_id: NetworkId::default(),
            timeout_seconds: Self::default_timeout_seconds(),
            no_handshake: bool::default(),
            pq_public_key: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Parser, Serialize)]
pub struct CheckEndpointArgs {
    #[clap(flatten)]
    pub node_address_args: NodeAddressArgs,

    #[clap(flatten)]
    pub handshake_args: HandshakeArgs,
}

pub fn validate_address(address: &str) -> Result<NetworkAddress> {
    let address = NetworkAddress::from_str(address)
        .with_context(|| format!("Invalid address: {}", address))?;
    if !address.is_aptosnet_addr() {
        bail!("Address must have IP / DNS, TCP, noise key, and handshake")
    }
    Ok(address)
}
