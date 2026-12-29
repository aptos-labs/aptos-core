// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::rotation_journal::{PendingRotation, RotationGuard};
use crate::common::{
    types::{
        account_address_from_auth_key, AuthenticationKeyInputOptions, CliCommand, CliConfig,
        CliError, CliTypedResult, ConfigSearchMode, EncodingOptions, ExtractEd25519PublicKey,
        HardwareWalletOptions, ProfileConfig, ProfileOptions, PublicKeyInputOptions, RestOptions,
        TransactionOptions, TransactionOptionsExt, TransactionSummary,
    },
    utils::check_key_type_enabled,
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
use aptos_rest_client::{
    aptos_api_types::{AptosErrorCode, MoveModule, MoveModuleBytecode, TransactionData},
    error::RestError,
    Client,
};
use aptos_types::{
    account_address::AccountAddress,
    account_config::{RotationProofChallenge, CORE_CODE_ADDRESS},
    transaction::{
        authenticator::{AnyPublicKey, AuthenticationKey, Scheme},
        TransactionPayload,
    },
};
use async_trait::async_trait;
use clap::{Args, Parser};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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
#[command(group(clap::ArgGroup::new("required_rotation_key").required(true).args([
    "new_private_key", "new_private_key_file", "new_derivation_index", "new_derivation_path"
])))]
pub struct RotateKey {
    #[clap(flatten)]
    pub(crate) txn_options: TransactionOptions,

    #[clap(flatten)]
    pub(crate) new_auth_key_options: NewAuthKeyOptions,

    #[clap(flatten)]
    pub(crate) new_profile_options: NewProfileOptions,
}

