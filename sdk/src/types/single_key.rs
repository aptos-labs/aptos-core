// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Keys of accounts that sign with a `SingleKey` authenticator.

use crate::{
    crypto::{
        ed25519, hash::CryptoHash, ml_dsa_44, secp256k1_ecdsa, slh_dsa_sha2_128s, PrivateKey,
        SigningKey,
    },
    types::transaction::authenticator::{
        AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey, SingleKeyAuthenticator,
    },
};
use anyhow::Result;
use serde::Serialize;

/// A private key that signs with a `SingleKey` authenticator.
#[derive(Debug)]
pub enum SingleKeyPrivateKey {
    Ed25519(ed25519::Ed25519PrivateKey),
    Secp256k1(secp256k1_ecdsa::PrivateKey),
    SlhDsaSha2_128s(slh_dsa_sha2_128s::PrivateKey),
    MlDsa44(ml_dsa_44::PrivateKey),
}

impl SingleKeyPrivateKey {
    pub fn public_key(&self) -> AnyPublicKey {
        match self {
            Self::Ed25519(key) => AnyPublicKey::ed25519(key.public_key()),
            Self::Secp256k1(key) => AnyPublicKey::secp256k1_ecdsa(key.public_key()),
            Self::SlhDsaSha2_128s(key) => AnyPublicKey::slh_dsa_sha2_128s(key.public_key()),
            Self::MlDsa44(key) => AnyPublicKey::ml_dsa_44(key.public_key()),
        }
    }

    pub fn sign<T: CryptoHash + Serialize>(&self, message: &T) -> Result<AnySignature> {
        Ok(match self {
            Self::Ed25519(key) => AnySignature::ed25519(key.sign(message)?),
            Self::Secp256k1(key) => AnySignature::secp256k1_ecdsa(key.sign(message)?),
            Self::SlhDsaSha2_128s(key) => AnySignature::slh_dsa_sha2_128s(key.sign(message)?),
            Self::MlDsa44(key) => AnySignature::ml_dsa_44(key.sign(message)?),
        })
    }
}

impl From<ed25519::Ed25519PrivateKey> for SingleKeyPrivateKey {
    fn from(key: ed25519::Ed25519PrivateKey) -> Self {
        Self::Ed25519(key)
    }
}

impl From<secp256k1_ecdsa::PrivateKey> for SingleKeyPrivateKey {
    fn from(key: secp256k1_ecdsa::PrivateKey) -> Self {
        Self::Secp256k1(key)
    }
}

impl From<slh_dsa_sha2_128s::PrivateKey> for SingleKeyPrivateKey {
    fn from(key: slh_dsa_sha2_128s::PrivateKey) -> Self {
        Self::SlhDsaSha2_128s(key)
    }
}

impl From<ml_dsa_44::PrivateKey> for SingleKeyPrivateKey {
    fn from(key: ml_dsa_44::PrivateKey) -> Self {
        Self::MlDsa44(key)
    }
}

/// Like [`AccountKey`](super::AccountKey), but for a key that signs with a
/// `SingleKey` authenticator.
#[derive(Debug)]
pub struct SingleKeyAccountKey {
    private_key: SingleKeyPrivateKey,
    public_key: AnyPublicKey,
    authentication_key: AuthenticationKey,
}

impl SingleKeyAccountKey {
    pub fn from_private_key(private_key: SingleKeyPrivateKey) -> Self {
        let public_key = private_key.public_key();
        let authentication_key = AuthenticationKey::any_key(public_key.clone());
        Self {
            private_key,
            public_key,
            authentication_key,
        }
    }

    pub fn private_key(&self) -> &SingleKeyPrivateKey {
        &self.private_key
    }

    pub fn public_key(&self) -> &AnyPublicKey {
        &self.public_key
    }

    pub fn authentication_key(&self) -> AuthenticationKey {
        self.authentication_key
    }

