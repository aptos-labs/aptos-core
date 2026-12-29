// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

mod multi_key;

pub(super) use self::multi_key::check_signs_for_account;
use crate::common::{
    types::{
        account_address_from_auth_key, AuthenticationKeyInputOptions, CliCommand, CliConfig,
        CliError, CliTypedResult, ConfigSearchMode, EncodingOptions, ExtractEd25519PublicKey,
        HardwareWalletOptions, ProfileConfig, ProfileOptions, PublicKeyInputOptions, RestOptions,
        TransactionOptions, TransactionOptionsExt, TransactionSummary,
    },
    utils::{check_key_type_enabled, prompt_yes_with_override},
};
use aptos_cached_packages::aptos_stdlib;
use aptos_cli_common::{
    parse_account_private_key, AccountPrivateKey, AccountPublicKey, ReplayProtectionType,
    SenderPrivateKey,
};
use aptos_crypto::{
    ed25519::{Ed25519PublicKey, Ed25519Signature},
    encoding_type::EncodingType,
    SigningKey,
};
use aptos_ledger;
use aptos_rest_client::{
    aptos_api_types::{AptosErrorCode, MoveModule, MoveModuleBytecode},
    error::RestError,
    Client,
};
use aptos_types::{
    account_address::AccountAddress,
    account_config::{RotationProofChallenge, CORE_CODE_ADDRESS},
    transaction::{
        authenticator::{AnyPublicKey, AuthenticationKey, MultiKey, Scheme},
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
///
/// To protect an Ed25519 account against quantum computers, use `aptos
/// account pq-migrate` instead. It makes the account need both an Ed25519
/// and an SLH-DSA-SHA2-128s signature, where rotating to an
/// SLH-DSA-SHA2-128s or an ML-DSA-44 key makes it need only that one.
///
/// A profile whose account signs with a MultiKey, such as one that `aptos
/// account pq-migrate` set up, signs the rotation with its keys.
///
/// To rotate to a MultiKey, give its public keys in order with
/// `--new-public-key`, how many of them must sign each transaction with
/// `--new-threshold`, and the private keys of it that you hold with
/// `--new-private-key-file`. The keys can be Ed25519, SLH-DSA-SHA2-128s and
/// ML-DSA-44 keys. The new keys do not sign the rotation, so the CLI first
/// checks that the private keys it holds sign for the MultiKey. If it holds
/// fewer than the threshold, it cannot check, and asks for confirmation.
#[derive(Debug, Parser)]
pub struct RotateKey {
    #[clap(flatten)]
    pub(crate) txn_options: TransactionOptions,

    #[clap(flatten)]
    pub(crate) new_auth_key_options: NewAuthKeyOptions,

    #[clap(flatten)]
    pub(crate) new_profile_options: NewProfileOptions,
}

/// The new key: one key, or a MultiKey. Only `--new-public-key`, `--new-threshold` and
/// `--new-private-key-file` go together.
#[derive(Args, Debug)]
#[group(required = true, multiple = true)]
pub(crate) struct NewAuthKeyOptions {
    /// File name that contains the new private key encoded in the type from `--encoding`
    ///
    /// An AIP-80 prefix such as `slh-dsa-sha2-128s-priv-` may precede the key.
    /// Without a prefix, the key is Ed25519. With `--new-public-key`, repeat it
    /// for each private key of the MultiKey that you hold.
    #[clap(long, value_parser)]
    pub(crate) new_private_key_file: Vec<PathBuf>,

    /// New private key encoded in the type from `--encoding`
    ///
    /// An AIP-80 prefix such as `slh-dsa-sha2-128s-priv-` may precede the key.
    /// Without a prefix, the key is Ed25519.
    #[clap(long, conflicts_with_all = [
        "new_private_key_file", "new_derivation_path", "new_derivation_index", "new_public_keys",
    ])]
    pub(crate) new_private_key: Option<String>,

    /// BIP44 derivation path of hardware wallet account, e.g. `m/44'/637'/0'/0'/0'`
    ///
    /// Note you may need to escape single quotes in your shell, for example
    /// `m/44'/637'/0'/0'/0'` would be `m/44\'/637\'/0\'/0\'/0\'`
    #[clap(long, conflicts_with_all = [
        "new_private_key_file", "new_derivation_index", "new_public_keys",
    ])]
    pub(crate) new_derivation_path: Option<String>,

    /// BIP44 account index of hardware wallet account, e.g. `0`
    ///
    /// Given index `n` maps to BIP44 derivation path `m/44'/637'/n'/0'/0`
    #[clap(long, conflicts_with_all = ["new_private_key_file", "new_public_keys"])]
    pub(crate) new_derivation_index: Option<String>,

    /// A public key of the MultiKey to rotate to, as an AIP-80 string such as
    /// `slh-dsa-sha2-128s-pub-0x...`
    ///
    /// Repeat it for each key of the MultiKey, in order: the order is part of
    /// the account's authentication key. A hex key without a prefix is Ed25519.
    #[clap(
        long = "new-public-key",
        value_parser = AccountPublicKey::from_aip_80_str,
        requires = "new_threshold"
    )]
    pub(crate) new_public_keys: Vec<AccountPublicKey>,

    /// How many of the `--new-public-key` keys must sign each transaction
    #[clap(long, requires = "new_public_keys")]
    pub(crate) new_threshold: Option<u8>,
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
            self.new_private_key_file()?,
            self.new_auth_key_options.new_private_key.clone(),
        )
    }

    /// The file of `--new-private-key-file`, which only a rotation to a MultiKey repeats.
    fn new_private_key_file(&self) -> CliTypedResult<Option<PathBuf>> {
        match self.new_auth_key_options.new_private_key_file.as_slice() {
            [] => Ok(None),
            [file] => Ok(Some(file.clone())),
            [_, _, ..] => Err(CliError::CommandArgumentError(
                "Give `--new-private-key-file` more than once only to rotate to a MultiKey, with \
                 `--new-public-key` and `--new-threshold`"
                    .to_string(),
            )),
        }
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
        if !self.new_auth_key_options.new_public_keys.is_empty() {
            return self.rotate_to_multi_key().await;
        }
        let (current_key, current_address) = self.current_key()?;
        let new_key = self.new_key()?;
        if current_key
            .as_ref()
            .is_some_and(|key| key.public_key == new_key.public_key)
        {
            return Err(CliError::CommandArgumentError(
                "New public key cannot be the same as the current public key".to_string(),
            ));
        }
        check_network_accepts_new_key(&self.txn_options, &new_key.public_key).await?;
        self.confirm_post_quantum_key_alone(&new_key.public_key, current_address)?;

        let (payload, proven) = self
            .rotation_payload(current_key.as_ref(), &new_key, current_address)
            .await?;
        if current_key.is_some_and(|key| key.derivation_path.is_some()) {
            eprintln!("Approve transaction on your Ledger device");
        };
        let txn_summary = submit_rotation(&self.txn_options, payload).await?;

        let saved_profile = self
            .save_new_profile_if_asked(new_key, current_address)
            .await?;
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

    /// The current key and address of the account. The key is `None` for an account that
    /// signs with a MultiKey, whose keys sign the rotation transaction but no rotation proof.
    fn current_key(&self) -> CliTypedResult<(Option<RotationKey>, AccountAddress)> {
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
            return Ok((Some(key), profile_options.account_address()?));
        }
        let (sender_key, address) = self.txn_options.get_sender_key_and_address()?;
        let key = match sender_key {
            SenderPrivateKey::Single(private_key) => Some(RotationKey {
                public_key: private_key.public_key(),
                private_key: Some(private_key),
                derivation_path: None,
            }),
            SenderPrivateKey::MultiKey { .. } => None,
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

    /// Before a rotation to a post-quantum key that would then control the account alone,
    /// recommends a hybrid account and asks whether to go on.
    fn confirm_post_quantum_key_alone(
        &self,
        new_key: &AccountPublicKey,
        address: AccountAddress,
    ) -> CliTypedResult<()> {
        let key_type = match new_key {
            AccountPublicKey::Ed25519(_) => return Ok(()),
            AccountPublicKey::SlhDsaSha2_128s(_) => "SLH-DSA-SHA2-128s",
            AccountPublicKey::MlDsa44(_) => "ML-DSA-44",
        };
        eprintln!(
            "WARNING: You are rotating account {address} to a 1-out-of-1 post-quantum {key_type} \
             account. For the best security, we recommend a 2-out-of-2 Ed25519 + \
             SLH-DSA-SHA2-128s account instead, which `aptos account pq-migrate` rotates an \
             Ed25519 account to."
        );
        prompt_yes_with_override(
            &format!("Do you still want to rotate to the 1-out-of-1 {key_type} key?"),
            self.txn_options.prompt_options,
        )
    }

    /// The rotation payload, and whether it has a rotation proof: with a proof if the chain
    /// checks one from `current_key` and `new_key`, and else without one, which any current
    /// authentication can sign, a MultiKey's too.
    async fn rotation_payload(
        &self,
        current_key: Option<&RotationKey>,
        new_key: &RotationKey,
        address: AccountAddress,
    ) -> CliTypedResult<(TransactionPayload, bool)> {
        let proof_key = current_key
            .filter(|key| chain_checks_rotation_proof(&key.public_key, &new_key.public_key));
        if let Some(current_key) = proof_key {
            let payload = self
                .rotation_with_proof(current_key, new_key, address)
                .await?;
            return Ok((payload, true));
        }
        check_orderless_rotation_finds_account(&self.txn_options, address).await?;
        Ok((rotation_from_public_key(&new_key.public_key)?, false))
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

    /// Unless `--skip-saving-profile` is given, checks that the account's authentication key
    /// is now the one of `new_key`, saves the new key as the profile named by
    /// `--save-to-profile`, and says so.
    async fn save_new_profile_if_asked(
        &self,
        new_key: RotationKey,
        address: AccountAddress,
    ) -> CliTypedResult<Option<String>> {
        if self.new_profile_options.skip_saving_profile {
            return Ok(None);
        }
        let expected = new_key.public_key.authentication_key();
        check_rotated_to(&self.txn_options, address, &expected).await?;
        self.save_new_profile(new_key, address).map(Some)
    }

    /// Saves the new key as the profile named by `--save-to-profile`, and says so.
    fn save_new_profile(
        &self,
        new_key: RotationKey,
        current_address: AccountAddress,
    ) -> CliTypedResult<String> {
        // Create new config. The account now signs with the new key alone, so the explicit
        // authentication and signers of the current profile, if any, do not carry over.
        let mut new_profile_config = ProfileConfig {
            public_key: Some(new_key.public_key),
            account: Some(current_address),
            private_key: new_key.private_key,
            derivation_path: new_key.derivation_path,
            authentication: None,
            signers: Vec::new(),
            ..self.txn_options.profile_options.profile()?
        };

        if let Some(url) = self.txn_options.rest_options.url.clone() {
            new_profile_config.rest_url = Some(url.into());
        }
        self.insert_new_profile(new_profile_config)
    }

    /// Saves `profile` as the profile named by `--save-to-profile`, and says so.
    fn insert_new_profile(&self, profile: ProfileConfig) -> CliTypedResult<String> {
        // Can safe unwrap here since NewProfileOptions arg group requires either that
        // skip_saving_profile is set, or that a new profile name is specified. If a new profile is
        // specified, then it will have already been error checked above.
        let new_profile_name = self.new_profile_options.save_to_profile.clone().unwrap();

        // If no config exists, then the error should've been caught earlier during the profile
        // name verification step.
        let mut config = CliConfig::load(ConfigSearchMode::CurrentDirAndParents)?;
        config
            .profiles
            .get_or_insert_with(BTreeMap::new)
            .insert(new_profile_name.clone(), profile);
        config.save()?;
        Ok(format!("Saved new profile {}", new_profile_name))
    }
}

/// Returns an error unless account `address` now has authentication key `expected`, so that
/// the CLI saves a profile only for the account's actual authentication key.
async fn check_rotated_to(
    txn_options: &TransactionOptions,
    address: AccountAddress,
    expected: &AuthenticationKey,
) -> CliTypedResult<()> {
    let actual = account_authentication_key(&txn_options.rest_client()?, address).await?;
    if actual != *expected {
        return Err(CliError::UnexpectedError(format!(
            "The rotation succeeded, but account {} has authentication key {} instead of {}, so \
             no profile was saved",
            address, actual, expected
        )));
    }
    Ok(())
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

/// Returns an error if the network would not let the account use `new_key` after a rotation to
/// it: it does not accept the key's signatures yet, or its framework cannot parse the key.
pub(super) async fn check_network_accepts_new_key(
    txn_options: &TransactionOptions,
    new_key: &AccountPublicKey,
) -> CliTypedResult<()> {
    // After rotating to a key whose signatures the network does not accept yet, the
    // account could not send any transaction until the network accepts them.
    check_key_type_enabled(
        &txn_options.rest_client()?,
        new_key,
        "Rotating to this key would leave the account unable to send transactions until the \
         feature is enabled",
    )
    .await?;
    check_framework_parses_new_key(txn_options, new_key).await
}

/// Returns an error if the network's framework cannot parse `new_key`, so that a rotation
/// to it would abort.
async fn check_framework_parses_new_key(
    txn_options: &TransactionOptions,
    new_key: &AccountPublicKey,
) -> CliTypedResult<()> {
    if any_public_key_variant(new_key).is_none() {
        return Ok(());
    }
    let module = txn_options
        .rest_client()?
        .get_account_module(CORE_CODE_ADDRESS, "single_key")
        .await
        .map_err(|err| CliError::ApiError(err.to_string()))?
        .into_inner();
    // Without an ABI, the CLI could not deserialize the module, which is then newer than
    // the CLI and parses every key type that the CLI knows.
    match module.try_parse_abi() {
        Ok(MoveModuleBytecode { abi: Some(abi), .. }) => {
            check_framework_has_key_type(&abi, new_key)
        },
        Ok(MoveModuleBytecode { abi: None, .. }) | Err(_) => Ok(()),
    }
}

/// Refuses a rotation without a proof in an orderless transaction from an account that has
/// no `Account` resource yet, which is a stateless account (AIP-115) that has sent no
/// transaction with a sequence number. `account::rotate_authentication_key_from_public_key`
/// reads that resource without creating it, and only a transaction with sequence number 0
/// creates it before its payload runs, so the rotation would abort.
pub(super) async fn check_orderless_rotation_finds_account(
    txn_options: &TransactionOptions,
    address: AccountAddress,
) -> CliTypedResult<()> {
    match txn_options.replay_protection_type {
        ReplayProtectionType::Seqnum => return Ok(()),
        ReplayProtectionType::Nonce => {},
    }
    let rest_client = txn_options.rest_client()?;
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
                 `account::rotate_authentication_key_from_public_key` needs, and a transaction \
                 with `--replay-protection-type nonce` does not create it. Rotate with \
                 `--replay-protection-type seqnum`, which creates it",
                address
            )))
        },
        Err(err) => Err(err.into()),
    }
}

