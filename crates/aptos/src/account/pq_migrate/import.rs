// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Finds the post-quantum account of an Ed25519 key, for `aptos init`.

use crate::{
    account::key_rotation::{account_authentication_key, lookup_address},
    common::{init::account_is_on_chain, types::CliTypedResult},
};
use aptos_cli_common::{AccountPrivateKey, HybridPrivateKey};
use aptos_crypto::PrivateKey;
use aptos_rest_client::Client;
use aptos_types::{account_address::AccountAddress, transaction::authenticator::AuthenticationKey};

/// The keys of the post-quantum account of the Ed25519 key `key`, and the account's address,
/// if `key` is the Ed25519 key of a post-quantum account: an account that `aptos account
/// pq-migrate` or Petra migrated, or one that Petra created. Only looks at `account` if it is
/// given.
///
/// Without `account`, looks at the account that a lookup by the Ed25519 key finds, and if that
/// is not on chain, at the address of the post-quantum account's authentication key, where
/// Petra creates post-quantum accounts.
pub(crate) async fn migrated_account_key(
    client: &Client,
    key: &AccountPrivateKey,
    account: Option<AccountAddress>,
) -> CliTypedResult<Option<(HybridPrivateKey, AccountAddress)>> {
    let ed25519_key = match key {
        AccountPrivateKey::Ed25519(key) => key,
        AccountPrivateKey::SlhDsaSha2_128s(_) | AccountPrivateKey::MlDsa44(_) => return Ok(None),
    };
    let ed25519_auth_key = AuthenticationKey::ed25519(&ed25519_key.public_key());
    let address = match account {
        Some(address) => address,
        None => lookup_address(client, ed25519_auth_key.account_address(), false).await?,
    };
    let auth_key = account_authentication_key(client, address).await?;
    let looks_further = account.is_none() && !account_is_on_chain(client, address).await?;
    // Deriving the SLH-DSA-SHA2-128s key takes a while, so only where it can find an account.
    if auth_key == ed25519_auth_key && !looks_further {
        return Ok(None);
    }
    let hybrid_key = HybridPrivateKey::derive(ed25519_key)?;
    let hybrid_auth_key = hybrid_key.public_key().authentication_key();
    let migrated_address = if auth_key == hybrid_auth_key {
        Some(address)
    } else if looks_further {
        created_account(client, hybrid_auth_key).await?
    } else {
        None
    };
    Ok(migrated_address.map(|address| {
        eprintln!(
            "Account {} is a post-quantum account of this Ed25519 key, so the profile also \
             gets the account's `multi_key` authentication and the SLH-DSA-SHA2-128s key \
             derived from the Ed25519 key",
            address
        );
        (hybrid_key, address)
    }))
}

/// The account at the address of `auth_key`, if it is on chain and still has `auth_key`.
async fn created_account(
    client: &Client,
    auth_key: AuthenticationKey,
) -> CliTypedResult<Option<AccountAddress>> {
    let address = auth_key.account_address();
    if !account_is_on_chain(client, address).await? {
        return Ok(None);
    }
    let current_auth_key = account_authentication_key(client, address).await?;
    Ok((current_auth_key == auth_key).then_some(address))
}
