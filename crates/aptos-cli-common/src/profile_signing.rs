// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    AccountPrivateKey, CliError, CliTypedResult, ProfileAuthentication, ProfileConfig,
    ProfilePrivateKey, ProfilePublicKey, ProfileSignerSource,
};
use aptos_crypto::{
    ed25519::{Ed25519PublicKey, Ed25519Signature, ED25519_SIGNATURE_LENGTH},
    ml_dsa_44,
    multi_ed25519::{MultiEd25519PublicKey, MultiEd25519Signature},
    secp256k1_ecdsa, slh_dsa_sha2_128s,
};
use aptos_types::{
    account_address::AccountAddress,
    transaction::{
        authenticator::{
            AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey, MultiKey,
            MultiKeyAuthenticator, SingleKeyAuthenticator,
        },
        RawTransaction, SignedTransaction,
    },
};

fn failure(message: impl ToString) -> CliError {
    CliError::CommandArgumentError(message.to_string())
}

enum SigningKeyRef<'a> {
    Legacy(&'a AccountPrivateKey),
    Explicit(&'a ProfilePrivateKey),
    Derived(ProfilePrivateKey),
}

impl SigningKeyRef<'_> {
    fn public_key(&self) -> ProfilePublicKey {
        match self {
            Self::Legacy(key) => key.public_key().into(),
            Self::Explicit(key) => key.public_key(),
            Self::Derived(key) => key.public_key(),
        }
    }

    fn sign_any(&self, raw: &RawTransaction) -> CliTypedResult<AnySignature> {
        match self {
            Self::Legacy(key) => crate::profile_keys::sign_account_key(key, raw),
            Self::Explicit(key) => key.sign_any(raw),
            Self::Derived(key) => key.sign_any(raw),
        }
    }
}

/// An immutable signer selection for one command invocation. Simulation and
/// actual signing use exactly the same public keys, scheme, and signer indices.
pub struct SigningPlan<'a> {
    address: AccountAddress,
    authentication: ProfileAuthentication,
    authentication_key: AuthenticationKey,
    keys: Vec<(u8, SigningKeyRef<'a>)>,
    legacy_ledger: Option<(Ed25519PublicKey, String)>,
    explicit: bool,
}

impl ProfileConfig {
    /// Resolve the stored address independently of the current authentication key.
    pub fn resolved_address(&self) -> CliTypedResult<AccountAddress> {
        if let Some(address) = self.account {
            return Ok(address);
        }
        let authentication = self
            .resolved_authentication()?
            .ok_or_else(|| failure("profile has no account address or public key"))?;
        Ok(authentication.authentication_key()?.account_address())
    }

    /// Construct the exact signer plan; never interpret an absent private key as Ledger.
    pub fn signing_plan(&self, address: AccountAddress) -> CliTypedResult<SigningPlan<'_>> {
        self.validate()?;
        let explicit = self.authentication.is_some();
        if explicit && self.account != Some(address) {
            return Err(failure(
                "sender does not match the explicit profile account",
            ));
        }
        let auth = self
            .resolved_authentication()?
            .ok_or_else(|| failure("profile has no authentication key"))?;
        let authentication_key = auth.authentication_key()?;
        let mut keys: Vec<(u8, SigningKeyRef<'_>)> = if !explicit {
            self.private_key
                .as_ref()
                .map(|key| vec![(0, SigningKeyRef::Legacy(key))])
                .unwrap_or_default()
        } else {
            let mut keys = Vec::new();
            for signer in &self.signers {
                let key = match &signer.source {
                    ProfileSignerSource::LocalKey { private_key } => {
                        SigningKeyRef::Explicit(private_key)
                    },
                    ProfileSignerSource::DerivedKey {
                        derivation,
                        parent_public_key_index,
                    } => SigningKeyRef::Derived(
                        self.derive_signer(*derivation, *parent_public_key_index)?,
                    ),
                    // Merely representable sources must not get a fabricated signature.
                    ProfileSignerSource::Ledger { .. }
                    | ProfileSignerSource::ExternalSigner { .. } => continue,
                };
                keys.push((signer.public_key_index, key));
            }
            keys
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
        let legacy_ledger = match (&auth, &self.derivation_path) {
            (
                ProfileAuthentication::Ed25519 {
                    public_key: ProfilePublicKey(AnyPublicKey::Ed25519 { public_key }),
                },
                Some(path),
            ) if !explicit && keys.is_empty() && !path.is_empty() => {
                Some((public_key.clone(), path.clone()))
            },
            _ => None,
        };
        // Keep the first available index for each distinct key; never reorder or
        // deduplicate the registered public-key list (it defines the account auth key).
        let registered = auth.public_keys();
        let mut selected_indices = Vec::with_capacity(required);
        keys.retain(|(index, _)| {
            let key = &registered[usize::from(*index)];
            if selected_indices.len() == required
                || selected_indices
                    .iter()
                    .any(|&i: &u8| &registered[usize::from(i)] == key)
            {
                false
            } else {
                selected_indices.push(*index);
                true
            }
        });
        if legacy_ledger.is_none() && keys.len() < required {
            return Err(failure(format!(
                "not enough distinct supported local signing keys: need {required}, have {}. Explicit Ledger, external, Keyless and WebAuthn signing are not supported",
                keys.len()
            )));
        }
        Ok(SigningPlan {
            address,
            authentication: auth,
            authentication_key,
            keys,
            legacy_ledger,
            explicit,
        })
    }

