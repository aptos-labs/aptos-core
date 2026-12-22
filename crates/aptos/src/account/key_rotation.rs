// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::common::{
    types::{
        account_address_from_auth_key, AuthenticationKeyInputOptions, CliCommand, CliConfig,
        CliError, CliTypedResult, ConfigSearchMode, EncodingOptions, ExtractEd25519PublicKey,
        HardwareWalletOptions, ProfileConfig, ProfileOptions, PublicKeyInputOptions, RestOptions,
        TransactionOptions, TransactionOptionsExt, TransactionSummary,
    },
    utils::get_feature_flag,
};
use aptos_cached_packages::aptos_stdlib;
use aptos_cli_common::{
    parse_account_private_key, AccountPrivateKey, AccountPublicKey, ReplayProtectionType,
};
use aptos_crypto::{
    ed25519::{Ed25519PublicKey, Ed25519Signature},
    encoding_type::EncodingType,
    SigningKey,
};
use aptos_ledger;
use aptos_rest_client::{aptos_api_types::AptosErrorCode, error::RestError, Client};
use aptos_types::{
    account_address::AccountAddress,
    account_config::{RotationProofChallenge, CORE_CODE_ADDRESS},
    on_chain_config::FeatureFlag,
    transaction::{
        authenticator::{AnyPublicKey, AuthenticationKey, Scheme},
        TransactionPayload,
    },
};
use async_trait::async_trait;
use clap::{Args, Parser};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

/// Rotate an account's authentication key
///
/// Rotating the account's authentication key allows you to use a new
/// private key.  You must provide a new private key.  Once it is
/// rotated you will need to use the original account address, with the
/// new private key.  There is an interactive prompt to help you add it
/// to a new profile.
///
/// If you wish to rotate from a ledger wallet, it must have its own
/// profile. If you wish to rotate to a ledger wallet, specify the new
/// derivation path or index accordingly.
///
/// The new key can be an Ed25519, an SLH-DSA-SHA2-128s or an ML-DSA-44
/// key. The CLI refuses a key whose signatures the network does not
/// accept yet.
#[derive(Debug, Parser)]
pub struct RotateKey {
    #[clap(flatten)]
    pub(crate) txn_options: TransactionOptions,

    #[clap(flatten)]
    pub(crate) new_auth_key_options: NewAuthKeyOptions,

    #[clap(flatten)]
    pub(crate) new_profile_options: NewProfileOptions,
}

#[derive(Args, Debug)]
#[group(required = true, multiple = false)]
pub(crate) struct NewAuthKeyOptions {
    /// File name that contains the new private key encoded in the type from `--encoding`
    ///
    /// An AIP-80 prefix such as `slh-dsa-sha2-128s-priv-` may precede the key.
    /// Without a prefix, the key is Ed25519.
    #[clap(long, value_parser)]
    pub(crate) new_private_key_file: Option<PathBuf>,

    /// New private key encoded in the type from `--encoding`
    ///
    /// An AIP-80 prefix such as `slh-dsa-sha2-128s-priv-` may precede the key.
    /// Without a prefix, the key is Ed25519.
    #[clap(long)]
    pub(crate) new_private_key: Option<String>,

    /// BIP44 derivation path of hardware wallet account, e.g. `m/44'/637'/0'/0'/0'`
    ///
    /// Note you may need to escape single quotes in your shell, for example
    /// `m/44'/637'/0'/0'/0'` would be `m/44\'/637\'/0\'/0\'/0\'`
    #[clap(long)]
    pub(crate) new_derivation_path: Option<String>,

    /// BIP44 account index of hardware wallet account, e.g. `0`
    ///
    /// Given index `n` maps to BIP44 derivation path `m/44'/637'/n'/0'/0`
    #[clap(long)]
    pub(crate) new_derivation_index: Option<String>,
}

#[derive(Args, Debug)]
#[group(required = true, multiple = false)]
pub(crate) struct NewProfileOptions {
    /// Only specify if you do not want to save a new profile
    #[clap(long)]
    pub(crate) skip_saving_profile: bool,

    /// Name of new the profile to save for the new authentication key
    #[clap(long)]
    pub(crate) save_to_profile: Option<String>,
}

