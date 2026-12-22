// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Locally held keys for an account using a MultiKey authenticator.

use super::SingleKeyPrivateKey;
use crate::{
    crypto::hash::CryptoHash,
    types::transaction::authenticator::{
        AccountAuthenticator, AuthenticationKey, MultiKey, MultiKeyAuthenticator,
    },
};
use anyhow::{ensure, Result};
use serde::Serialize;

/// A MultiKey account for which every signing key is held locally.
///
/// The key order is part of the authentication key and is preserved when signing.
#[derive(Debug)]
pub struct MultiKeyAccountKey {
    private_keys: Vec<SingleKeyPrivateKey>,
    public_keys: MultiKey,
}

impl MultiKeyAccountKey {
    pub fn new(private_keys: Vec<SingleKeyPrivateKey>, threshold: u8) -> Result<Self> {
        ensure!(
            private_keys.len() == threshold as usize,
            "only accounts with all keys held locally are supported"
        );
        let keys: Vec<_> = private_keys
            .iter()
            .map(SingleKeyPrivateKey::public_key)
            .collect();
        for (index, key) in keys.iter().enumerate() {
            ensure!(
                !keys[..index].contains(key),
                "duplicate MultiKey public key"
            );
        }
        let public_keys = MultiKey::new(keys, threshold)?;
        Ok(Self {
            private_keys,
            public_keys,
        })
    }

    pub fn authentication_key(&self) -> AuthenticationKey {
        AuthenticationKey::multi_key(self.public_keys.clone())
    }

    pub fn sign<T: CryptoHash + Serialize>(&self, message: &T) -> Result<AccountAuthenticator> {
        let signatures = self
            .private_keys
            .iter()
            .enumerate()
            .map(|(index, key)| Ok((index as u8, key.sign(message)?)))
            .collect::<Result<Vec<_>>>()?;
        Ok(AccountAuthenticator::multi_key(MultiKeyAuthenticator::new(
            self.public_keys.clone(),
            signatures,
        )?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        crypto::{ed25519::Ed25519PrivateKey, slh_dsa_sha2_128s, Uniform},
        transaction_builder::TransactionFactory,
        types::{chain_id::ChainId, LocalAccount},
    };
    use rand::rngs::OsRng;

    #[test]
    fn hybrid_account_signs_transactions_and_preserves_key_order() {
        let ed = Ed25519PrivateKey::generate(&mut OsRng);
        let pq = slh_dsa_sha2_128s::PrivateKey::generate(&mut OsRng);
        let key = MultiKeyAccountKey::new(vec![ed.into(), pq.into()], 2).unwrap();
        let auth_key = key.authentication_key();
        // A rotated account keeps its original address, which differs from the new auth key.
        let address = crate::types::account_address::AccountAddress::ONE;
        let account = LocalAccount::new_multi_key(address, key, 0);
        let factory = TransactionFactory::new(ChainId::test());

        let txn = account.sign_with_transaction_builder(factory.transfer(account.address(), 1));
        txn.verify_signature().unwrap();
        assert_eq!(txn.sender(), address);
        assert_eq!(
            txn.authenticator_ref().sender().authentication_key(),
            Some(auth_key)
        );

        let secondary = LocalAccount::generate(&mut OsRng);
        let txn = account.sign_multi_agent_with_transaction_builder(
            vec![&secondary],
            factory.transfer(account.address(), 1),
        );
        txn.verify_signature().unwrap();
        assert_eq!(
            txn.authenticator_ref().sender().authentication_key(),
            Some(auth_key)
        );

        let txn = secondary.sign_fee_payer_with_transaction_builder(
            vec![],
            &account,
            factory.transfer(secondary.address(), 1),
        );
        txn.verify_signature().unwrap();
        assert_eq!(
            txn.authenticator_ref().all_signers()[1].authentication_key(),
            Some(auth_key)
        );
    }

    #[test]
    fn rejects_missing_keys_and_zero_threshold() {
        assert!(MultiKeyAccountKey::new(vec![], 0).is_err());
        let ed = Ed25519PrivateKey::generate(&mut OsRng);
        assert!(MultiKeyAccountKey::new(vec![ed.into()], 2).is_err());
    }
}