#[derive(Args, Debug)]
#[group(multiple = false)]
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
        if self.txn_options.local
            || self.txn_options.benchmark
            || self.txn_options.profile_gas
            || self.txn_options.session.is_some()
        {
            return Err(CliError::CommandArgumentError("rotate-key does not support local simulation, benchmarking, gas profiling, or sessions".into()));
        }
        // Rotation has scheme-specific proof and persistence rules. The generic
        // signer being able to transact does not imply that it can rotate safely.
        let independent_source = self.txn_options.private_key_options.has_key_or_file()
            && self.txn_options.rest_options.url.is_some()
            && self.txn_options.profile_options.profile.is_none();
        if !independent_source {
            match CliConfig::load_profile(
                self.txn_options.profile_options.profile_name(),
                ConfigSearchMode::CurrentDirAndParents,
            ) {
                Ok(Some(profile)) if profile.authentication.is_some() => {
                    return Err(CliError::CommandArgumentError(
                        "rotate-key does not support explicit authentication profiles yet".into(),
                    ))
                },
                Ok(_) => {},
                Err(CliError::ConfigNotFoundError(_))
                    if self.txn_options.private_key_options.has_key_or_file() => {},
                Err(err) => return Err(err),
            }
        }
        // Verify profile name before executing rotation operation, to avoid erroring out in a
        // manner that results in corrupted config state.
        let (current_key, current_address) = self.current_key()?;
        let store = self
            .new_profile_options
            .save_to_profile
            .as_ref()
            .map(|target| {
                let config = CliConfig::load(ConfigSearchMode::CurrentDirAndParents)?;
                require_available(&config, target)?;
                let guard = RotationGuard::acquire(config.storage_folder()?, current_address)?;
                guard.require_empty()?;
                Ok::<_, CliError>((config, guard, target.as_str()))
            })
            .transpose()?;
        let new_key = self.new_key()?;
        if new_key.public_key == current_key.public_key {
            return Err(CliError::CommandArgumentError(
                "New public key cannot be the same as the current public key".to_string(),
            ));
        }
        // After rotating to a key whose signatures the network does not accept yet, the
        // account could not send any transaction until the network accepts them.
        check_key_type_enabled(
            &self.txn_options.rest_client()?,
            &new_key.public_key,
            "Rotating to this key would leave the account unable to send transactions until the \
             feature is enabled",
        )
        .await?;
        self.check_framework_parses_new_key(&new_key.public_key)
            .await?;

        let proven = chain_checks_rotation_proof(&current_key.public_key, &new_key.public_key);
        let payload = if proven {
            self.rotation_with_proof(&current_key, &new_key, current_address)
                .await?
        } else {
            self.check_orderless_rotation_finds_account(current_address)
                .await?;
            rotation_from_public_key(&new_key.public_key)?
        };
        let expected_auth = new_key.public_key.authentication_key();
        let candidate = if let Some((mut config, guard, target)) = store {
            let profile = profile_with_new_key(
                if independent_source {
                    ProfileConfig::default()
                } else {
                    self.txn_options.profile_options.profile()?
                },
                new_key,
                current_address,
                &self.txn_options.rest_options,
            );
            config
                .profiles
                .get_or_insert_with(Default::default)
                .insert(target.to_owned(), profile);
            // Preflight the prospective store, not just the unchanged source profile.
            config.preflight_save()?;
            Some((config, guard, target))
        } else {
            None
        };
        if current_key.derivation_path.is_some() {
            eprintln!("Approve transaction on your Ledger device");
        }
        let prepared = self.txn_options.prepare_transaction(payload).await?;
        if prepared.transaction.sender() != current_address
            || prepared
                .transaction
                .authenticator_ref()
                .sender()
                .authentication_key()
                != Some(current_key.public_key.authentication_key())
        {
            return Err(rotation_error(
                "Source profile changed before submission; nothing was submitted",
            ));
        }
        let hash = prepared.transaction.committed_hash();
        let journaled = if let Some((_, guard, target)) = &candidate {
            let checkpoint = prepared
                .client
                .get_block_by_version_bcs(prepared.ledger_version, false)
                .await?;
            let chain_id = prepared.transaction.chain_id().id();
            if checkpoint.state().chain_id != chain_id
                || !(checkpoint.inner().first_version..=checkpoint.inner().last_version)
                    .contains(&prepared.ledger_version)
            {
                return Err(rotation_error(
                    "Node returned a different chain or checkpoint; nothing was submitted",
                ));
            }
            let record = PendingRotation {
                hash,
                chain_id,
                account: current_address,
                old_auth_key: current_key.public_key.authentication_key(),
                new_auth_key: expected_auth,
                expires_at_secs: prepared.transaction.expiration_timestamp_secs(),
                checkpoint_version: prepared.ledger_version,
                checkpoint_block_hash: checkpoint.inner().block_hash,
                target_profile: (*target).to_owned(),
            };
            guard.begin(&record)?;
            Some(record)
        } else {
            None
        };

        // Also give callers who explicitly skip saving a hash before the ambiguous HTTP boundary.
        eprintln!(
            "Rotation transaction: {} for account {}",
            hash.to_hex_literal(),
            current_address
        );
        let txn_summary = prepared.submit().await.map(TransactionSummary::from).map_err(|e| {
            if journaled.is_some() {
                rotation_error(format!("Rotation {} outcome not confirmed. Do not resubmit; use `aptos account recover-rotation --sender-account {current_address}` with the new key.", hash.to_hex_literal()))
            } else { e }
        })?;
        if txn_summary.transaction_hash.0 != hash || txn_summary.sender != Some(current_address) {
            return Err(rotation_error("Unexpected transaction receipt; do not repeat the rotation. Check the printed hash."));
        }
        let saved_profile = match txn_summary.success {
            Some(true) => match (candidate, journaled) {
                (Some((config, guard, target)), Some(record)) => {
                    let saved = async {
                        let live = read_live_key(
                            &prepared.client,
                            &record,
                            txn_summary
                                .version
                                .ok_or_else(|| rotation_error("Missing receipt version"))?,
                        )
                        .await?;
                        committed_action(record.new_auth_key, live, false)?;
                        config.save()?;
                        guard.complete(&record)
                    }
                    .await;
                    saved.map_err(|e| rotation_error(format!("Rotation {} committed for {}, but local completion was not confirmed: {e}. Do not rotate again; use `aptos account recover-rotation --sender-account {current_address}` with the new key.", hash.to_hex_literal(), current_address)))?;
                    Some(format!("Saved new profile {target}"))
                },
                (None, None) => None,
                _ => return Err(rotation_error("Inconsistent rotation journal state")),
            },
            Some(false) => {
                if let (Some((_, guard, _)), Some(record)) = (candidate, journaled) {
                    guard.complete(&record)?;
                }
                return Err(rotation_error(format!(
                    "Rotation {} executed but failed on chain; no new profile was saved: {}",
                    hash.to_hex_literal(),
                    txn_summary.vm_status.as_deref().unwrap_or("unknown status")
                )));
            },
            None => {
                return Err(rotation_error(format!(
                    "Rotation {} is not confirmed; do not resubmit.",
                    hash.to_hex_literal()
                )))
            },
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
        self.new_auth_key_options
            .load(self.txn_options.encoding_options.encoding)
    }

    /// Returns an error if the network's framework cannot parse `new_key`, so that a rotation
    /// to it would abort.
    async fn check_framework_parses_new_key(
        &self,
        new_key: &AccountPublicKey,
    ) -> CliTypedResult<()> {
        if any_public_key_variant(new_key).is_none() {
            return Ok(());
        }
        let module = self
            .txn_options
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
}

