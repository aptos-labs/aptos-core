// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::smoke_test_environment::SwarmBuilder;
use aptos_cached_packages::aptos_stdlib;
use aptos_crypto::{ml_dsa_44, slh_dsa_sha2_128s, SigningKey, Uniform};
use aptos_forge::Swarm;
use aptos_sdk::types::{AccountKey, LocalAccount, SingleKeyAccountKey};
use aptos_types::function_info::FunctionInfo;
use ethers::{
    core::rand::rngs::OsRng,
    signers::{LocalWallet, Signer},
    types::{Address, H256},
    utils::keccak256,
};
use move_core_types::account_address::AccountAddress;
use rand::thread_rng;
use serde::Serialize;
use std::sync::Arc;

#[derive(Serialize)]
struct SIWSAbstractPublicKey {
    base58_public_key: String,
    domain: String,
}

#[derive(Serialize)]
enum SIWSAbstractSignature {
    RawSignature { signature: Vec<u8> },
}

#[derive(Serialize)]
struct SIWEAbstractPublicKey {
    ethereum_address: Vec<u8>,
    domain: Vec<u8>,
}

#[derive(Serialize)]
enum SIWEAbstractSignature {
    #[allow(dead_code)]
    MessageV1 {
        issued_at: String,
        signature: Vec<u8>,
    },
    MessageV2 {
        scheme: String,
        issued_at: String,
        signature: Vec<u8>,
    },
}

fn bytes_to_base58(bytes: &[u8]) -> String {
    let base58_alphabet = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    let mut result = Vec::new();
    let mut num = Vec::from(bytes);

    // Handle special case of zero
    if num.is_empty() || num.iter().all(|&x| x == 0) {
        return "1".to_string();
    }

    // Convert to base 58
    while !num.is_empty() && !num.iter().all(|&x| x == 0) {
        let mut remainder = 0u16;
        let mut temp = Vec::new();

        // Perform division on the whole number
        for &digit in &num {
            let current = (remainder << 8) + digit as u16;
            remainder = current % 58;
            let quotient = current / 58;
            if !temp.is_empty() || quotient != 0 {
                temp.push(quotient as u8);
            }
        }

        result.push(base58_alphabet[remainder as usize]);
        num = temp;
    }

    // Add leading zeros
    for &byte in bytes {
        if byte != 0 {
            break;
        }
        result.push(b'1');
    }

    result.reverse();
    String::from_utf8(result).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn test_solana_derivable_account() {
    let swarm = SwarmBuilder::new_local(1).with_aptos().build().await;
    let mut info = swarm.aptos_public_info();
    let account = solana_derivable_account();

    // test some transaction
    let create_txn = account.sign_aa_transaction_with_transaction_builder(
        vec![],
        Some(&info.root_account()),
        info.transaction_factory()
            .payload(aptos_stdlib::aptos_account_create_account(
                AccountAddress::random(),
            )),
    );
    info.client()
        .submit_and_wait(&create_txn)
        .await
        .unwrap_or_else(|_| panic!("aa: {:?}", create_txn));
}

/// A Solana derivable account sends a transaction whose fee payer is a `SingleKey` account
/// with an ML-DSA-44 or an SLH-DSA-SHA2-128s key, so the SDK signs the fee payer's part of
/// the account abstraction transaction with that key.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn test_derivable_account_with_single_key_fee_payer() {
    let swarm = SwarmBuilder::new_local(1).with_aptos().build().await;
    let mut info = swarm.aptos_public_info();
    let fee_payer_keys: [(&str, SingleKeyAccountKey); 2] = [
        (
            "ml-dsa-44",
            ml_dsa_44::PrivateKey::generate(&mut thread_rng()).into(),
        ),
        (
            "slh-dsa-sha2-128s",
            slh_dsa_sha2_128s::PrivateKey::generate(&mut thread_rng()).into(),
        ),
    ];
    for (key_type, key) in fee_payer_keys {
        let address = key.authentication_key().account_address();
        let fee_payer = LocalAccount::new_single_key(address, key, 0);
        // SLH-DSA verification costs about 1 APT of gas.
        info.mint(address, 10_0000_0000).await.unwrap();
        let account = solana_derivable_account();
        let create_txn = account.sign_aa_transaction_with_transaction_builder(
            vec![],
            Some(&fee_payer),
            info.transaction_factory()
                .payload(aptos_stdlib::aptos_account_create_account(
                    AccountAddress::random(),
                )),
        );
        let txn = info
            .client()
            .submit_and_wait(&create_txn)
            .await
            .unwrap_or_else(|err| panic!("fee payer {key_type}: {err}"))
            .into_inner();
        assert!(txn.success(), "fee payer {key_type}: {txn:?}");
    }
}