impl RotateKey {
    /// Extract private key from CLI args
    pub fn extract_private_key(
        &self,
        encoding: EncodingType,
    ) -> CliTypedResult<Option<AccountPrivateKey>> {
        parse_account_private_key(
            encoding,
            self.new_auth_key_options.new_private_key_file.clone(),
            self.new_auth_key_options.new_private_key.clone(),
        )
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RotateSummary {
    message: Option<String>,
    transaction: TransactionSummary,
}

/// A key of the account, held as a private key or on a Ledger device.
struct RotationKey {
    public_key: AccountPublicKey,
    private_key: Option<AccountPrivateKey>,
    derivation_path: Option<String>,
}

#[async_trait]
impl CliCommand<RotateSummary> for RotateKey {
    fn command_name(&self) -> &'static str {
        "RotateKey"
    }

    async fn execute(self) -> CliTypedResult<RotateSummary> {
        // Verify profile name before executing rotation operation, to avoid erroring out in a
        // manner that results in corrupted config state.
        self.check_new_profile_name()?;
        let (current_key, current_address) = self.current_key()?;
        let new_key = self.new_key()?;
        if new_key.public_key == current_key.public_key {
            return Err(CliError::CommandArgumentError(
                "New public key cannot be the same as the current public key".to_string(),
            ));
        }
        self.check_new_key_is_enabled(&new_key.public_key).await?;

        let proven = chain_checks_rotation_proof(&current_key.public_key, &new_key.public_key);
        let payload = if proven {
            self.rotation_with_proof(&current_key, &new_key, current_address)
                .await?
        } else {
            self.check_orderless_rotation_finds_account(current_address)
                .await?;
            rotation_from_public_key(&new_key.public_key)?
        };
        let txn_summary = self.submit(&current_key, payload).await?;

        let saved_profile = if self.new_profile_options.skip_saving_profile {
            None
        } else {
            Some(self.save_new_profile(new_key, current_address)?)
        };
        Ok(RotateSummary {
            transaction: txn_summary,
            message: summary_message(saved_profile, proven, current_address),
        })
    }
}

/// Says which profile was saved, if any. For a rotation without a proof, also says that the
/// address lookup table is not updated: the new key cannot find the account, and the old key
/// may still find it.
fn summary_message(
    saved_profile: Option<String>,
    proven: bool,
    address: AccountAddress,
) -> Option<String> {
    let lookup_note = (!proven).then(|| {
        format!(
            "This rotation does not update the on-chain address lookup table. \
             `aptos account lookup-address` cannot find account {} by the new key, and the old \
             key may still resolve to the account. `aptos init` refuses the old key for the \
             account, and so does `aptos account lookup-address` unless the old key is the one \
             the account's address was derived from",
            address
        )
    });
    let message: Vec<_> = saved_profile.into_iter().chain(lookup_note).collect();
    (!message.is_empty()).then(|| message.join(". "))
}

impl RotateKey {
    fn check_new_profile_name(&self) -> CliTypedResult<()> {
        if let Some(ref new_profile_name) = self.new_profile_options.save_to_profile {
            if new_profile_name.is_empty() {
                return Err(CliError::CommandArgumentError(
                    "New profile name may not be empty".to_string(),
                ));
            };

            // Verify that config exists by attempting to load it.
            let config = CliConfig::load(ConfigSearchMode::CurrentDirAndParents)?;

            // Verify that the new profile name does not already exist in the config.
            if let Some(profiles) = config.profiles {
                if profiles.contains_key(new_profile_name) {
                    return Err(CliError::CommandArgumentError(format!(
                        "Profile {} already exists",
                        new_profile_name
                    )));
                };
            }
        };
        Ok(())
    }

    /// The current key and address of the account.
    fn current_key(&self) -> CliTypedResult<(RotationKey, AccountAddress)> {
        let profile_options = &self.txn_options.profile_options;
        let derivation_path = if profile_options.profile.is_some() {
            profile_options.derivation_path()?
        } else {
            None
        };
        if derivation_path.is_some() {
            let key = RotationKey {
                public_key: profile_options.public_key()?.into(),
                private_key: None,
                derivation_path,
            };
            return Ok((key, profile_options.account_address()?));
        }
        let (private_key, address) = self.txn_options.get_key_and_address()?;
        let key = RotationKey {
            public_key: private_key.public_key(),
            private_key: Some(private_key),
            derivation_path: None,
        };
        Ok((key, address))
    }

    /// The key to rotate to.
    fn new_key(&self) -> CliTypedResult<RotationKey> {
        let new_hardware_wallet_options = HardwareWalletOptions {
            derivation_path: self.new_auth_key_options.new_derivation_path.clone(),
            derivation_index: self.new_auth_key_options.new_derivation_index.clone(),
        };
        if let Some(path) = new_hardware_wallet_options.extract_derivation_path()? {
            return Ok(RotationKey {
                public_key: aptos_ledger::get_public_key(&path, false)?.into(),
                private_key: None,
                derivation_path: Some(path),
            });
        }
        let new_private_key = self
            .extract_private_key(self.txn_options.encoding_options.encoding)?
            .ok_or_else(|| {
                CliError::CommandArgumentError("Unable to parse new private key".to_string())
            })?;
        Ok(RotationKey {
            public_key: new_private_key.public_key(),
            private_key: Some(new_private_key),
            derivation_path: None,
        })
    }

