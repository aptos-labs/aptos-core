// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    AccountPrivateKey, AccountPublicKey, CliError, CliTypedResult, ProfileAuthentication,
    ProfileConfig, ProfileSignerSource,
};
use aptos_crypto::{
    multi_ed25519::{MultiEd25519PublicKey, MultiEd25519Signature},
    SigningKey,
};
use aptos_types::transaction::{
    authenticator::{
        AccountAuthenticator, AnyPublicKey, AnySignature, MultiKey, MultiKeyAuthenticator,
        SingleKeyAuthenticator,
    },
    RawTransaction, SignedTransaction,
};

fn failure(message: impl ToString) -> CliError {
    CliError::CommandArgumentError(message.to_string())
}

fn any_public_key(key: &AccountPublicKey) -> AnyPublicKey {
    match key {
        AccountPublicKey::Ed25519(key) => AnyPublicKey::ed25519(key.clone()),
        AccountPublicKey::SlhDsaSha2_128s(key) => AnyPublicKey::slh_dsa_sha2_128s(key.clone()),
        AccountPublicKey::MlDsa44(key) => AnyPublicKey::ml_dsa_44(key.clone()),
    }
}

fn sign_any(key: &AccountPrivateKey, raw: &RawTransaction) -> CliTypedResult<AnySignature> {
    match key {
        AccountPrivateKey::Ed25519(key) => {
            Ok(AnySignature::ed25519(key.sign(raw).map_err(failure)?))
        },
        AccountPrivateKey::SlhDsaSha2_128s(key) => Ok(AnySignature::slh_dsa_sha2_128s(
            key.sign(raw).map_err(failure)?,
        )),
        AccountPrivateKey::MlDsa44(key) => {
            Ok(AnySignature::ml_dsa_44(key.sign(raw).map_err(failure)?))
        },
    }
}