fn rotation_error(message: impl Into<String>) -> CliError {
    CliError::CommandArgumentError(message.into())
}

fn require_available(config: &CliConfig, target: &str) -> CliTypedResult<()> {
    if target.trim().is_empty() || target != target.trim() {
        return Err(rotation_error(
            "New profile name must not be empty or have surrounding whitespace",
        ));
    }
    if config.contains_profile(target) {
        return Err(rotation_error(format!(
            "Profile {target:?} already exists; refusing to overwrite it"
        )));
    }
    Ok(())
}

fn profile_with_new_key(
    mut profile: ProfileConfig,
    key: RotationKey,
    account: AccountAddress,
    rest: &RestOptions,
) -> ProfileConfig {
    profile.public_key = Some(key.public_key);
    profile.private_key = key.private_key;
    profile.derivation_path = key.derivation_path;
    profile.account = Some(account);
    if let Some(ref url) = rest.url {
        if !same_endpoint(profile.rest_url.as_deref(), url) {
            // The explicit endpoint won. Labels/faucets associated with the
            // previous network must not be inherited by this new profile.
            profile.network = None;
            profile.faucet_url = None;
        }
        profile.rest_url = Some(url.clone().into());
    }
    profile
}

async fn read_live_key(
    client: &Client,
    record: &PendingRotation,
    receipt_version: u64,
) -> CliTypedResult<AuthenticationKey> {
    let (account, state) = aptos_cli_common::get_account_with_state(client, record.account)
        .await
        .map_err(|_| rotation_error("Could not read the current account from the recovery endpoint; local profile was not changed"))?;
    if state.chain_id != record.chain_id || state.version < receipt_version {
        return Err(rotation_error(
            "Account response is stale or from a different chain; local profile was not changed",
        ));
    }
    Ok(account.authentication_key)
}

#[derive(Debug, PartialEq, Eq)]
enum CommittedAction {
    Save,
    RetireSuperseded,
}

// Only a verified successful receipt followed by a fresh account-state read may
// reach here. A changed key is not authority to save the old key as usable.
fn committed_action(
    expected: AuthenticationKey,
    live: AuthenticationKey,
    retire: bool,
) -> CliTypedResult<CommittedAction> {
    match (live == expected, retire) {
        (true, false) => Ok(CommittedAction::Save),
        (false, true) => Ok(CommittedAction::RetireSuperseded),
        (true, true) => Err(rotation_error("The rotated key still controls this account. Supply the same new key to save its profile; journal retained.")),
        (false, false) => Err(rotation_error("The account no longer has the expected authentication key. No profile was saved. Use recover-rotation --retire-confirmed to retire this superseded journal.")),
    }
}

/// Finish local profile saving for an interrupted saved rotation. This command only reads the
/// chain. It never signs or submits a transaction. Supply the SAME new private key file (or
/// Ledger derivation path) to finish saving. No key is needed to resolve a failed or expired
/// transaction. Always use the original network. The journal never stores private keys.
/// If the intended profile name is now occupied, supply an unused --save-to-profile instead.
#[derive(Debug, Parser)]
pub struct RecoverRotation {
    /// Original account address printed by rotate-key (not the address derived from the new key).
    #[clap(long)]
    sender_account: AccountAddress,
    #[clap(flatten)]
    rest_options: RestOptions,
    #[clap(flatten)]
    profile_options: ProfileOptions,
    #[clap(flatten)]
    encoding_options: EncodingOptions,
    #[clap(flatten)]
    new_auth_key_options: NewAuthKeyOptions,
    /// Retire the local journal only if this exact rotation committed successfully and
    /// the account now has a different key. Does not save a profile or change the account.
    #[clap(long, conflicts_with_all = ["NewAuthKeyOptions", "save_to_profile"])]
    retire_confirmed: bool,
    /// Optional unused destination name when the original name is occupied.
    #[clap(long)]
    save_to_profile: Option<String>,
}