    /// Refuses a new key whose signatures the network does not accept yet: after rotating to
    /// it, the account could not send any transaction until the network accepts them.
    async fn check_new_key_is_enabled(
        &self,
        new_public_key: &AccountPublicKey,
    ) -> CliTypedResult<()> {
        let flag = match new_public_key {
            AccountPublicKey::Ed25519(_) => return Ok(()),
            AccountPublicKey::SlhDsaSha2_128s(_) => FeatureFlag::SLH_DSA_SHA2_128S_SIGNATURE,
            AccountPublicKey::MlDsa44(_) => FeatureFlag::ML_DSA_44_SIGNATURE,
        };
        if get_feature_flag(&self.txn_options.rest_client()?, flag).await? {
            return Ok(());
        }
        Err(CliError::CommandArgumentError(format!(
            "The network does not accept {} signatures yet: feature {:?} ({}) is disabled. \
             Rotating to this key would leave the account unable to send transactions until \
             the feature is enabled",
            new_public_key.key_type(),
            flag,
            flag as u64
        )))
    }

    /// Refuses a rotation without a proof in an orderless transaction from an account that has
    /// no `Account` resource yet, which is a stateless account (AIP-115) that has sent no
    /// transaction with a sequence number. `account::rotate_authentication_key_from_public_key`
    /// reads that resource without creating it, and only a transaction with sequence number 0
    /// creates it before its payload runs, so the rotation would abort.
    async fn check_orderless_rotation_finds_account(
        &self,
        address: AccountAddress,
    ) -> CliTypedResult<()> {
        match self.txn_options.replay_protection_type {
            ReplayProtectionType::Seqnum => return Ok(()),
            ReplayProtectionType::Nonce => {},
        }
        let rest_client = self.txn_options.rest_client()?;
        match rest_client
            .get_account_resource(address, "0x1::account::Account")
            .await
        {
            Ok(_) => Ok(()),
            Err(RestError::Api(err))
                if matches!(
                    err.error.error_code,
                    AptosErrorCode::ResourceNotFound | AptosErrorCode::AccountNotFound
                ) =>
            {
                Err(CliError::CommandArgumentError(format!(
                    "Account {} has no `0x1::account::Account` resource yet, which \
                     `account::rotate_authentication_key_from_public_key` needs, and a \
                     transaction with `--replay-protection-type nonce` does not create it. Rotate \
                     with `--replay-protection-type seqnum`, which creates it",
                    address
                )))
            },
            Err(err) => Err(err.into()),
        }
    }

    /// The `account::rotate_authentication_key` payload, with the rotation proof challenge
    /// signed by both Ed25519 keys.
    async fn rotation_with_proof(
        &self,
        current_key: &RotationKey,
        new_key: &RotationKey,
        current_address: AccountAddress,
    ) -> CliTypedResult<TransactionPayload> {
        let current_public_key = current_key
            .public_key
            .clone()
            .try_into_ed25519("Key rotation")?;
        let new_public_key = new_key
            .public_key
            .clone()
            .try_into_ed25519("Key rotation")?;

        // Construct rotation proof challenge.
        let sequence_number = self.txn_options.sequence_number(current_address).await?;
        let auth_key = self.txn_options.auth_key(current_address).await?;
        let rotation_proof = RotationProofChallenge {
            account_address: CORE_CODE_ADDRESS,
            module_name: "account".to_string(),
            struct_name: "RotationProofChallenge".to_string(),
            sequence_number,
            originator: current_address,
            current_auth_key: AccountAddress::from_bytes(auth_key)
                .map_err(|err| CliError::UnableToParse("auth_key", err.to_string()))?,
            new_public_key: new_public_key.to_bytes().to_vec(),
        };
        let rotation_msg =
            bcs::to_bytes(&rotation_proof).map_err(|err| CliError::BCS("rotation_proof", err))?;

        // Sign the struct using both the current private key and the new private key.
        let current_is_hardware_wallet = current_key.derivation_path.is_some();
        let new_is_hardware_wallet = new_key.derivation_path.is_some();
        let current_signature =
            current_key.sign_rotation_proof(&rotation_msg, "current", !new_is_hardware_wallet)?;
        let new_signature =
            new_key.sign_rotation_proof(&rotation_msg, "new", current_is_hardware_wallet)?;
        Ok(aptos_stdlib::account_rotate_authentication_key(
            0,
            current_public_key.to_bytes().to_vec(),
            0,
            new_public_key.to_bytes().to_vec(),
            current_signature.to_bytes().to_vec(),
            new_signature.to_bytes().to_vec(),
        ))
    }

