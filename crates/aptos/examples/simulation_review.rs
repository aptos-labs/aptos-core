// Copyright (c) Aptos Foundation
// SPDX-License-Identifier: Apache-2.0

//! Offline post-processing example for a trusted REST simulation result.
//! cargo run -p aptos --example simulation_review -- request.json result.json max_octas
//! The request and single result must come from the application's own simulation flow.

use anyhow::{ensure, Context, Result};
use aptos_api_types::{UserTransaction, UserTransactionRequest};
use serde_json::{json, Value};
use std::{env, fs::File, io::Read};

const MAX_BYTES: usize = 4 * 1024 * 1024;

fn read_json<T: serde::de::DeserializeOwned>(path: &str) -> Result<T> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_BYTES, "JSON input too large");
    Ok(serde_json::from_slice(&bytes)?)
}

fn cost_limit(gas: u64, price: u64, limit: u128) -> (u128, bool) {
    let cost = u128::from(gas) * u128::from(price);
    (cost, cost <= limit)
}

fn review(
    mut expected: UserTransactionRequest,
    result: UserTransaction,
    max_octas: u128,
) -> Result<Value> {
    let mut observed = result.request.clone();
    // Simulation authenticators are not approval artifacts. Compare all
    // other typed request fields, including replay protection and payload.
    expected.signature = None;
    observed.signature = None;
    ensure!(
        expected == observed,
        "simulation result does not match the reviewed request"
    );

    let gas_used = result.info.gas_used.0;
    let gas_limit = observed.max_gas_amount.0;
    let gas_price = observed.gas_unit_price.0;
    let (maximum, within_limit) = cost_limit(gas_limit, gas_price, max_octas);
    let (observed_cost, _) = cost_limit(gas_used, gas_price, max_octas);

    Ok(json!({
        "version": 1,
        "request": observed,
        "vm_success": result.info.success,
        "vm_status": result.info.vm_status,
        "gas_used": gas_used.to_string(),
        "gas_unit_price_octas": gas_price.to_string(),
        "max_gas_amount": gas_limit.to_string(),
        "maximum_gas_cost_octas": maximum.to_string(),
        "observed_gas_cost_octas": observed_cost.to_string(),
        "caller_cost_limit_octas": max_octas.to_string(),
        "within_cost_limit": within_limit,
        "gas_used_within_maximum": gas_used <= gas_limit,
        "ledger_provenance": "not_verified",
        "authorization": "not_performed",
    }))
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    ensure!(args.len() == 3, "usage: simulation_review <request.json> <result.json> <max_octas>");
    let expected = read_json(&args[0]).context("invalid review request")?;
    let mut results: Vec<UserTransaction> = read_json(&args[1]).context("invalid simulation result")?;
    ensure!(results.len() == 1, "expected exactly one simulation result");
    let limit = args[2].parse::<u128>().context("invalid Octas limit")?;
    let report = review(expected, results.remove(0), limit)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_comparison_is_exact_and_inclusive() {
        assert_eq!(cost_limit(200, 3, 600), (600, true));
        assert_eq!(cost_limit(200, 3, 599), (600, false));
        assert_eq!(cost_limit(0, 3, 0), (0, true));
        let expected = u128::from(u64::MAX) * u128::from(u64::MAX);
        assert_eq!(cost_limit(u64::MAX, u64::MAX, expected), (expected, true));
        assert_eq!(cost_limit(u64::MAX, u64::MAX, expected - 1), (expected, false));
    }
}