#[async_trait]
impl CliCommand<String> for RecoverRotation {
    fn command_name(&self) -> &'static str {
        "RecoverRotation"
    }

    async fn execute(self) -> CliTypedResult<String> {
        let mut config = CliConfig::load(ConfigSearchMode::CurrentDirAndParents)?;
        let guard = RotationGuard::acquire(config.storage_folder()?, self.sender_account)?;
        let record = guard
            .read()?
            .ok_or_else(|| rotation_error("No pending rotation for this profile store"))?;
        if record.account != self.sender_account {
            return Err(rotation_error(
                "Rotation record does not match the selected account; journal retained",
            ));
        }
        // Resolve once: the URL we persist must be the exact endpoint we checked.
        let mut rest = self.rest_options;
        let url = rest.url(&self.profile_options)?;
        rest.url = Some(url.clone());
        let client = rest.client(&self.profile_options)?;
        let result = fetch_rotation_outcome(&client, &record).await?;
        let receipt_version = match result {
            RotationOutcome::Committed(version) => version,
            RotationOutcome::Failed | RotationOutcome::ExpiredUnconfirmed
                if self.retire_confirmed =>
            {
                return Err(rotation_error("This rotation did not commit successfully. Run recover-rotation without --retire-confirmed to resolve its failed or expired record."));
            },
            RotationOutcome::Failed => {
                guard.complete(&record)?;
                return Ok(format!("Rotation {} failed on chain. Local profile was not changed; no transaction was submitted.", record.hash.to_hex_literal()));
            },
            RotationOutcome::ExpiredUnconfirmed => {
                guard.complete(&record)?;
                return Ok(format!("Rotation {} expired without a receipt on the retained chain; the account still has its original authentication key. Local profile was not changed; no transaction was submitted.", record.hash.to_hex_literal()));
            },
        };

        let live = read_live_key(&client, &record, receipt_version)
            .await
            .map_err(|e| {
                rotation_error(format!(
                    "Rotation {} committed, but local recovery did not run: {e}. Journal retained.",
                    record.hash.to_hex_literal()
                ))
            })?;
        match committed_action(record.new_auth_key, live, self.retire_confirmed)? {
            CommittedAction::RetireSuperseded => {
                guard.complete(&record)?;
                return Ok(format!("Retired the superseded journal for verified committed rotation {}. No profile was saved and no transaction was submitted.", record.hash.to_hex_literal()));
            },
            CommittedAction::Save => {},
        }
        let key = self
            .new_auth_key_options
            .load(self.encoding_options.encoding)?;
        if key.public_key.authentication_key() != record.new_auth_key {
            return Err(rotation_error(
                "Supplied new key does not match the pending rotation; journal retained",
            ));
        }
        let target = self
            .save_to_profile
            .as_deref()
            .unwrap_or(&record.target_profile);
        if config.contains_profile(target) {
            // A save can report an error after its atomic publication (e.g. fsync).
            // Do not overwrite a concurrent writer, even if it used the same account.
            let matches = config
                .profiles
                .as_ref()
                .and_then(|p| p.get(target))
                .is_some_and(|existing| {
                    matches_recovery_target(existing, record.account, &key, &url)
                });
            if !matches {
                return Err(rotation_error(format!("Rotation {} is committed, but profile {target:?} is occupied. Supply an unused --save-to-profile; nothing was overwritten.", record.hash.to_hex_literal())));
            }
            config.confirm_save()?;
        } else {
            require_available(&config, target)?;
            // The recovery endpoint was just verified; do not rely on a stale old signer
            // profile (it may have been removed/renamed while the rotation was pending).
            let profile = ProfileConfig {
                public_key: Some(key.public_key),
                private_key: key.private_key,
                derivation_path: key.derivation_path,
                account: Some(record.account),
                rest_url: Some(url.into()),
                ..ProfileConfig::default()
            };
            config
                .profiles
                .get_or_insert_with(Default::default)
                .insert(target.to_owned(), profile);
            config.save().map_err(|e| rotation_error(format!("Rotation {} is committed, but profile saving was not confirmed: {e}. Retry only recover-rotation.", record.hash.to_hex_literal())))?;
        }
        guard.complete(&record)?;
        Ok(format!("Verified committed rotation {} for {} and saved profile {target:?}. No transaction was submitted.", record.hash.to_hex_literal(), record.account))
    }
}