    /// Submits the rotation transaction and checks that it succeeded.
    async fn submit(
        &self,
        current_key: &RotationKey,
        payload: TransactionPayload,
    ) -> CliTypedResult<TransactionSummary> {
        if current_key.derivation_path.is_some() {
            eprintln!("Approve transaction on your Ledger device");
        };
        let txn_summary = self
            .txn_options
            .submit_transaction(payload)
            .await
            .map(TransactionSummary::from)?;

        let txn_string = serde_json::to_string_pretty(&txn_summary)
            .map_err(|err| CliError::UnableToParse("transaction summary", err.to_string()))?;
        eprintln!("{}", txn_string);

        match txn_summary.success {
            Some(true) => Ok(txn_summary),
            Some(false) => Err(CliError::ApiError(
                "Transaction was not executed successfully".to_string(),
            )),
            None => Err(CliError::UnexpectedError(
                "Malformed transaction response".to_string(),
            )),
        }
    }

    /// Saves the new key as the profile named by `--save-to-profile`, and says so.
    fn save_new_profile(
        &self,
        new_key: RotationKey,
        current_address: AccountAddress,
    ) -> CliTypedResult<String> {
        // Can safe unwrap here since NewProfileOptions arg group requires either that
        // skip_saving_profile is set, or that a new profile name is specified. If a new profile is
        // specified, then it will have already been error checked above.
        let new_profile_name = self.new_profile_options.save_to_profile.clone().unwrap();

        // If no config exists, then the error should've been caught earlier during the profile
        // name verification step.
        let mut config = CliConfig::load(ConfigSearchMode::CurrentDirAndParents)?;
        if config.profiles.is_none() {
            config.profiles = Some(BTreeMap::new());
        }

        // Create new config.
        let mut new_profile_config = ProfileConfig {
            public_key: Some(new_key.public_key),
            account: Some(current_address),
            private_key: new_key.private_key,
            derivation_path: new_key.derivation_path,
            ..self.txn_options.profile_options.profile()?
        };

        if let Some(url) = self.txn_options.rest_options.url.clone() {
            new_profile_config.rest_url = Some(url.into());
        }

        config
            .profiles
            .as_mut()
            .unwrap()
            .insert(new_profile_name.clone(), new_profile_config);
        config.save()?;
        Ok(format!("Saved new profile {}", new_profile_name))
    }
}

impl RotationKey {
    /// Signs the rotation proof challenge `msg`, on the Ledger device if the key is on one.
    fn sign_rotation_proof(
        &self,
        msg: &[u8],
        which: &str,
        remind_to_sign_transaction: bool,
    ) -> CliTypedResult<Ed25519Signature> {
        if let Some(path) = &self.derivation_path {
            eprintln!("Sign rotation proof challenge on your Ledger device ({which} key)");
            let challenge_signature = aptos_ledger::sign_message(path, msg)?;
            eprintln!("Rotation proof challenge successfully signed ({which} key)");
            if remind_to_sign_transaction {
                eprintln!("You will still need to sign the transaction on your Ledger device");
            }
            return Ok(challenge_signature);
        }
        match &self.private_key {
            Some(AccountPrivateKey::Ed25519(private_key)) => {
                Ok(private_key.sign_arbitrary_message(msg))
            },
            Some(AccountPrivateKey::SlhDsaSha2_128s(_) | AccountPrivateKey::MlDsa44(_)) | None => {
                Err(CliError::UnexpectedError(format!(
                    "The {which} key cannot sign a rotation proof"
                )))
            },
        }
    }
}

/// Whether `account::rotate_authentication_key` can check a rotation proof from both keys.
/// It checks only Ed25519 and MultiEd25519 proofs, and the CLI has no MultiEd25519 keys.
fn chain_checks_rotation_proof(current: &AccountPublicKey, new: &AccountPublicKey) -> bool {
    let checked = |key: &AccountPublicKey| match key {
        AccountPublicKey::Ed25519(_) => true,
        AccountPublicKey::SlhDsaSha2_128s(_) | AccountPublicKey::MlDsa44(_) => false,
    };
    checked(current) && checked(new)
}

/// The `account::rotate_authentication_key_from_public_key` payload. It needs no proof that the
/// new key's owner agrees, and so it does not add the new key to the address lookup table.
fn rotation_from_public_key(
    new_public_key: &AccountPublicKey,
) -> CliTypedResult<TransactionPayload> {
    let (scheme, new_public_key_bytes) = match new_public_key {
        AccountPublicKey::Ed25519(key) => (Scheme::Ed25519, key.to_bytes().to_vec()),
        AccountPublicKey::SlhDsaSha2_128s(key) => {
            let key = AnyPublicKey::slh_dsa_sha2_128s(key.clone());
            let bytes = bcs::to_bytes(&key).map_err(|err| CliError::BCS("new_public_key", err))?;
            (Scheme::SingleKey, bytes)
        },
        AccountPublicKey::MlDsa44(key) => {
            let key = AnyPublicKey::ml_dsa_44(key.clone());
            let bytes = bcs::to_bytes(&key).map_err(|err| CliError::BCS("new_public_key", err))?;
            (Scheme::SingleKey, bytes)
        },
    };
    Ok(
        aptos_stdlib::account_rotate_authentication_key_from_public_key(
            scheme as u8,
            new_public_key_bytes,
        ),
    )
}

/// Lookup the account address through the on-chain lookup table
///
/// If the account is rotated, it will provide the address accordingly.  If the account was not
/// rotated, it will provide the derived address only if the account exists onchain.
#[derive(Debug, Parser)]
pub struct LookupAddress {
    #[clap(flatten)]
    pub(crate) encoding_options: EncodingOptions,