/// A new Solana derivable account, whose transactions must call
/// `0x1::aptos_account::create_account`.
fn solana_derivable_account() -> LocalAccount {
    let function_info = FunctionInfo::new(
        AccountAddress::ONE,
        "solana_derivable_account".to_string(),
        "authenticate".to_string(),
    );

    let account_key = AccountKey::generate(&mut thread_rng());
    let base58_public_key = bytes_to_base58(&account_key.public_key().to_bytes());
    let domain = "aptos.com";
    let account_identity = bcs::to_bytes(&SIWSAbstractPublicKey {
        base58_public_key: base58_public_key.clone(),
        domain: domain.to_string(),
    })
    .unwrap();

    LocalAccount::new_domain_aa(
        function_info,
        account_identity,
        Arc::new(move |x: &[u8]| {
            let function_name = "0x1::aptos_account::create_account";
            let digest = format!("0x{}", hex::encode(x));
            let message = format!(
                "{} wants you to sign in with your Solana account:\n{}\n\nPlease confirm you explicitly initiated this request from {}. You are approving to execute transaction {} on Aptos blockchain (local).\n\nNonce: {}",
                domain,
                base58_public_key,
                domain,
                function_name,
                digest
            );
            let signature_bytes = account_key
                .private_key()
                .sign_arbitrary_message(&message.into_bytes())
                .to_bytes()
                .to_vec();
            let signature = SIWSAbstractSignature::RawSignature {
                signature: signature_bytes.to_vec(),
            };
            bcs::to_bytes(&signature).unwrap()
        }),
        0,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn test_ethereum_derivable_account() {
    let swarm = SwarmBuilder::new_local(1).with_aptos().build().await;
    let mut info = swarm.aptos_public_info();

    let function_info = FunctionInfo::new(
        AccountAddress::ONE,
        "ethereum_derivable_account".to_string(),
        "authenticate".to_string(),
    );

    // Your private key (example only — don't hardcode in real use!)
    let wallet = LocalWallet::new(&mut OsRng);
    let address: Address = wallet.address();
    let address_str = format!("0x{}", hex::encode(address.as_bytes()));

    let domain = "aptos.com";
    let account_identity = bcs::to_bytes(&SIWEAbstractPublicKey {
        ethereum_address: address_str.as_bytes().to_vec(),
        domain: domain.as_bytes().to_vec(),
    })
    .unwrap();

    let scheme = "https";

    let account = LocalAccount::new_domain_aa(
        function_info,
        account_identity,
        Arc::new({
            move |x: &[u8]| {
                let function_name = "0x1::aptos_account::create_account";
                let digest = format!("0x{}", hex::encode(x));
                let message_body = format!(
                    "{} wants you to sign in with your Ethereum account:\n{}\n\nPlease confirm you explicitly initiated this request from {}. You are approving to execute transaction {} on Aptos blockchain (local).\n\nURI: {}://{}\nVersion: 1\nChain ID: {}\nNonce: {}\nIssued At: {}",
                    domain,
                    address_str,
                    domain,
                    function_name,
                    scheme,
                    domain,
                    4,
                    digest,
                    "2025-01-01T00:00:00.000Z"
                );
                // Compute the prefix with message length
                let prefix = format!("\x19Ethereum Signed Message:\n{}", message_body.len());

                // Final message to hash or sign
                let full_message = format!("{}{}", prefix, message_body);
                let hash = keccak256(full_message.as_bytes());

                let signature = wallet.sign_hash(H256::from(hash)).unwrap();
                let sig_bytes = signature.to_vec();

                let signature = SIWEAbstractSignature::MessageV2 {
                    scheme: scheme.to_string(),
                    issued_at: "2025-01-01T00:00:00.000Z".to_string(),
                    signature: sig_bytes,
                };
                bcs::to_bytes(&signature).unwrap()
            }
        }),
        0,
    );

    // test some transaction
    let create_txn = account.sign_aa_transaction_with_transaction_builder(
        vec![],
        Some(&info.root_account()),
        info.transaction_factory()
            .payload(aptos_stdlib::aptos_account_create_account(
                AccountAddress::random(),
            )),
    );
    info.client()
        .submit_and_wait(&create_txn)
        .await
        .unwrap_or_else(|_| panic!("aa: {:?}", create_txn));
}