    /// Signs `message` and wraps the signature in a `SingleKey` authenticator.
    pub fn sign<T: CryptoHash + Serialize>(&self, message: &T) -> Result<AccountAuthenticator> {
        let signature = self.private_key.sign(message)?;
        Ok(AccountAuthenticator::single_key(
            SingleKeyAuthenticator::new(self.public_key.clone(), signature),
        ))
    }
}

impl<T: Into<SingleKeyPrivateKey>> From<T> for SingleKeyAccountKey {
    fn from(key: T) -> Self {
        Self::from_private_key(key.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        crypto::Uniform,
        transaction_builder::TransactionFactory,
        types::{chain_id::ChainId, transaction::SignedTransaction, LocalAccount},
    };
    use rand::rngs::OsRng;

    fn single_key_account<T: Into<SingleKeyPrivateKey>>(key: T) -> LocalAccount {
        let key = SingleKeyAccountKey::from(key);
        LocalAccount::new_single_key(key.authentication_key().account_address(), key, 0)
    }

    fn slh_dsa_account() -> LocalAccount {
        single_key_account(slh_dsa_sha2_128s::PrivateKey::generate(&mut OsRng))
    }

    fn ml_dsa_account() -> LocalAccount {
        single_key_account(ml_dsa_44::PrivateKey::generate(&mut OsRng))
    }

    fn signer_auth_keys(txn: &SignedTransaction) -> Vec<Option<AuthenticationKey>> {
        let signers = txn.authenticator_ref().all_signers();
        signers
            .iter()
            .map(|signer| signer.authentication_key())
            .collect()
    }

    #[test]
    fn single_key_accounts_sign_multi_agent_and_fee_payer() {
        let sender = slh_dsa_account();
        let secondary = LocalAccount::generate(&mut OsRng);
        let fee_payer = ml_dsa_account();
        let factory = TransactionFactory::new(ChainId::test());
        let builder = || factory.transfer(sender.address(), 1);

        let txn = sender.sign_multi_agent_with_transaction_builder(vec![&secondary], builder());
        txn.verify_signature().unwrap();
        assert_eq!(signer_auth_keys(&txn), vec![
            Some(sender.authentication_key()),
            Some(secondary.authentication_key()),
        ]);

        let txn =
            sender.sign_fee_payer_with_transaction_builder(vec![&secondary], &fee_payer, builder());
        txn.verify_signature().unwrap();
        assert_eq!(signer_auth_keys(&txn), vec![
            Some(sender.authentication_key()),
            Some(secondary.authentication_key()),
            Some(fee_payer.authentication_key()),
        ]);
    }

    #[test]
    fn single_key_accounts_sign_account_abstraction_transactions() {
        let sender = slh_dsa_account();
        let secondary = ml_dsa_account();
        let fee_payer = slh_dsa_account();
        let factory = TransactionFactory::new(ChainId::test());
        let builder = || factory.transfer(sender.address(), 1);

        let txn =
            sender.sign_aa_transaction_with_transaction_builder(vec![&secondary], None, builder());
        txn.verify_signature().unwrap();
        assert_eq!(signer_auth_keys(&txn), vec![
            Some(sender.authentication_key()),
            Some(secondary.authentication_key()),
        ]);

        let txn = sender.sign_aa_transaction_with_transaction_builder(
            vec![&secondary],
            Some(&fee_payer),
            builder(),
        );
        txn.verify_signature().unwrap();
        assert_eq!(signer_auth_keys(&txn), vec![
            Some(sender.authentication_key()),
            Some(secondary.authentication_key()),
            Some(fee_payer.authentication_key()),
        ]);
    }

    #[test]
    fn secp256k1_single_key_signs_transaction() {
        let account = single_key_account(secp256k1_ecdsa::PrivateKey::generate(&mut OsRng));
        let transaction = account.sign_with_transaction_builder(
            TransactionFactory::new(ChainId::test()).transfer(account.address(), 1),
        );
        transaction.verify_signature().unwrap();
        assert_eq!(signer_auth_keys(&transaction), vec![Some(
            account.authentication_key()
        )]);
    }
}