    /// Sign offline; no network, no implicit Ledger interaction.
    pub fn sign_raw_transaction(&self, raw: RawTransaction) -> CliTypedResult<SignedTransaction> {
        self.signing_plan(self.resolved_address()?)?
            .sign_raw_transaction(raw)
    }
}

impl SigningPlan<'_> {
    pub fn address(&self) -> AccountAddress {
        self.address
    }

    pub fn authentication_key(&self) -> AuthenticationKey {
        self.authentication_key
    }

    pub fn signer_indices(&self) -> Vec<u8> {
        if self.legacy_ledger.is_some() {
            vec![0]
        } else {
            self.keys.iter().map(|(index, _)| *index).collect()
        }
    }

    pub fn legacy_ledger(&self) -> Option<(&Ed25519PublicKey, &str)> {
        self.legacy_ledger
            .as_ref()
            .map(|(key, path)| (key, path.as_str()))
    }

    pub fn require_local_signers(&self) -> CliTypedResult<()> {
        if self.legacy_ledger.is_some() {
            return Err(failure(
                "this command requires local signing keys; Ledger is not supported here",
            ));
        }
        Ok(())
    }

    /// Check an explicit profile against the chain before attempting a real transaction.
    /// Preserve historical raw-key/legacy behavior, including stateless accounts.
    pub fn check_on_chain_authentication_key(
        &self,
        on_chain: AuthenticationKey,
    ) -> CliTypedResult<()> {
        if self.explicit && on_chain != self.authentication_key {
            return Err(failure(
                "profile authentication does not match the account on this network",
            ));
        }
        Ok(())
    }

    fn check_sender(&self, raw: &RawTransaction) -> CliTypedResult<()> {
        if raw.sender() != self.address {
            return Err(failure("transaction sender does not match profile account"));
        }
        Ok(())
    }

    pub fn sign_raw_transaction(&self, raw: RawTransaction) -> CliTypedResult<SignedTransaction> {
        self.check_sender(&raw)?;
        self.require_local_signers()?;
        let signatures = self
            .keys
            .iter()
            .map(|(index, key)| Ok((*index, key.sign_any(&raw)?)))
            .collect::<CliTypedResult<Vec<_>>>()?;
        self.with_signatures(raw, signatures)
    }

    /// Scheme-specific placeholder signatures are for remote simulation only.
    pub fn simulation_transaction(&self, raw: RawTransaction) -> CliTypedResult<SignedTransaction> {
        self.check_sender(&raw)?;
        let signatures = self
            .signer_indices()
            .into_iter()
            .map(|index| {
                Ok((
                    index,
                    zero_signature(&self.authentication.public_keys()[index as usize])?,
                ))
            })
            .collect::<CliTypedResult<Vec<_>>>()?;
        self.with_signatures(raw, signatures)
    }

    /// Both simulation and real signing use precisely the same authenticator constructors.
    fn with_signatures(
        &self,
        raw: RawTransaction,
        mut signatures: Vec<(u8, AnySignature)>,
    ) -> CliTypedResult<SignedTransaction> {
        let ed_signature = |signature| match signature {
            AnySignature::Ed25519 { signature } => Ok(signature),
            _ => Err(failure("expected an Ed25519 signature")),
        };
        match &self.authentication {
            ProfileAuthentication::Ed25519 {
                public_key: ProfilePublicKey(AnyPublicKey::Ed25519 { public_key }),
            } => Ok(SignedTransaction::new(
                raw,
                public_key.clone(),
                ed_signature(signatures.remove(0).1)?,
            )),
            ProfileAuthentication::Ed25519 { .. } => Err(failure("expected an Ed25519 public key")),
            ProfileAuthentication::SingleKey { public_key } => {
                let authenticator =
                    SingleKeyAuthenticator::new(public_key.0.clone(), signatures.remove(0).1);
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
                    .iter()
                    .map(|key| match &key.0 {
                        AnyPublicKey::Ed25519 { public_key } => Ok(public_key.clone()),
                        _ => Err(failure("MultiEd25519 requires Ed25519 public keys")),
                    })
                    .collect::<CliTypedResult<Vec<_>>>()?;
                let public_keys =
                    MultiEd25519PublicKey::new(public_keys, *threshold).map_err(failure)?;
                let signatures = signatures
                    .into_iter()
                    .map(|(index, sig)| Ok((ed_signature(sig)?, index)))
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
                let public_keys = MultiKey::new(
                    public_keys.iter().map(|key| key.0.clone()).collect(),
                    *threshold,
                )
                .map_err(failure)?;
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

fn zero_signature(key: &ProfilePublicKey) -> CliTypedResult<AnySignature> {
    Ok(match key.as_any() {
        AnyPublicKey::Ed25519 { .. } => AnySignature::ed25519(Ed25519Signature::try_from(
            [0; ED25519_SIGNATURE_LENGTH].as_slice(),
        )?),
        AnyPublicKey::Secp256k1Ecdsa { .. } => {
            AnySignature::secp256k1_ecdsa(secp256k1_ecdsa::Signature::try_from(
                [0; secp256k1_ecdsa::SIGNATURE_LENGTH].as_slice(),
            )?)
        },
        AnyPublicKey::SlhDsa_Sha2_128s { .. } => {
            AnySignature::slh_dsa_sha2_128s(slh_dsa_sha2_128s::Signature::try_from(
                [0; slh_dsa_sha2_128s::SIGNATURE_LENGTH].as_slice(),
            )?)
        },
        AnyPublicKey::MlDsa44 { .. } => AnySignature::ml_dsa_44(ml_dsa_44::Signature::try_from(
            [0; ml_dsa_44::SIGNATURE_LENGTH].as_slice(),
        )?),
        AnyPublicKey::Secp256r1Ecdsa { .. }
        | AnyPublicKey::Keyless { .. }
        | AnyPublicKey::FederatedKeyless { .. } => {
            return Err(failure("unsupported simulation signature type"))
        },
    })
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
            "petra_hybrid",
        ] {
            let profile = profiles.get(name).unwrap();
            let plan = profile.signing_plan(profile.account.unwrap()).unwrap();
            let simulation = plan.simulation_transaction(raw(plan.address())).unwrap();
            let transaction = plan.sign_raw_transaction(raw(plan.address())).unwrap();
            assert!(simulation.verify_signature().is_err());
            assert_eq!(
                simulation.authenticator_ref().sender().authentication_key(),
                transaction
                    .authenticator_ref()
                    .sender()
                    .authentication_key()
            );
            assert_eq!(
                simulation.authenticator_ref().sender().scheme() as u8,
                transaction.authenticator_ref().sender().scheme() as u8
            );
            assert_eq!(
                bcs::to_bytes(&simulation).unwrap().len(),
                bcs::to_bytes(&transaction).unwrap().len()
            );
            match (
                simulation.authenticator_ref().sender(),
                transaction.authenticator_ref().sender(),
            ) {
                (
                    AccountAuthenticator::MultiEd25519 { signature: sim, .. },
                    AccountAuthenticator::MultiEd25519 {
                        signature: signed, ..
                    },
                ) => assert_eq!(sim.bitmap(), signed.bitmap()),
                (
                    AccountAuthenticator::MultiKey { authenticator: sim },
                    AccountAuthenticator::MultiKey {
                        authenticator: signed,
                    },
                ) => {
                    assert_eq!(
                        sim.signatures().iter().map(|(i, _)| *i).collect::<Vec<_>>(),
                        plan.signer_indices()
                    );
                    assert_eq!(
                        signed
                            .signatures()
                            .iter()
                            .map(|(i, _)| *i)
                            .collect::<Vec<_>>(),
                        plan.signer_indices()
                    );
                },
                _ => {},
            }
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
    #[test]
    fn threshold_simulation_selects_only_available_indices_and_rejects_duplicate_secrets() {
        let config: CliConfig =
            serde_yaml::from_str(include_str!("account_key/tests/profile_examples.yaml")).unwrap();
        let mut profile = config.profiles.unwrap().remove("multi_key").unwrap();
        let keyless: ProfilePublicKey = serde_yaml::from_str(&format!(
            "type: keyless\nissuer: https://example.invalid\nidentity_commitment: '0x{}'",
            "01".repeat(32)
        ))
        .unwrap();
        let ProfileAuthentication::MultiKey { public_keys, .. } =
            profile.authentication.as_mut().unwrap()
        else {
            panic!()
        };
        public_keys.insert(0, keyless);
        for signer in &mut profile.signers {
            signer.public_key_index += 1;
        }
        let plan = profile
            .signing_plan(profile.resolved_address().unwrap())
            .unwrap();
        assert_eq!(plan.signer_indices(), vec![1, 2]);
        let simulation = plan.simulation_transaction(raw(plan.address())).unwrap();
        let signed = plan.sign_raw_transaction(raw(plan.address())).unwrap();
        signed.verify_signature().unwrap();
        assert_eq!(
            bcs::to_bytes(&simulation).unwrap().len(),
            bcs::to_bytes(&signed).unwrap().len()
        );
        for tx in [simulation, signed] {
            let AccountAuthenticator::MultiKey { authenticator } = tx.authenticator_ref().sender()
            else {
                panic!()
            };
            assert_eq!(
                authenticator
                    .signatures()
                    .iter()
                    .map(|(i, _)| *i)
                    .collect::<Vec<_>>(),
                vec![1, 2]
            );
        }
        let duplicate_key: ProfilePrivateKey = serde_yaml::from_str(
            "ed25519-priv-0x9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        )
        .unwrap();
        let duplicate_public_key = duplicate_key.public_key();
        let mut duplicate = ProfileConfig { account: Some(AccountAddress::ONE), authentication: Some(ProfileAuthentication::MultiKey {
            public_keys: vec![duplicate_public_key.clone(),duplicate_public_key], threshold: 2
        }), signers: (0..2).map(|i| crate::ProfileSigner { public_key_index: i, source: ProfileSignerSource::LocalKey {
            private_key: serde_yaml::from_str("ed25519-priv-0x9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60").unwrap()
        }}).collect(), ..ProfileConfig::default() };
        assert!(duplicate.signing_plan(AccountAddress::ONE).is_err());
        // [A, A, B] with a quorum of two can sign using the original indices 0 and 2.
        let independent = profile.signers.pop().unwrap();
        let ProfileSignerSource::LocalKey { private_key } = &independent.source else {
            panic!()
        };
        let ProfileAuthentication::MultiKey { public_keys, .. } =
            duplicate.authentication.as_mut().unwrap()
        else {
            panic!()
        };
        public_keys.push(private_key.public_key());
        duplicate.signers.push(crate::ProfileSigner {
            public_key_index: 2,
            ..independent
        });
        let plan = duplicate.signing_plan(AccountAddress::ONE).unwrap();
        assert_eq!(plan.signer_indices(), vec![0, 2]);
        let signed = plan.sign_raw_transaction(raw(AccountAddress::ONE)).unwrap();
        signed.verify_signature().unwrap();
        let simulated = plan
            .simulation_transaction(raw(AccountAddress::ONE))
            .unwrap();
        for tx in [signed, simulated] {
            let AccountAuthenticator::MultiKey { authenticator } = tx.authenticator_ref().sender()
            else {
                panic!()
            };
            assert_eq!(
                authenticator
                    .signatures()
                    .iter()
                    .map(|(index, _)| *index)
                    .collect::<Vec<_>>(),
                vec![0, 2]
            );
        }
    }

    #[test]
    fn secp256k1_offline_signing_and_watch_only_fail_closed() {
        let profile_key: ProfilePrivateKey =
            serde_yaml::from_str(&format!("secp256k1-priv-0x{}", "01".repeat(32))).unwrap();
        let account = aptos_types::account_address::AccountAddress::ONE;
        let auth = ProfileAuthentication::SingleKey {
            public_key: profile_key.public_key(),
        };
        let profile = ProfileConfig {
            account: Some(account),
            authentication: Some(auth.clone()),
            signers: vec![crate::ProfileSigner {
                public_key_index: 0,
                source: ProfileSignerSource::LocalKey {
                    private_key: profile_key,
                },
            }],
            ..ProfileConfig::default()
        };
        let roundtrip: ProfileConfig =
            serde_yaml::from_str(&serde_yaml::to_string(&profile).unwrap()).unwrap();
        let plan = roundtrip.signing_plan(account).unwrap();
        let tx = plan.sign_raw_transaction(raw(account)).unwrap();
        let sim = plan.simulation_transaction(raw(account)).unwrap();
        assert!(sim.verify_signature().is_err());
        assert_eq!(
            bcs::to_bytes(&tx).unwrap().len(),
            bcs::to_bytes(&sim).unwrap().len()
        );
        assert_eq!(
            sim.authenticator_ref().sender().authentication_key(),
            Some(auth.authentication_key().unwrap())
        );
        tx.verify_signature().unwrap();
        assert_eq!(
            tx.authenticator_ref().sender().authentication_key(),
            Some(auth.authentication_key().unwrap())
        );
        let config: CliConfig =
            serde_yaml::from_str(include_str!("account_key/tests/profile_examples.yaml")).unwrap();
        let watch = &config.profiles.as_ref().unwrap()["keyless_watch_only"];
        assert!(watch
            .sign_raw_transaction(raw(watch.account.unwrap()))
            .is_err());
    }

    #[test]
    fn petra_derived_profile_matches_golden_auth_key_and_rejects_wrong_parent() {
        let mut config: CliConfig =
            serde_yaml::from_str(include_str!("account_key/tests/profile_examples.yaml")).unwrap();
        let profile = config
            .profiles
            .as_mut()
            .unwrap()
            .get_mut("petra_hybrid")
            .unwrap();
        let ProfilePublicKey(AnyPublicKey::Ed25519 { public_key }) =
            &profile.authentication.as_ref().unwrap().public_keys()[0]
        else {
            panic!()
        };
        assert_eq!(
            profile.account,
            Some(AuthenticationKey::ed25519(public_key).account_address())
        );
        let auth_key = profile
            .authentication
            .as_ref()
            .unwrap()
            .authentication_key()
            .unwrap();
        assert_eq!(
            auth_key.account_address().to_hex(),
            "5d347e74caeeebb7cf9487968a4a00896177d01fe6e8cbe9f4d64652d287ddad"
        );
        let tx = profile
            .sign_raw_transaction(raw(profile.account.unwrap()))
            .unwrap();
        tx.verify_signature().unwrap();
        assert!(tx
            .authenticator_ref()
            .sender()
            .authentication_key()
            .is_some());
        let summary = serde_json::to_string(&crate::ProfileSummary::from(&*profile)).unwrap();
        assert!(summary.contains("multi_key"));
        assert!(!summary.contains("-priv-"));
        assert!(!serde_yaml::to_string(profile)
            .unwrap()
            .contains("slh-dsa-sha2-128s-priv-"));
        profile.signers[1].source = ProfileSignerSource::DerivedKey {
            derivation: crate::ProfileKeyDerivation::PetraSlhDsaSha2_128sV1,
            parent_public_key_index: 1,
        };
        assert!(profile.validate().is_err());
    }
    #[test]
    fn ml_dsa44_single_and_independent_pq_multikey_sign_and_roundtrip() {
        let mut generator = aptos_keygen::KeyGen::from_seed([14; 32]);
        let ml: ProfilePrivateKey =
            AccountPrivateKey::MlDsa44(generator.generate_ml_dsa_44_private_key()).into();
        let single = ProfileConfig {
            account: Some(AccountAddress::ONE),
            authentication: Some(ProfileAuthentication::SingleKey {
                public_key: ml.public_key(),
            }),
            signers: vec![crate::ProfileSigner {
                public_key_index: 0,
                source: ProfileSignerSource::LocalKey { private_key: ml },
            }],
            ..ProfileConfig::default()
        };
        let restored: ProfileConfig =
            serde_yaml::from_str(&serde_yaml::to_string(&single).unwrap()).unwrap();
        let plan = restored.signing_plan(AccountAddress::ONE).unwrap();
        let simulation = plan
            .simulation_transaction(raw(AccountAddress::ONE))
            .unwrap();
        let signed = plan.sign_raw_transaction(raw(AccountAddress::ONE)).unwrap();
        assert!(simulation.verify_signature().is_err());
        assert_eq!(
            bcs::to_bytes(&simulation).unwrap().len(),
            bcs::to_bytes(&signed).unwrap().len()
        );
        assert_eq!(
            simulation.authenticator_ref().sender().authentication_key(),
            signed.authenticator_ref().sender().authentication_key()
        );
        signed.verify_signature().unwrap();
        let bytes = bcs::to_bytes(&signed).unwrap();
        bcs::from_bytes::<SignedTransaction>(&bytes)
            .unwrap()
            .verify_signature()
            .unwrap();

        let ml: ProfilePrivateKey =
            AccountPrivateKey::MlDsa44(generator.generate_ml_dsa_44_private_key()).into();
        let slh: ProfilePrivateKey =
            AccountPrivateKey::SlhDsaSha2_128s(generator.generate_slh_dsa_sha2_128s_private_key())
                .into();
        let profile = ProfileConfig {
            account: Some(AccountAddress::ONE),
            authentication: Some(ProfileAuthentication::MultiKey {
                public_keys: vec![ml.public_key(), slh.public_key()],
                threshold: 2,
            }),
            signers: vec![
                crate::ProfileSigner {
                    public_key_index: 0,
                    source: ProfileSignerSource::LocalKey { private_key: ml },
                },
                crate::ProfileSigner {
                    public_key_index: 1,
                    source: ProfileSignerSource::LocalKey { private_key: slh },
                },
            ],
            ..ProfileConfig::default()
        };
        let restored: ProfileConfig =
            serde_yaml::from_str(&serde_yaml::to_string(&profile).unwrap()).unwrap();
        let plan = restored.signing_plan(AccountAddress::ONE).unwrap();
        let simulation = plan
            .simulation_transaction(raw(AccountAddress::ONE))
            .unwrap();
        let signed = plan.sign_raw_transaction(raw(AccountAddress::ONE)).unwrap();
        assert!(simulation.verify_signature().is_err());
        assert_eq!(
            bcs::to_bytes(&simulation).unwrap().len(),
            bcs::to_bytes(&signed).unwrap().len()
        );
        assert_eq!(
            simulation.authenticator_ref().sender().authentication_key(),
            signed.authenticator_ref().sender().authentication_key()
        );
        signed.verify_signature().unwrap();
        let bytes = bcs::to_bytes(&signed).unwrap();
        bcs::from_bytes::<SignedTransaction>(&bytes)
            .unwrap()
            .verify_signature()
            .unwrap();
        assert_eq!(
            signed.authenticator_ref().sender().authentication_key(),
            Some(
                profile
                    .authentication
                    .unwrap()
                    .authentication_key()
                    .unwrap()
            )
        );
    }
}