// Idempotence is allowed only when the published profile could itself be used
// for this account on the endpoint just verified. Don't print endpoint strings:
// users sometimes put credentials in a fullnode URL.
fn matches_recovery_target(
    existing: &ProfileConfig,
    account: AccountAddress,
    key: &RotationKey,
    url: &reqwest::Url,
) -> bool {
    existing.account == Some(account)
        && existing.authentication.is_none()
        && existing.signers.is_empty()
        && existing.public_key.as_ref() == Some(&key.public_key)
        && existing
            .private_key
            .as_ref()
            .map(AccountPrivateKey::public_key)
            == key.private_key.as_ref().map(AccountPrivateKey::public_key)
        && existing.derivation_path == key.derivation_path
        && same_endpoint(existing.rest_url.as_deref(), url)
}

fn same_endpoint(stored: Option<&str>, expected: &reqwest::Url) -> bool {
    stored.and_then(|s| reqwest::Url::parse(s).ok()).as_ref() == Some(expected)
}

enum RotationOutcome {
    Committed(u64),
    Failed,
    ExpiredUnconfirmed,
}

async fn fetch_rotation_outcome(
    client: &Client,
    r: &PendingRotation,
) -> CliTypedResult<RotationOutcome> {
    let hash = r.hash.to_hex_literal();
    // Network IDs can be reused after a testnet/localnet reset. Even an identical
    // signed transaction can have a receipt on both networks. Check the block
    // observed *before* submission for every outcome, including success/failure.
    let checkpoint = client
        .get_block_by_version_bcs(r.checkpoint_version, false)
        .await
        .map_err(|_| rotation_error(format!(
            "Cannot verify the original chain checkpoint at ledger version {}. Use an endpoint for the original network with retained history; journal retained.",
            r.checkpoint_version,
        )))?;
    if checkpoint.state().chain_id != r.chain_id
        || checkpoint.state().version < r.checkpoint_version
        || !(checkpoint.inner().first_version..=checkpoint.inner().last_version)
            .contains(&r.checkpoint_version)
        || checkpoint.inner().block_hash != r.checkpoint_block_hash
    {
        return Err(rotation_error(
            "Wrong network or chain checkpoint; journal retained",
        ));
    }
    match client.get_transaction_by_hash_bcs(r.hash).await {
        Ok(response) => {
            if response.state().chain_id != r.chain_id {
                return Err(rotation_error("Wrong network; journal retained"));
            }
            match response.into_inner() {
                TransactionData::Pending(_) => Err(rotation_error(format!("Rotation {hash} is still pending. Do not repeat it; retry recover-rotation later."))),
                TransactionData::OnChain(data) => {
                    let aptos_types::transaction::Transaction::UserTransaction(txn) = data.transaction else {
                        return Err(rotation_error("Unexpected transaction type; journal retained"));
                    };
                    if txn.committed_hash() != r.hash || txn.chain_id().id() != r.chain_id || txn.sender() != r.account || data.info.transaction_hash() != r.hash {
                        return Err(rotation_error("Receipt does not match the recorded signed transaction; journal retained"));
                    }
                    if data.info.status().is_success() { Ok(RotationOutcome::Committed(data.version)) }
                    else { Ok(RotationOutcome::Failed) }
                },
            }
        },
        Err(RestError::Api(err)) if err.error.error_code == AptosErrorCode::TransactionNotFound => {
            let unknown = || {
                rotation_error(format!("No confirmed receipt for rotation {hash}. Do not resubmit; retry recover-rotation against the same network with retained history."))
            };
            let s = err.state.as_ref().ok_or_else(unknown)?;
            if s.chain_id != r.chain_id
                || s.timestamp_usecs / 1_000_000 <= r.expires_at_secs
                || s.oldest_ledger_version > r.checkpoint_version
                || s.version < r.checkpoint_version
            {
                return Err(unknown());
            }
            let (account, current) = aptos_cli_common::get_account_with_state(client, r.account)
                .await
                .map_err(|_| unknown())?;
            if current.chain_id != r.chain_id
                || current.version < s.version
                || account.authentication_key != r.old_auth_key
            {
                return Err(unknown());
            }
            Ok(RotationOutcome::ExpiredUnconfirmed)
        },
        Err(_) => Err(rotation_error(format!(
            "Could not confirm rotation {hash} from this endpoint. Journal retained. Do not resubmit."
        ))),
    }
}