impl ProfileConfig {
    /// Sign an offline raw transaction with locally held keys in this profile.
    /// This does not check the account's on-chain authentication key.
    pub fn sign_raw_transaction(&self, raw: RawTransaction) -> CliTypedResult<SignedTransaction> {
        self.validate()?;
        let auth = self
            .resolved_authentication()?
            .ok_or_else(|| failure("profile has no authentication key"))?;
        let expected_sender = match self.account {
            Some(address) => address,
            None => auth.authentication_key()?.account_address(),
        };
        if raw.sender() != expected_sender {
            return Err(failure("transaction sender does not match profile account"));
        }
        let mut keys: Vec<(u8, &AccountPrivateKey)> = if self.authentication.is_none() {
            self.private_key
                .as_ref()
                .map(|key| vec![(0, key)])
                .unwrap_or_default()
        } else {
            self.signers
                .iter()
                .filter_map(|signer| match &signer.source {
                    ProfileSignerSource::LocalKey { private_key } => {
                        Some((signer.public_key_index, private_key))
                    },
                    ProfileSignerSource::Ledger { .. } => None,
                })
                .collect()
        };
        keys.sort_by_key(|(index, _)| *index);
        for (index, key) in &keys {
            if auth.public_keys().get(*index as usize) != Some(&key.public_key()) {
                return Err(failure("signer key does not match the profile public key"));
            }
        }
        let required = match &auth {
            ProfileAuthentication::Ed25519 { .. } | ProfileAuthentication::SingleKey { .. } => 1,
            ProfileAuthentication::MultiEd25519 { threshold, .. }
            | ProfileAuthentication::MultiKey { threshold, .. } => *threshold as usize,
        };
        if keys.len() < required {
            return Err(failure(format!(
                "not enough local signing keys: need {required}, have {}",
                keys.len()
            )));
        }
        keys.truncate(required);
        match auth {
            ProfileAuthentication::Ed25519 {
                public_key: AccountPublicKey::Ed25519(public_key),
            } => {
                let AccountPrivateKey::Ed25519(key) = keys[0].1 else {
                    return Err(failure("expected an Ed25519 signing key"));
                };
                Ok(SignedTransaction::new(
                    raw.clone(),
                    public_key,
                    key.sign(&raw).map_err(failure)?,
                ))
            },
            ProfileAuthentication::Ed25519 { .. } => Err(failure("expected an Ed25519 public key")),
            ProfileAuthentication::SingleKey { public_key } => {
                let signature = sign_any(keys[0].1, &raw)?;
                let authenticator =
                    SingleKeyAuthenticator::new(any_public_key(&public_key), signature);
                Ok(SignedTransaction::new_single_sender(
                    raw,
                    AccountAuthenticator::single_key(authenticator),
                ))
            },
            ProfileAuthentication::MultiEd25519 {
                public_keys,
                threshold,
            } => {
                let public_keys = public_keys
                    .into_iter()
                    .map(|key| match key {
                        AccountPublicKey::Ed25519(key) => Ok(key),
                        _ => Err(failure("MultiEd25519 requires Ed25519 public keys")),
                    })
                    .collect::<CliTypedResult<Vec<_>>>()?;
                let public_keys =
                    MultiEd25519PublicKey::new(public_keys, threshold).map_err(failure)?;
                let signatures = keys
                    .iter()
                    .map(|(index, key)| match key {
                        AccountPrivateKey::Ed25519(key) => {
                            Ok((key.sign(&raw).map_err(failure)?, *index))
                        },
                        _ => Err(failure("MultiEd25519 requires Ed25519 signing keys")),
                    })
                    .collect::<CliTypedResult<Vec<_>>>()?;
                Ok(SignedTransaction::new_multisig(
                    raw,
                    public_keys,
                    MultiEd25519Signature::new(signatures).map_err(failure)?,
                ))
            },
            ProfileAuthentication::MultiKey {
                public_keys,
                threshold,
            } => {
                let public_keys =
                    MultiKey::new(public_keys.iter().map(any_public_key).collect(), threshold)
                        .map_err(failure)?;
                let signatures = keys
                    .iter()
                    .map(|(index, key)| Ok((*index, sign_any(key, &raw)?)))
                    .collect::<CliTypedResult<Vec<_>>>()?;
                let authenticator =
                    MultiKeyAuthenticator::new(public_keys, signatures).map_err(failure)?;
                Ok(SignedTransaction::new_single_sender(
                    raw,
                    AccountAuthenticator::multi_key(authenticator),
                ))
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CliConfig;
    use aptos_types::{account_address::AccountAddress, chain_id::ChainId, transaction::Script};

    fn raw(sender: AccountAddress) -> RawTransaction {
        RawTransaction::new_script(
            sender,
            0,
            Script::new(vec![], vec![], vec![]),
            1000,
            100,
            1_000_000,
            ChainId::test(),
        )
    }

    #[test]
    fn example_profiles_produce_real_verifiable_signatures() {
        let config: CliConfig =
            serde_yaml::from_str(include_str!("account_key/tests/profile_examples.yaml")).unwrap();
        let profiles = config.profiles.as_ref().unwrap();
        let partial = profiles.get("multi_ed_partial").unwrap();
        assert!(partial
            .sign_raw_transaction(raw(partial.account.unwrap()))
            .is_err());

        for name in [
            "legacy_ed25519",
            "ed25519",
            "single_key",
            "multi_ed25519",
            "multi_key",
        ] {
            let profile = profiles.get(name).unwrap();
            let transaction = profile
                .sign_raw_transaction(raw(profile.account.unwrap()))
                .unwrap();
            transaction.verify_signature().unwrap();
            let encoded = bcs::to_bytes(&transaction).unwrap();
            let decoded: SignedTransaction = bcs::from_bytes(&encoded).unwrap();
            decoded.verify_signature().unwrap();
            assert_eq!(decoded.sender(), profile.account.unwrap());
            assert_eq!(
                transaction
                    .authenticator_ref()
                    .sender()
                    .authentication_key(),
                Some(
                    profile
                        .resolved_authentication()
                        .unwrap()
                        .unwrap()
                        .authentication_key()
                        .unwrap()
                )
            );
            assert!(profile
                .sign_raw_transaction(raw(AccountAddress::ZERO))
                .is_err());
        }
    }
}