/// Submits the rotation transaction and checks that it succeeded.
pub(super) async fn submit_rotation(
    txn_options: &TransactionOptions,
    payload: TransactionPayload,
) -> CliTypedResult<TransactionSummary> {
    let txn_summary = txn_options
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

/// The variant of `0x1::single_key::AnyPublicKey` that holds `public_key`, or `None` for an
/// Ed25519 key, which `account::rotate_authentication_key_from_public_key` does not parse as an
/// `AnyPublicKey`.
fn any_public_key_variant(public_key: &AccountPublicKey) -> Option<&'static str> {
    match public_key {
        AccountPublicKey::Ed25519(_) => None,
        AccountPublicKey::SlhDsaSha2_128s(_) => Some("SlhDsa_Sha2_128s"),
        AccountPublicKey::MlDsa44(_) => Some("MlDsa44"),
    }
}

/// Returns an error if `single_key`, the ABI of the network's `0x1::single_key` module, has no
/// `AnyPublicKey` variant for `public_key`. `account::rotate_authentication_key_from_public_key`
/// parses a `SingleKey` public key with `single_key::new_public_key_from_bytes`, which aborts
/// with `E_INVALID_PUBLIC_KEY_TYPE` for a key type that the framework does not have yet, as on
/// networks with a framework from before the release that adds post-quantum keys to it.
fn check_framework_has_key_type(
    single_key: &MoveModule,
    public_key: &AccountPublicKey,
) -> CliTypedResult<()> {
    let Some(variant) = any_public_key_variant(public_key) else {
        return Ok(());
    };
    let has_variant = single_key
        .structs
        .iter()
        .filter(|s| s.name.0.as_str() == "AnyPublicKey")
        .any(|s| s.variants.iter().any(|v| v.name.0.as_str() == variant));
    if has_variant {
        return Ok(());
    }
    Err(CliError::CommandArgumentError(format!(
        "The network's framework cannot rotate to {} keys yet: `0x1::single_key::AnyPublicKey` \
         has no `{}` variant, so `account::rotate_authentication_key_from_public_key` would \
         abort with `E_INVALID_PUBLIC_KEY_TYPE`. Rotate after a framework upgrade adds it",
        public_key.key_type(),
        variant
    )))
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

/// The `account::rotate_authentication_key_from_public_key` payload that rotates to the
/// `MultiKey` `new_public_keys`. Move checks neither the order of the keys nor the number of
/// signatures required, both of which the authentication key depends on.
pub(super) fn rotation_to_multi_key(new_public_keys: &MultiKey) -> TransactionPayload {
    aptos_stdlib::account_rotate_authentication_key_from_public_key(
        Scheme::MultiKey as u8,
        new_public_keys.to_bytes(),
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

/// The authentication key of the account at `address`. An account that is not on chain gets
/// the authentication key of its address when it is created.
pub async fn account_authentication_key(
    rest_client: &Client,
    address: AccountAddress,
) -> CliTypedResult<AuthenticationKey> {
    match rest_client.get_account(address).await {
        Ok(account) => Ok(account.into_inner().authentication_key),
        Err(RestError::Api(err))
            if matches!(err.error.error_code, AptosErrorCode::AccountNotFound) =>
        {
            Ok(AuthenticationKey::new(address.into_bytes()))
        },
        Err(err) => Err(err.into()),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_cli_common::HybridPrivateKey;
    use aptos_crypto::{ml_dsa_44, slh_dsa_sha2_128s, PrivateKey, Uniform};
    use rand::rngs::OsRng;

    /// The ABI of a `0x1::single_key` module whose `AnyPublicKey` has `variants`.
    fn single_key_abi(variants: &[&str]) -> MoveModule {
        let variants: Vec<_> = variants
            .iter()
            .map(|name| serde_json::json!({ "name": name, "fields": [] }))
            .collect();
        serde_json::from_value(serde_json::json!({
            "address": "0x1",
            "name": "single_key",
            "friends": [],
            "exposed_functions": [],
            "structs": [{
                "name": "AnyPublicKey",
                "is_native": false,
                "is_event": false,
                "is_enum": true,
                "abilities": ["copy", "drop", "store"],
                "generic_type_params": [],
                "fields": [],
                "variants": variants,
            }],
        }))
        .unwrap()
    }

    /// The `AnyPublicKey` variants of the v1.50 framework on mainnet and testnet.
    const V1_50_VARIANTS: [&str; 5] = [
        "Ed25519",
        "Secp256k1Ecdsa",
        "Secp256r1Ecdsa",
        "Keyless",
        "FederatedKeyless",
    ];

    fn slh_dsa_key() -> AccountPublicKey {
        AccountPublicKey::SlhDsaSha2_128s(
            slh_dsa_sha2_128s::PrivateKey::generate(&mut OsRng).public_key(),
        )
    }

    fn ml_dsa_key() -> AccountPublicKey {
        AccountPublicKey::MlDsa44(ml_dsa_44::PrivateKey::generate(&mut OsRng).public_key())
    }

    #[test]
    fn framework_without_post_quantum_variants_refuses_post_quantum_keys() {
        let abi = single_key_abi(&V1_50_VARIANTS);
        for (key, variant) in [
            (slh_dsa_key(), "SlhDsa_Sha2_128s"),
            (ml_dsa_key(), "MlDsa44"),
        ] {
            let err = check_framework_has_key_type(&abi, &key)
                .unwrap_err()
                .to_string();
            assert!(err.contains(variant), "{}", err);
            assert!(err.contains("E_INVALID_PUBLIC_KEY_TYPE"), "{}", err);
        }
        let ed25519_key = AccountPublicKey::Ed25519(
            aptos_crypto::ed25519::Ed25519PrivateKey::generate(&mut OsRng).public_key(),
        );
        check_framework_has_key_type(&abi, &ed25519_key).unwrap();
    }

    #[test]
    fn framework_with_a_variant_accepts_its_key_type() {
        let mut variants = V1_50_VARIANTS.to_vec();
        variants.push("SlhDsa_Sha2_128s");
        let abi = single_key_abi(&variants);
        check_framework_has_key_type(&abi, &slh_dsa_key()).unwrap();
        assert!(check_framework_has_key_type(&abi, &ml_dsa_key()).is_err());

        variants.push("MlDsa44");
        let abi = single_key_abi(&variants);
        check_framework_has_key_type(&abi, &ml_dsa_key()).unwrap();
    }

    #[test]
    fn rotation_to_a_multi_key_gives_the_chain_its_bcs() {
        let ed25519_key = aptos_crypto::ed25519::Ed25519PrivateKey::generate(&mut OsRng);
        let public_keys = HybridPrivateKey::derive(&ed25519_key)
            .unwrap()
            .public_key()
            .multi_key();

        let payload = rotation_to_multi_key(&public_keys);

        let TransactionPayload::EntryFunction(function) = payload else {
            panic!("expected an entry function, got {:?}", payload);
        };
        assert_eq!(
            function.function().as_str(),
            "rotate_authentication_key_from_public_key"
        );
        assert_eq!(function.args(), [
            bcs::to_bytes(&(Scheme::MultiKey as u8)).unwrap(),
            bcs::to_bytes(&public_keys.to_bytes()).unwrap(),
        ]);
    }
}