    #[clap(flatten)]
    pub(crate) public_key_options: PublicKeyInputOptions,

    #[clap(flatten)]
    pub(crate) profile_options: ProfileOptions,

    #[clap(flatten)]
    pub(crate) rest_options: RestOptions,

    #[clap(flatten)]
    pub(crate) authentication_key_options: AuthenticationKeyInputOptions,
}

impl LookupAddress {
    pub(crate) fn public_key(&self) -> CliTypedResult<Ed25519PublicKey> {
        self.public_key_options
            .extract_public_key(self.encoding_options.encoding, &self.profile_options)
    }

    pub(crate) fn auth_key(&self) -> CliTypedResult<Option<AuthenticationKey>> {
        self.authentication_key_options
            .extract_auth_key(self.encoding_options.encoding)
    }

    /// Builds a rest client
    fn rest_client(&self) -> CliTypedResult<Client> {
        self.rest_options.client(&self.profile_options)
    }
}

#[async_trait]
impl CliCommand<AccountAddress> for LookupAddress {
    fn command_name(&self) -> &'static str {
        "LookupAddress"
    }

    async fn execute(self) -> CliTypedResult<AccountAddress> {
        let rest_client = self.rest_client()?;

        // TODO: Support arbitrary auth key to support other types like multie25519
        let auth_key = match self.auth_key()? {
            Some(key) => key,
            None => AccountPublicKey::from(self.public_key()?).authentication_key(),
        };
        let address_key = account_address_from_auth_key(&auth_key);
        let address = lookup_address(&rest_client, address_key, true).await?;
        // An address other than the derived one comes from the lookup table, whose entry for
        // the key may be stale. The derived address of an account's original key is returned
        // even after the account rotated away from that key.
        if address != address_key {
            check_key_controls_account(&rest_client, address, &auth_key).await?;
        }
        Ok(address)
    }
}

pub async fn lookup_address(
    rest_client: &Client,
    address_key: AccountAddress,
    must_exist: bool,
) -> Result<AccountAddress, RestError> {
    Ok(rest_client
        .lookup_address(address_key, must_exist)
        .await?
        .into_inner())
}

/// Checks that the key with authentication key `auth_key` controls the account at `address`,
/// which a lookup by the key found. The lookup can find an account that was rotated away from
/// the key: the account keeps the address derived from its first key, and a rotation without a
/// proof leaves the old key in the address lookup table. `aptos init` checks every account it
/// finds; `aptos account lookup-address` checks only an account found in the lookup table. An
/// account not on chain passes.
pub async fn check_key_controls_account(
    rest_client: &Client,
    address: AccountAddress,
    auth_key: &AuthenticationKey,
) -> CliTypedResult<()> {
    let account = match rest_client.get_account(address).await {
        Ok(account) => account.into_inner(),
        Err(RestError::Api(err))
            if matches!(err.error.error_code, AptosErrorCode::AccountNotFound) =>
        {
            return Ok(());
        },
        Err(err) => return Err(err.into()),
    };
    if account.authentication_key == *auth_key {
        return Ok(());
    }
    Err(CliError::CommandArgumentError(format!(
        "The key with authentication key {} no longer controls account {}: the account's \
         authentication key was rotated away from it and is now {}",
        auth_key, address, account.authentication_key
    )))
}