impl NewAuthKeyOptions {
    fn load(&self, encoding: EncodingType) -> CliTypedResult<RotationKey> {
        let new_hardware_wallet_options = HardwareWalletOptions {
            derivation_path: self.new_derivation_path.clone(),
            derivation_index: self.new_derivation_index.clone(),
        };
        if let Some(path) = new_hardware_wallet_options.extract_derivation_path()? {
            return Ok(RotationKey {
                public_key: aptos_ledger::get_public_key(&path, false)?.into(),
                private_key: None,
                derivation_path: Some(path),
            });
        }
        let new_private_key = parse_account_private_key(
            encoding,
            self.new_private_key_file.clone(),
            self.new_private_key.clone(),
        )?
        .ok_or_else(|| {
            CliError::CommandArgumentError(
                "Supply the new private key file or Ledger derivation path to save the profile"
                    .to_string(),
            )
        })?;
        Ok(RotationKey {
            public_key: new_private_key.public_key(),
            private_key: Some(new_private_key),
            derivation_path: None,
        })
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

#[cfg(test)]
mod tests {
    use super::*;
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
    fn explicit_endpoint_does_not_inherit_another_networks_metadata() {
        let original = "https://old.example";
        let source = || ProfileConfig {
            network: Some(aptos_cli_common::Network::Testnet),
            faucet_url: Some("https://old-faucet.example".into()),
            rest_url: Some(original.into()),
            ..ProfileConfig::default()
        };
        let key = || {
            let private = AccountPrivateKey::Ed25519(
                aptos_crypto::ed25519::Ed25519PrivateKey::generate(&mut OsRng),
            );
            RotationKey {
                public_key: private.public_key(),
                private_key: Some(private),
                derivation_path: None,
            }
        };
        let override_url = |url| RestOptions::new(Some(reqwest::Url::parse(url).unwrap()), None);
        let same = profile_with_new_key(
            source(),
            key(),
            AccountAddress::ONE,
            &override_url(original),
        );
        assert_eq!(same.network, Some(aptos_cli_common::Network::Testnet));
        assert_eq!(
            same.faucet_url.as_deref(),
            Some("https://old-faucet.example")
        );
        let different = profile_with_new_key(
            source(),
            key(),
            AccountAddress::ONE,
            &override_url("https://other.example"),
        );
        assert_eq!(
            different.rest_url.as_deref(),
            Some("https://other.example/")
        );
        assert!(different.network.is_none() && different.faucet_url.is_none());
    }

    #[test]
    fn only_a_superseded_committed_rotation_can_be_retired() {
        let expected = AuthenticationKey::new([1; 32]);
        let other = AuthenticationKey::new([2; 32]);
        assert_eq!(
            committed_action(expected, expected, false).unwrap(),
            CommittedAction::Save
        );
        assert!(committed_action(expected, expected, true).is_err());
        assert!(committed_action(expected, other, false).is_err());
        assert_eq!(
            committed_action(expected, other, true).unwrap(),
            CommittedAction::RetireSuperseded
        );
    }

    #[test]
    fn recovery_can_check_a_receipt_without_a_key_but_rotation_still_requires_one() {
        assert!(
            RecoverRotation::try_parse_from(["recover-rotation", "--sender-account", "0x1"])
                .is_ok()
        );
        assert!(RecoverRotation::try_parse_from([
            "recover-rotation",
            "--sender-account",
            "0x1",
            "--retire-confirmed",
            "--new-private-key",
            "bad"
        ])
        .is_err());
        assert!(RotateKey::try_parse_from(["rotate-key", "--skip-saving-profile"]).is_err());
        assert!(RotateKey::try_parse_from([
            "rotate-key",
            "--skip-saving-profile",
            "--new-private-key-file",
            "example.test"
        ])
        .is_ok());
    }

    #[test]
    fn same_signer_on_another_or_missing_endpoint_is_not_an_idempotent_recovery() {
        let example = || {
            AccountPrivateKey::from_aip_80_str(
                "ed25519-priv-0x9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            )
            .unwrap()
        };
        let private = example();
        let key = RotationKey {
            public_key: private.public_key(),
            private_key: Some(example()),
            derivation_path: None,
        };
        let url = reqwest::Url::parse("https://expected.example").unwrap();
        let mut existing = ProfileConfig {
            account: Some(AccountAddress::ONE),
            public_key: Some(key.public_key.clone()),
            private_key: Some(private),
            ..ProfileConfig::default()
        };
        assert!(!matches_recovery_target(
            &existing,
            AccountAddress::ONE,
            &key,
            &url
        ));
        existing.rest_url = Some("https://other.example".into());
        assert!(!matches_recovery_target(
            &existing,
            AccountAddress::ONE,
            &key,
            &url
        ));
        existing.rest_url = Some("https://EXPECTED.example:443/".into());
        assert!(matches_recovery_target(
            &existing,
            AccountAddress::ONE,
            &key,
            &url
        ));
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
}
