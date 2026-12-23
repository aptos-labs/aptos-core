//! Live devnet check: can an ML-DSA-44 (FIPS 204) account transact?
//!
//! Ignored by default; it talks to a real network. Run with:
//!   cargo test -p aptos-types --test devnet_ml_dsa_44 -- --ignored --nocapture

use aptos_crypto::{ml_dsa_44, SigningKey, Uniform};
use aptos_types::{
    chain_id::ChainId,
    transaction::{
        authenticator::{
            AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey,
            SingleKeyAuthenticator, TransactionAuthenticator,
        },
        EntryFunction, RawTransaction, SignedTransaction,
    },
};
use move_core_types::{
    account_address::AccountAddress, identifier::Identifier, language_storage::ModuleId,
};
use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ML_DSA_44_SIGNATURE_FLAG: u64 = 133;

fn api() -> String {
    std::env::var("DEVNET_API").unwrap_or_else(|_| "https://api.devnet.aptoslabs.com/v1".into())
}
fn faucet() -> String {
    std::env::var("DEVNET_FAUCET").unwrap_or_else(|_| "https://faucet.devnet.aptoslabs.com".into())
}

async fn get_json(c: &reqwest::Client, url: &str) -> anyhow::Result<Value> {
    let r = c.get(url).send().await?;
    let status = r.status();
    let body = r.text().await?;
    if !status.is_success() {
        anyhow::bail!("GET {url} -> {status}: {body}");
    }
    Ok(serde_json::from_str(&body)?)
}

/// Mirrors `features::contains` in move-stdlib.
fn feature_enabled(features_hex: &str, flag: u64) -> bool {
    let bytes = hex::decode(features_hex.trim_start_matches("0x")).unwrap_or_default();
    let byte_index = (flag / 8) as usize;
    let mask = 1u8 << (flag % 8);
    byte_index < bytes.len() && (bytes[byte_index] & mask) != 0
}

#[tokio::test]
#[ignore]
async fn ml_dsa_44_account_works_on_devnet() -> anyhow::Result<()> {
    let c = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;

    // 1. Who are we talking to?
    let info = get_json(&c, &api()).await?;
    let chain_id = info["chain_id"].as_u64().expect("chain_id") as u8;
    println!(
        "network: chain_id={chain_id} ledger_version={} git={}",
        info["ledger_version"].as_str().unwrap_or("?"),
        info["git_hash"].as_str().unwrap_or("?")
    );

    // 2. Is ML-DSA-44 even enabled on chain? Without the flag the VM rejects the authenticator.
    let feats = get_json(
        &c,
        &format!("{}/accounts/0x1/resource/0x1::features::Features", api()),
    )
    .await?;
    let bits = feats["data"]["features"].as_str().unwrap_or("");
    let enabled = feature_enabled(bits, ML_DSA_44_SIGNATURE_FLAG);
    println!("ML_DSA_44_SIGNATURE (flag {ML_DSA_44_SIGNATURE_FLAG}) enabled on chain: {enabled}");
    assert!(
        enabled,
        "ML_DSA_44_SIGNATURE is NOT enabled on this network; an ML-DSA-44 account cannot transact \
         here yet. Feature bits: {bits}"
    );

    // 3. An ML-DSA-44 account: keypair -> AnyPublicKey -> auth key -> address.
    let sk = ml_dsa_44::PrivateKey::generate(&mut rand::rngs::OsRng);
    let pk: ml_dsa_44::PublicKey = (&sk).into();
    let any_pk = AnyPublicKey::ml_dsa_44(pk.clone());
    let address = AuthenticationKey::any_key(any_pk.clone()).account_address();
    println!("ML-DSA-44 account address: {}", address.to_hex_literal());

    // 4. Fund it. This is also what creates the account on chain.
    let fund = c
        .post(format!(
            "{}/mint?amount=100000000&address={}",
            faucet(),
            address.to_hex_literal()
        ))
        .header("Content-Length", "0")
        .body(Vec::<u8>::new())
        .send()
        .await?;
    println!("faucet: {}", fund.status());
    anyhow::ensure!(
        fund.status().is_success(),
        "faucet failed: {}",
        fund.text().await?
    );

    // Wait for the funding to land.
    let mut seq = None;
    for _ in 0..30 {
        if let Ok(acct) = get_json(&c, &format!("{}/accounts/{}", api(), address.to_hex_literal())).await
        {
            seq = acct["sequence_number"]
                .as_str()
                .and_then(|s| s.parse::<u64>().ok());
            if seq.is_some() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let sequence_number = seq.expect("account should exist after funding");
    println!("account funded, sequence_number={sequence_number}");

    // 5. Build and ML-DSA-44-sign a real transaction.
    let expiration = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 600;
    let raw = RawTransaction::new_entry_function(
        address,
        sequence_number,
        EntryFunction::new(
            ModuleId::new(
                AccountAddress::ONE,
                Identifier::new("aptos_account").unwrap(),
            ),
            Identifier::new("transfer").unwrap(),
            vec![],
            vec![
                bcs::to_bytes(&AccountAddress::ONE).unwrap(),
                bcs::to_bytes(&1_000u64).unwrap(),
            ],
        ),
        200_000,
        100,
        expiration,
        ChainId::new(chain_id),
    );
    let sig = sk.sign(&raw).expect("ML-DSA-44 signing");
    let signed = SignedTransaction::new_signed_transaction(
        raw,
        TransactionAuthenticator::single_sender(AccountAuthenticator::single_key(
            SingleKeyAuthenticator::new(any_pk, AnySignature::ml_dsa_44(sig)),
        )),
    );
    signed
        .verify_signature()
        .expect("signature must verify locally before we submit");
    println!(
        "signed txn: {} bytes, hash {}",
        bcs::to_bytes(&signed)?.len(),
        signed.committed_hash().to_hex_literal()
    );

    // 6. Submit as BCS.
    let resp = c
        .post(format!("{}/transactions", api()))
        .header("Content-Type", "application/x.aptos.signed_transaction+bcs")
        .body(bcs::to_bytes(&signed)?)
        .send()
        .await?;
    let status = resp.status();
    let body = resp.text().await?;
    anyhow::ensure!(status.is_success(), "submit failed ({status}): {body}");
    let submitted: Value = serde_json::from_str(&body)?;
    let hash = submitted["hash"].as_str().expect("hash").to_string();
    println!("submitted: {hash}");

    // 7. Wait for commit and check it succeeded.
    for _ in 0..40 {
        let tx = get_json(&c, &format!("{}/transactions/by_hash/{}", api(), hash)).await;
        if let Ok(tx) = tx {
            if tx["type"].as_str() == Some("user_transaction") {
                let success = tx["success"].as_bool().unwrap_or(false);
                println!(
                    "committed: success={success} vm_status={:?} gas_used={:?}",
                    tx["vm_status"].as_str(),
                    tx["gas_used"].as_str()
                );
                assert!(success, "ML-DSA-44 transaction failed: {}", tx["vm_status"]);
                println!("OK: ML-DSA-44 account transacted successfully on chain_id {chain_id}");
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    anyhow::bail!("transaction {hash} did not commit in time")
}
