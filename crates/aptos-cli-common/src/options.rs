// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Common CLI option structs (key input, encoding, gas, REST, profile, prompt)
//! shared by `aptos` and `aptos-move-cli` commands.

use crate::{
    AccountPrivateKey, AccountPublicKey, CliConfig, CliError, CliTypedResult, ConfigSearchMode,
    Network, ProfileConfig, SigningPlan, DEFAULT_EXPIRATION_SECS, DEFAULT_PROFILE,
};
use aptos_crypto::{
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey},
    encoding_type::EncodingType,
    x25519, ValidCryptoMaterialStringExt,
};
use aptos_keygen::KeyGen;
use aptos_rest_client::{AptosBaseUrl, Client};
use aptos_types::transaction::authenticator::AuthenticationKey;
use clap::Parser;
use move_core_types::account_address::AccountAddress;
use serde::Serialize;
use std::{fmt::Display, fs::OpenOptions, path::PathBuf, str::FromStr, time::Duration};

// Custom header value to identify the client
const X_APTOS_CLIENT_VALUE: &str = concat!("aptos-cli/", env!("CARGO_PKG_VERSION"));

// ────────────────────────────────────────────────────────────────────────────
// ReplayProtectionType (from transactions.rs)
// ────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, Default, Parser, PartialEq, clap::ValueEnum)]
pub enum ReplayProtectionType {
    Nonce,
    #[default]
    Seqnum,
}

impl Display for ReplayProtectionType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", match self {
            ReplayProtectionType::Nonce => "nonce",
            ReplayProtectionType::Seqnum => "seqnum",
        })
    }
}

// ────────────────────────────────────────────────────────────────────────────
// ProfileOptions
// ────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Parser)]
pub struct ProfileOptions {
    /// Profile to use from the CLI config
    ///
    /// This will be used to override associated settings such as
    /// the REST URL, the Faucet URL, and the private key arguments.
    ///
    /// Defaults to "default"
    #[clap(long)]
    pub profile: Option<String>,
}

impl ProfileOptions {
    pub fn account_address(&self) -> CliTypedResult<AccountAddress> {
        self.profile()?.resolved_address()
    }

    pub fn derivation_path(&self) -> CliTypedResult<Option<String>> {
        let profile = self.profile()?;
        Ok(profile.derivation_path)
    }

    pub fn public_key(&self) -> CliTypedResult<Ed25519PublicKey> {
        let profile = self.profile()?;
        if profile.authentication.is_some() {
            return Err(CliError::CommandArgumentError(
                "this command requires a legacy Ed25519 public key; use an explicit key or authentication key if supported".into(),
            ));
        }
        if let Some(public_key) = profile.public_key {
            return public_key.try_into_ed25519("This command");
        }

        Err(CliError::ConfigNotFoundError(
            self.profile
                .clone()
                .unwrap_or_else(|| DEFAULT_PROFILE.to_string()),
        ))
    }

    pub fn profile_name(&self) -> Option<&str> {
        self.profile.as_ref().map(|inner| inner.trim())
    }

    pub fn profile(&self) -> CliTypedResult<ProfileConfig> {
        if let Some(profile) =
            CliConfig::load_profile(self.profile_name(), ConfigSearchMode::CurrentDirAndParents)?
        {
            return Ok(profile);
        }

        Err(CliError::ConfigNotFoundError(
            self.profile
                .clone()
                .unwrap_or_else(|| DEFAULT_PROFILE.to_string()),
        ))
    }
}

// ────────────────────────────────────────────────────────────────────────────
// RngArgs
// ────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Parser)]
pub struct RngArgs {
    /// The seed used for key generation, should be a 64 character hex string and only used for testing
    ///
    /// If a predictable random seed is used, the key that is produced will be insecure and easy
    /// to reproduce.  Please do not use this unless sufficient randomness is put into the random
    /// seed.
    #[clap(long)]
    random_seed: Option<String>,
}

impl RngArgs {
    pub fn from_seed(seed: [u8; 32]) -> RngArgs {
        RngArgs {
            random_seed: Some(hex::encode(seed)),
        }
    }

    pub fn from_string_seed(str: &str) -> RngArgs {
        assert!(str.len() < 32);

        let mut seed = [0u8; 32];
        for (i, byte) in str.bytes().enumerate() {
            seed[i] = byte;
        }

        RngArgs {
            random_seed: Some(hex::encode(seed)),
        }
    }

    /// Returns a key generator with the seed if given
    pub fn key_generator(&self) -> CliTypedResult<KeyGen> {
        if let Some(ref seed) = self.random_seed {
            // Strip 0x
            let seed = seed.strip_prefix("0x").unwrap_or(seed);
            let mut seed_slice = [0u8; 32];

            hex::decode_to_slice(seed, &mut seed_slice)?;
            Ok(KeyGen::from_seed(seed_slice))
        } else {
            Ok(KeyGen::from_os_rng())
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// PromptOptions
// ────────────────────────────────────────────────────────────────────────────

/// An insertable option for use with prompts.
#[derive(Clone, Copy, Debug, Default, Parser, PartialEq, Eq)]
pub struct PromptOptions {
    /// Assume yes for all yes/no prompts
    #[clap(short = 'y', long, group = "prompt_options")]
    pub assume_yes: bool,
    /// Assume no for all yes/no prompts
    #[clap(long, group = "prompt_options")]
    pub assume_no: bool,
}

impl PromptOptions {
    pub fn yes() -> Self {
        Self {
            assume_yes: true,
            assume_no: false,
        }
    }

    pub fn no() -> Self {
        Self {
            assume_yes: false,
            assume_no: true,
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// EncodingOptions
// ────────────────────────────────────────────────────────────────────────────

/// An insertable option for use with encodings.
#[derive(Debug, Default, Parser, Clone, Copy)]
pub struct EncodingOptions {
    /// Encoding of data as one of [base64, bcs, hex]
    #[clap(long, default_value_t = EncodingType::Hex)]
    pub encoding: EncodingType,
}

// ────────────────────────────────────────────────────────────────────────────
// AuthenticationKeyInputOptions
// ────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Parser)]
pub struct AuthenticationKeyInputOptions {
    /// Authentication Key file input
    #[clap(long, group = "authentication_key_input", value_parser)]
    auth_key_file: Option<PathBuf>,

    /// Authentication key input
    #[clap(long, group = "authentication_key_input")]
    auth_key: Option<String>,
}

impl AuthenticationKeyInputOptions {
    pub fn extract_auth_key(
        &self,
        encoding: EncodingType,
    ) -> CliTypedResult<Option<AuthenticationKey>> {
        if let Some(ref file) = self.auth_key_file {
            Ok(Some(encoding.load_key("--auth-key-file", file.as_path())?))
        } else if let Some(ref key) = self.auth_key {
            let key = key.as_bytes().to_vec();
            Ok(Some(encoding.decode_key("--auth-key", key)?))
        } else {
            Ok(None)
        }
    }

    pub fn from_public_key(key: &Ed25519PublicKey) -> AuthenticationKeyInputOptions {
        let auth_key = AuthenticationKey::ed25519(key);
        AuthenticationKeyInputOptions {
            auth_key: Some(auth_key.to_encoded_string().unwrap()),
            auth_key_file: None,
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// ExtractEd25519PublicKey trait
// ────────────────────────────────────────────────────────────────────────────

pub trait ExtractEd25519PublicKey {
    fn extract_public_key(
        &self,
        encoding: EncodingType,
        profile: &ProfileOptions,
    ) -> CliTypedResult<Ed25519PublicKey>;
}

// ────────────────────────────────────────────────────────────────────────────
// PublicKeyInputOptions
// ────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Parser)]
pub struct PublicKeyInputOptions {
    /// Ed25519 Public key input file name
    ///
    /// Mutually exclusive with `--public-key`
    #[clap(long, group = "public_key_input", value_parser)]
    public_key_file: Option<PathBuf>,
    /// Ed25519 Public key encoded in a type as shown in `encoding`
    ///
    /// Mutually exclusive with `--public-key-file`
    #[clap(long, group = "public_key_input")]
    public_key: Option<String>,
}

impl PublicKeyInputOptions {
    pub fn from_key(key: &Ed25519PublicKey) -> PublicKeyInputOptions {
        PublicKeyInputOptions {
            public_key: Some(key.to_encoded_string().unwrap()),
            public_key_file: None,
        }
    }
}

impl ExtractEd25519PublicKey for PublicKeyInputOptions {
    fn extract_public_key(
        &self,
        encoding: EncodingType,
        profile: &ProfileOptions,
    ) -> CliTypedResult<Ed25519PublicKey> {
        if let Some(ref file) = self.public_key_file {
            Ok(encoding.load_key("--public-key-file", file.as_path())?)
        } else if let Some(ref key) = self.public_key {
            let key = key.as_bytes().to_vec();
            Ok(encoding.decode_key("--public-key", key)?)
        } else if let Some(Some(public_key)) = CliConfig::load_profile(
            profile.profile_name(),
            ConfigSearchMode::CurrentDirAndParents,
        )?
        .map(|p| p.public_key)
        {
            public_key.try_into_ed25519("This command")
        } else {
            Err(CliError::CommandArgumentError(
                "One of ['--public-key', '--public-key-file', '--profile'] must be used"
                    .to_string(),
            ))
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// ParseEd25519PrivateKey trait
// ────────────────────────────────────────────────────────────────────────────

pub trait ParseEd25519PrivateKey {
    fn parse_private_key(
        &self,
        encoding: EncodingType,
        private_key_file: Option<PathBuf>,
        private_key: Option<String>,
    ) -> CliTypedResult<Option<Ed25519PrivateKey>> {
        parse_account_private_key(encoding, private_key_file, private_key)?
            .map(|key| key.try_into_ed25519("This command"))
            .transpose()
    }
}

/// Parses a private key from a file or a string, typed by its AIP-80 prefix.
pub fn parse_account_private_key(
    encoding: EncodingType,
    private_key_file: Option<PathBuf>,
    private_key: Option<String>,
) -> CliTypedResult<Option<AccountPrivateKey>> {
    if let Some(ref file) = private_key_file {
        let key = crate::read_from_file(file)?;
        Ok(Some(AccountPrivateKey::decode(
            encoding,
            "--private-key-file",
            key,
        )?))
    } else if let Some(ref key) = private_key {
        let key = crate::strip_private_key_prefix(key)?.as_bytes().to_vec();
        Ok(Some(AccountPrivateKey::decode(
            encoding,
            "--private-key",
            key,
        )?))
    } else {
        Ok(None)
    }
}

// ────────────────────────────────────────────────────────────────────────────
// HardwareWalletOptions
// ────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Parser)]
pub struct HardwareWalletOptions {
    /// BIP44 derivation path of hardware wallet account, e.g. `m/44'/637'/0'/0'/0'`
    ///
    /// Note you may need to escape single quotes in your shell, for example
    /// `m/44'/637'/0'/0'/0'` would be `m/44\'/637\'/0\'/0\'/0\'`
    #[clap(long, conflicts_with = "derivation_index")]
    pub derivation_path: Option<String>,

    /// BIP44 account index of hardware wallet account, e.g. `0`
    ///
    /// Given index `n` maps to BIP44 derivation path `m/44'/637'/n'/0'/0`
    #[clap(long, conflicts_with = "derivation_path")]
    pub derivation_index: Option<String>,
}

impl HardwareWalletOptions {
    pub fn extract_derivation_path(&self) -> CliTypedResult<Option<String>> {
        if let Some(derivation_path) = &self.derivation_path {
            Ok(Some(derivation_path.clone()))
        } else if let Some(derivation_index) = &self.derivation_index {
            let derivation_path = format!("m/44'/637'/{}'/0'/0'", derivation_index);
            Ok(Some(derivation_path))
        } else {
            Ok(None)
        }
    }

    pub fn is_hardware_wallet(&self) -> bool {
        self.derivation_path.is_some() || self.derivation_index.is_some()
    }
}

// ────────────────────────────────────────────────────────────────────────────
// PrivateKeyInputOptions
// ────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Parser)]
pub struct PrivateKeyInputOptions {
    /// Signing private key file path
    ///
    /// Encoded with type from `--encoding`
    /// Mutually exclusive with `--private-key`
    #[clap(long, group = "private_key_input", value_parser)]
    pub private_key_file: Option<PathBuf>,
    /// Signing private key
    ///
    /// Encoded with type from `--encoding`
    /// Mutually exclusive with `--private-key-file`
    #[clap(long, group = "private_key_input")]
    pub private_key: Option<String>,
}

impl ParseEd25519PrivateKey for PrivateKeyInputOptions {}

/// The profile (and its endpoints) loaded once for a transaction command.
pub struct ResolvedAccount {
    profile: ProfileConfig,
    address: AccountAddress,
}

impl ResolvedAccount {
    pub fn address(&self) -> AccountAddress {
        self.address
    }

    pub fn signing_plan(&self) -> CliTypedResult<SigningPlan<'_>> {
        self.profile.signing_plan(self.address)
    }

    pub fn rest_client(&self, options: &RestOptions) -> CliTypedResult<Client> {
        let url = options.url.clone().map(Ok).unwrap_or_else(|| {
            let url = self.profile.rest_url.as_deref().ok_or_else(|| {
                CliError::CommandArgumentError(
                    "No rest url given; use --url or a profile with rest_url".into(),
                )
            })?;
            reqwest::Url::parse(url)
                .map_err(|err| CliError::UnableToParse("Rest URL", err.to_string()))
        })?;
        options.client_from_url(url)
    }

    pub fn network(&self, options: &RestOptions) -> Option<Network> {
        if options.url.is_none() {
            if let Some(network) = self.profile.network {
                return Some(network);
            }
        }
        let url = options
            .url
            .as_ref()
            .map(|url| url.as_str())
            .or(self.profile.rest_url.as_deref())?;
        if url.contains("mainnet") {
            Some(Network::Mainnet)
        } else if url.contains("testnet") {
            Some(Network::Testnet)
        } else if url.contains("devnet") {
            Some(Network::Devnet)
        } else if url.contains("localhost") || url.contains("127.0.0.1") {
            Some(Network::Local)
        } else {
            None
        }
    }
}

impl PrivateKeyInputOptions {
    pub fn from_private_key(private_key: &Ed25519PrivateKey) -> CliTypedResult<Self> {
        Ok(PrivateKeyInputOptions {
            private_key: Some(
                private_key
                    .to_encoded_string()
                    .map_err(|err| CliError::UnexpectedError(err.to_string()))?,
            ),
            private_key_file: None,
        })
    }

    pub fn from_x25519_private_key(private_key: &x25519::PrivateKey) -> CliTypedResult<Self> {
        Ok(PrivateKeyInputOptions {
            private_key: Some(
                private_key
                    .to_encoded_string()
                    .map_err(|err| CliError::UnexpectedError(err.to_string()))?,
            ),
            private_key_file: None,
        })
    }

    pub fn from_file(file: PathBuf) -> Self {
        PrivateKeyInputOptions {
            private_key: None,
            private_key_file: Some(file),
        }
    }

    pub fn has_key_or_file(&self) -> bool {
        self.private_key.is_some() || self.private_key_file.is_some()
    }

    /// Resolve address, authentication, and signing material from one profile snapshot.
    /// CLI key overrides keep their legacy semantics; an explicitly named modern
    /// profile cannot be silently downgraded to a different key or sender.
    pub fn resolve_account(
        &self,
        encoding: EncodingType,
        profile_options: &ProfileOptions,
        sender: Option<AccountAddress>,
        allow_missing_profile: bool,
    ) -> CliTypedResult<ResolvedAccount> {
        let cli_key = self.extract_private_key_cli(encoding)?;
        // Explicit raw key plus explicit endpoint or session is self-contained.
        // Historically these flags worked without an initialized profile.
        let independent = cli_key.is_some() && allow_missing_profile;
        if independent && profile_options.profile_name().is_none() {
            // The caller supplied the identity and execution endpoint (or
            // session). Do not depend on an unrelated implicit default.
            return Self::resolve_loaded_account(cli_key, None, false, sender);
        }
        let profile = match CliConfig::load(ConfigSearchMode::CurrentDirAndParents) {
            Ok(mut config) => {
                let name = profile_options.profile_name().unwrap_or(DEFAULT_PROFILE);
                let selected = config.take_profile(name)?;
                if selected.is_none() && profile_options.profile_name().is_some() && !independent {
                    return Err(CliError::CommandArgumentError(format!(
                        "Profile {name} not found"
                    )));
                }
                selected
            },
            Err(CliError::ConfigNotFoundError(_)) if independent => None,
            Err(err) => return Err(err),
        };
        Self::resolve_loaded_account(
            cli_key,
            profile,
            profile_options.profile_name().is_some(),
            sender,
        )
    }

    fn resolve_loaded_account(
        cli_key: Option<AccountPrivateKey>,
        profile: Option<ProfileConfig>,
        explicitly_named: bool,
        sender: Option<AccountAddress>,
    ) -> CliTypedResult<ResolvedAccount> {
        let mut profile = profile.unwrap_or_default();
        let address = if let Some(key) = cli_key {
            if explicitly_named && profile.authentication.is_some() {
                return Err(CliError::CommandArgumentError(
                    "cannot combine a private-key override with explicit profile authentication"
                        .into(),
                ));
            }
            let public_key = key.public_key();
            let address = sender.unwrap_or_else(|| public_key.account_address());
            // Preserve endpoints/settings of the selected profile, not its unrelated identity.
            profile.account = Some(address);
            profile.authentication = None;
            profile.signers.clear();
            profile.derivation_path = None;
            profile.public_key = Some(public_key);
            profile.private_key = Some(key);
            address
        } else {
            if profile.authentication.is_some() && sender.is_some() && sender != profile.account {
                return Err(CliError::CommandArgumentError(
                    "sender does not match the explicit profile account".into(),
                ));
            }
            match sender {
                Some(address) => address,
                None => profile.resolved_address()?,
            }
        };
        Ok(ResolvedAccount { profile, address })
    }

    /// Extract public key from CLI args with fallback to config
    /// This will first try to extract public key from private_key from CLI args
    /// With fallback to profile
    /// NOTE: Use this function instead of 'extract_private_key_and_address' if this is HardwareWallet profile
    /// HardwareWallet profile does not have private key in config
    pub fn extract_public_key_and_address(
        &self,
        encoding: EncodingType,
        profile: &ProfileOptions,
        maybe_address: Option<AccountAddress>,
    ) -> CliTypedResult<(AccountPublicKey, AccountAddress)> {
        // Order of operations
        // 1. CLI inputs
        // 2. Profile
        // 3. Derived
        if let Some(private_key) = self.extract_private_key_cli(encoding)? {
            // If we use the CLI inputs, then we should derive or use the address from the input
            if let Some(address) = maybe_address {
                Ok((private_key.public_key(), address))
            } else {
                let address = private_key.public_key().account_address();
                Ok((private_key.public_key(), address))
            }
        } else if let Some((Some(public_key), maybe_config_address)) = CliConfig::load_profile(
            profile.profile_name(),
            ConfigSearchMode::CurrentDirAndParents,
        )?
        .map(|p| (p.public_key, p.account))
        {
            match (maybe_address, maybe_config_address) {
                (Some(address), _) => Ok((public_key, address)),
                (_, Some(address)) => Ok((public_key, address)),
                (None, None) => {
                    let address = public_key.account_address();
                    Ok((public_key, address))
                },
            }
        } else {
            Err(CliError::CommandArgumentError(
                "One of ['--private-key', '--private-key-file'], or ['public_key'] must present in profile".to_string(),
            ))
        }
    }

    /// Extract an address without requiring a locally held signing key.
    pub fn extract_address(
        &self,
        encoding: EncodingType,
        profile: &ProfileOptions,
        maybe_address: Option<AccountAddress>,
    ) -> CliTypedResult<AccountAddress> {
        if let Some(address) = maybe_address {
            return Ok(address);
        }
        if let Some(key) = self.extract_private_key_cli(encoding)? {
            return Ok(key.public_key().account_address());
        }
        profile.profile()?.resolved_address()
    }

    /// Extract private key from CLI args with fallback to config
    pub fn extract_private_key_and_address(
        &self,
        encoding: EncodingType,
        profile: &ProfileOptions,
        maybe_address: Option<AccountAddress>,
    ) -> CliTypedResult<(AccountPrivateKey, AccountAddress)> {
        // Order of operations
        // 1. CLI inputs
        // 2. Profile
        // 3. Derived
        if let Some(key) = self.extract_private_key_cli(encoding)? {
            // If we use the CLI inputs, then we should derive or use the address from the input
            if let Some(address) = maybe_address {
                Ok((key, address))
            } else {
                let address = key.public_key().account_address();
                Ok((key, address))
            }
        } else if let Some((Some(key), maybe_config_address)) = CliConfig::load_profile(
            profile.profile_name(),
            ConfigSearchMode::CurrentDirAndParents,
        )?
        .map(|p| (p.private_key, p.account))
        {
            match (maybe_address, maybe_config_address) {
                (Some(address), _) => Ok((key, address)),
                (_, Some(address)) => Ok((key, address)),
                (None, None) => {
                    let address = key.public_key().account_address();
                    Ok((key, address))
                },
            }
        } else {
            Err(CliError::CommandArgumentError(
                "One of ['--private-key', '--private-key-file'] must be used".to_string(),
            ))
        }
    }

    /// Extract private key from CLI args with fallback to config
    pub fn extract_private_key(
        &self,
        encoding: EncodingType,
        profile: &ProfileOptions,
    ) -> CliTypedResult<AccountPrivateKey> {
        if let Some(key) = self.extract_private_key_cli(encoding)? {
            Ok(key)
        } else if let Some(Some(private_key)) = CliConfig::load_profile(
            profile.profile_name(),
            ConfigSearchMode::CurrentDirAndParents,
        )?
        .map(|p| p.private_key)
        {
            Ok(private_key)
        } else {
            Err(CliError::CommandArgumentError(
                "One of ['--private-key', '--private-key-file'] must be used".to_string(),
            ))
        }
    }

    /// Extract private key from CLI args
    pub fn extract_private_key_cli(
        &self,
        encoding: EncodingType,
    ) -> CliTypedResult<Option<AccountPrivateKey>> {
        parse_account_private_key(
            encoding,
            self.private_key_file.clone(),
            self.private_key.clone(),
        )
    }

    pub fn extract_private_key_input_from_cli_args(&self) -> CliTypedResult<Vec<u8>> {
        if let Some(ref file) = self.private_key_file {
            crate::read_from_file(file)
        } else if let Some(ref key) = self.private_key {
            Ok(crate::strip_private_key_prefix(key)?.as_bytes().to_vec())
        } else {
            Err(CliError::CommandArgumentError(
                "No --private-key or --private-key-file provided".to_string(),
            ))
        }
    }
}

// Extract the public key by deriving private key, fall back to public key from profile
// Order of operations
// 1. Get the private key (either from CLI input or profile), and derive the public key from it
// 2. Else get the public key directly from the config profile
// 3. Else error
impl ExtractEd25519PublicKey for PrivateKeyInputOptions {
    fn extract_public_key(
        &self,
        encoding: EncodingType,
        profile: &ProfileOptions,
    ) -> CliTypedResult<Ed25519PublicKey> {
        // 1. Get the private key, and derive the public key
        let private_key = if let Some(key) = self.extract_private_key_cli(encoding)? {
            Some(key)
        } else if let Some(Some(private_key)) = CliConfig::load_profile(
            profile.profile_name(),
            ConfigSearchMode::CurrentDirAndParents,
        )?
        .map(|p| p.private_key)
        {
            Some(private_key)
        } else {
            None
        };

        // 2. Get the public key from the config profile
        // 3. Else error
        if let Some(key) = private_key {
            key.public_key().try_into_ed25519("This command")
        } else if let Some(Some(public_key)) = CliConfig::load_profile(
            profile.profile_name(),
            ConfigSearchMode::CurrentDirAndParents,
        )?
        .map(|p| p.public_key)
        {
            public_key.try_into_ed25519("This command")
        } else {
            Err(CliError::CommandArgumentError(
                "Unable to extract public key from Private Key input nor Profile".to_string(),
            ))
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// account_address_from_public_key / account_address_from_auth_key
// ────────────────────────────────────────────────────────────────────────────

pub fn account_address_from_public_key(public_key: &Ed25519PublicKey) -> AccountAddress {
    let auth_key = AuthenticationKey::ed25519(public_key);
    account_address_from_auth_key(&auth_key)
}

pub fn account_address_from_auth_key(auth_key: &AuthenticationKey) -> AccountAddress {
    AccountAddress::new(*auth_key.account_address())
}

// ────────────────────────────────────────────────────────────────────────────
// SaveFile
// ────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Parser, Clone)]
pub struct SaveFile {
    /// Output file path
    #[clap(long, value_parser)]
    pub output_file: PathBuf,

    #[clap(flatten)]
    pub prompt_options: PromptOptions,
}

impl SaveFile {
    /// Check if the `output_file` exists already
    pub fn check_file(&self) -> CliTypedResult<()> {
        crate::check_if_file_exists(self.output_file.as_path(), self.prompt_options)
    }

    /// Save to the `output_file`
    pub fn save_to_file(&self, name: &str, bytes: &[u8]) -> CliTypedResult<()> {
        crate::write_to_file(self.output_file.as_path(), name, bytes)
    }

    /// Save to the `output_file` with restricted permissions (mode 0600). On Unix, an existing
    /// file is set to mode 0600 before it is overwritten, as `OpenOptions::mode` only sets the
    /// mode of a file that it creates.
    pub fn save_to_file_confidential(&self, name: &str, bytes: &[u8]) -> CliTypedResult<()> {
        let mut opts = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            opts.mode(0o600);
            let user_only = std::fs::Permissions::from_mode(0o600);
            if let Err(e) = std::fs::set_permissions(self.output_file.as_path(), user_only) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(CliError::IO(name.to_string(), e));
                }
            }
        }
        crate::write_to_file_with_opts(self.output_file.as_path(), name, bytes, &mut opts)
    }
}

// ────────────────────────────────────────────────────────────────────────────
// RestOptions
// ────────────────────────────────────────────────────────────────────────────

/// Options specific to using the Rest endpoint
#[derive(Debug, Parser)]
pub struct RestOptions {
    /// URL to the REST API for the network
    ///
    /// Defaults to the URL in the `default` profile
    #[clap(long)]
    pub url: Option<reqwest::Url>,

    /// Connection timeout in seconds, used for the REST API endpoint
    #[clap(long, default_value_t = DEFAULT_EXPIRATION_SECS, alias = "connection-timeout-s")]
    pub connection_timeout_secs: u64,

    /// Key to use for ratelimiting purposes with the node API. This value will be used
    /// as `Authorization: Bearer <key>`. You may also set this with the NODE_API_KEY
    /// environment variable.
    #[clap(long, env)]
    pub node_api_key: Option<String>,
}

impl Default for RestOptions {
    fn default() -> Self {
        Self {
            url: None,
            connection_timeout_secs: DEFAULT_EXPIRATION_SECS,
            node_api_key: None,
        }
    }
}

impl RestOptions {
    pub fn new(url: Option<reqwest::Url>, connection_timeout_secs: Option<u64>) -> Self {
        RestOptions {
            url,
            connection_timeout_secs: connection_timeout_secs.unwrap_or(DEFAULT_EXPIRATION_SECS),
            node_api_key: None,
        }
    }

    /// Retrieve the URL from the profile or the command line
    pub fn url(&self, profile: &ProfileOptions) -> CliTypedResult<reqwest::Url> {
        if let Some(ref url) = self.url {
            Ok(url.clone())
        } else if let Some(Some(url)) = CliConfig::load_profile(
            profile.profile_name(),
            ConfigSearchMode::CurrentDirAndParents,
        )?
        .map(|p| p.rest_url)
        {
            reqwest::Url::parse(&url)
                .map_err(|err| CliError::UnableToParse("Rest URL", err.to_string()))
        } else {
            Err(CliError::CommandArgumentError("No rest url given.  Please add --url or add a rest_url to the .aptos/config.yaml for the current profile".to_string()))
        }
    }

    pub fn client(&self, profile: &ProfileOptions) -> CliTypedResult<Client> {
        self.client_from_url(self.url(profile)?)
    }

    fn client_from_url(&self, url: reqwest::Url) -> CliTypedResult<Client> {
        let mut client = Client::builder(AptosBaseUrl::Custom(url))
            .timeout(Duration::from_secs(self.connection_timeout_secs))
            .header(aptos_api_types::X_APTOS_CLIENT, X_APTOS_CLIENT_VALUE)?;
        if let Some(node_api_key) = &self.node_api_key {
            client = client.api_key(node_api_key)?;
        }
        Ok(client.build())
    }
}

// ────────────────────────────────────────────────────────────────────────────
// AccountAddressWrapper
// ────────────────────────────────────────────────────────────────────────────

/// A wrapper around `AccountAddress` to be more flexible from strings than AccountAddress
#[derive(Clone, Copy, Debug)]
pub struct AccountAddressWrapper {
    pub account_address: AccountAddress,
}

impl FromStr for AccountAddressWrapper {
    type Err = CliError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(AccountAddressWrapper {
            account_address: load_account_arg(s)?,
        })
    }
}

// ────────────────────────────────────────────────────────────────────────────
// load_account_arg
// ────────────────────────────────────────────────────────────────────────────

/// Loads an account arg and allows for naming based on profiles
pub fn load_account_arg(str: &str) -> Result<AccountAddress, CliError> {
    if let Ok(account_address) = AccountAddress::from_str(str) {
        return Ok(account_address);
    }
    CliConfig::load_profile(Some(str), ConfigSearchMode::CurrentDirAndParents)?
        .ok_or_else(|| CliError::CommandArgumentError("account profile not found".into()))?
        .resolved_address()
}

// ────────────────────────────────────────────────────────────────────────────
// MoveManifestAccountWrapper / load_manifest_account_arg
// ────────────────────────────────────────────────────────────────────────────

/// A wrapper around `AccountAddress` to allow for "_"
#[derive(Clone, Copy, Debug)]
pub struct MoveManifestAccountWrapper {
    pub account_address: Option<AccountAddress>,
}

impl FromStr for MoveManifestAccountWrapper {
    type Err = CliError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(MoveManifestAccountWrapper {
            account_address: load_manifest_account_arg(s)?,
        })
    }
}

/// Loads an account arg and allows for naming based on profiles and "_"
pub fn load_manifest_account_arg(str: &str) -> Result<Option<AccountAddress>, CliError> {
    if str == "_" {
        Ok(None)
    } else {
        load_account_arg(str).map(Some)
    }
}

// ────────────────────────────────────────────────────────────────────────────
// FaucetOptions
// ────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Parser)]
pub struct FaucetOptions {
    /// URL for the faucet endpoint e.g. `https://faucet.devnet.aptoslabs.com`
    #[clap(long)]
    pub faucet_url: Option<reqwest::Url>,

    /// Auth token to bypass faucet ratelimits. You can also set this as an environment
    /// variable with FAUCET_AUTH_TOKEN.
    #[clap(long, env)]
    pub faucet_auth_token: Option<String>,
}

impl FaucetOptions {
    pub fn new(faucet_url: Option<reqwest::Url>, faucet_auth_token: Option<String>) -> Self {
        FaucetOptions {
            faucet_url,
            faucet_auth_token,
        }
    }

    pub fn faucet_url(&self, profile_options: &ProfileOptions) -> CliTypedResult<reqwest::Url> {
        if let Some(ref faucet_url) = self.faucet_url {
            return Ok(faucet_url.clone());
        }
        let profile = CliConfig::load_profile(
            profile_options.profile_name(),
            ConfigSearchMode::CurrentDirAndParents,
        )?;
        let profile = match profile {
            Some(profile) => profile,
            None => {
                return Err(CliError::CommandArgumentError(format!(
                    "Profile \"{}\" not found.",
                    profile_options.profile_name().unwrap_or(DEFAULT_PROFILE)
                )))
            },
        };

        match profile.faucet_url {
            Some(url) => reqwest::Url::parse(&url)
                .map_err(|err| CliError::UnableToParse("config faucet_url", err.to_string())),
            None => match profile.network {
                Some(Network::Mainnet) => {
                    Err(CliError::CommandArgumentError("There is no faucet for mainnet. Please create and fund the account by transferring funds from another account. If you are confident you want to use a faucet, set --faucet-url or add a faucet URL to .aptos/config.yaml for the current profile".to_string()))
                },
                Some(Network::Testnet) => {
                    Err(CliError::CommandArgumentError(format!("To get testnet APT you must visit {}. If you are confident you want to use a faucet programmatically, set --faucet-url or add a faucet URL to .aptos/config.yaml for the current profile", get_mint_site_url(None))))
                },
                _ => {
                    Err(CliError::CommandArgumentError("No faucet given. Please set --faucet-url or add a faucet URL to .aptos/config.yaml for the current profile".to_string()))
                },
            },
        }
    }

    /// Fund an account with the faucet.
    pub async fn fund_account(
        &self,
        rest_client: Client,
        profile: &ProfileOptions,
        num_octas: u64,
        address: AccountAddress,
    ) -> CliTypedResult<()> {
        crate::fund_account(
            rest_client,
            self.faucet_url(profile)?,
            self.faucet_auth_token.as_deref(),
            address,
            num_octas,
        )
        .await
    }
}

// ────────────────────────────────────────────────────────────────────────────
// GasOptions
// ────────────────────────────────────────────────────────────────────────────

/// Gas price options for manipulating how to prioritize transactions
#[derive(Debug, Clone, Eq, Parser, PartialEq)]
pub struct GasOptions {
    /// Gas multiplier per unit of gas
    ///
    /// The amount of Octas (10^-8 APT) used for a transaction is equal
    /// to (gas unit price * gas used).  The gas_unit_price can
    /// be used as a multiplier for the amount of Octas willing
    /// to be paid for a transaction.  This will prioritize the
    /// transaction with a higher gas unit price.
    ///
    /// Without a value, it will determine the price based on the current estimated price
    #[clap(long)]
    pub gas_unit_price: Option<u64>,
    /// Maximum amount of gas units to be used to send this transaction
    ///
    /// The maximum amount of gas units willing to pay for the transaction.
    /// This is the (max gas in Octas / gas unit price).
    ///
    /// For example if I wanted to pay a maximum of 100 Octas, I may have the
    /// max gas set to 100 if the gas unit price is 1.  If I want it to have a
    /// gas unit price of 2, the max gas would need to be 50 to still only have
    /// a maximum price of 100 Octas.
    ///
    /// Without a value, it will determine the price based on simulating the current transaction
    #[clap(long)]
    pub max_gas: Option<u64>,
    /// Number of seconds to expire the transaction
    ///
    /// This is the number of seconds from the current local computer time.
    #[clap(long, default_value_t = DEFAULT_EXPIRATION_SECS)]
    pub expiration_secs: u64,
}

impl Default for GasOptions {
    fn default() -> Self {
        GasOptions {
            gas_unit_price: None,
            max_gas: None,
            expiration_secs: DEFAULT_EXPIRATION_SECS,
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// AccountType
// ────────────────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub enum AccountType {
    Local,
    HardwareWallet,
}

// ────────────────────────────────────────────────────────────────────────────
// TransactionOptions
// ────────────────────────────────────────────────────────────────────────────

/// Common options for interacting with an account for a validator
#[derive(Debug, Default, Parser)]
pub struct TransactionOptions {
    /// Sender account address
    ///
    /// This allows you to override the account address from the derived account address
    /// in the event that the authentication key was rotated or for a resource account
    #[clap(long, value_parser = crate::load_account_arg)]
    pub sender_account: Option<AccountAddress>,

    #[clap(flatten)]
    pub private_key_options: PrivateKeyInputOptions,
    #[clap(flatten)]
    pub encoding_options: EncodingOptions,
    #[clap(flatten)]
    pub profile_options: ProfileOptions,
    #[clap(flatten)]
    pub rest_options: RestOptions,
    #[clap(flatten)]
    pub gas_options: GasOptions,
    #[clap(flatten)]
    pub prompt_options: PromptOptions,

    /// If this option is set, simulate the transaction locally.
    #[clap(long)]
    pub local: bool,

    /// If this option is set, benchmark the transaction locally.
    #[clap(long)]
    pub benchmark: bool,

    /// If this option is set, simulate the transaction locally using the debugger and generate
    /// flamegraphs that reflect the gas usage.
    #[clap(long)]
    pub profile_gas: bool,

    /// If set, fold the call graph by unique stack traces before generating the gas profile report.
    /// This helps reduce the size of large reports by aggregating identical call paths.
    #[clap(long, requires("profile_gas"))]
    pub fold_unique_stack: bool,

    /// If set, bypass the gas profiler's internal consistency check. The check failing
    /// indicates a bug in the gas profiler itself; use this flag to still produce a
    /// (possibly incomplete) gas report instead of aborting.
    #[clap(long, requires("profile_gas"))]
    pub skip_gas_profiler_consistency_check: bool,

    /// If this option is set, simulate the transaction using a local session.
    #[clap(long)]
    pub session: Option<PathBuf>,

    /// Replay protection mechanism to use when generating the transaction.
    ///
    /// When "nonce" is chosen, the transaction will be an orderless transaction and contains a replay protection nonce.
    ///
    /// When "seqnum" is chosen, the transaction will contain a sequence number that matches with the sender's onchain sequence number.
    #[clap(long, default_value_t = ReplayProtectionType::Seqnum)]
    pub replay_protection_type: ReplayProtectionType,
}

impl TransactionOptions {
    /// Builds a rest client
    pub fn rest_client(&self) -> CliTypedResult<Client> {
        self.rest_options.client(&self.profile_options)
    }

    pub fn resolve_account(&self) -> CliTypedResult<ResolvedAccount> {
        self.private_key_options.resolve_account(
            self.encoding_options.encoding,
            &self.profile_options,
            self.sender_account,
            self.rest_options.url.is_some() || self.session.is_some(),
        )
    }

    /// Legacy classification retained for callers; transaction commands use SigningPlan.
    pub fn get_transaction_account_type(&self) -> CliTypedResult<AccountType> {
        let account = self.resolve_account()?;
        let plan = account.signing_plan()?;
        Ok(if plan.legacy_ledger().is_some() {
            AccountType::HardwareWallet
        } else {
            AccountType::Local
        })
    }

    /// Retrieves the private key and the associated address
    /// TODO: Cache this information
    pub fn get_key_and_address(&self) -> CliTypedResult<(AccountPrivateKey, AccountAddress)> {
        self.private_key_options.extract_private_key_and_address(
            self.encoding_options.encoding,
            &self.profile_options,
            self.sender_account,
        )
    }

    pub fn get_public_key_and_address(&self) -> CliTypedResult<(AccountPublicKey, AccountAddress)> {
        self.private_key_options.extract_public_key_and_address(
            self.encoding_options.encoding,
            &self.profile_options,
            self.sender_account,
        )
    }

    pub fn sender_address(&self) -> CliTypedResult<AccountAddress> {
        // Preflight reads and construction must use the same sender selection as submission.
        // In particular, an explicit profile must reject conflicting overrides before a
        // command can silently return success from an empty pool lookup.
        Ok(self.resolve_account()?.address())
    }

    pub fn get_public_key(&self) -> CliTypedResult<Ed25519PublicKey> {
        self.private_key_options
            .extract_public_key(self.encoding_options.encoding, &self.profile_options)
    }
}

// ────────────────────────────────────────────────────────────────────────────
// OptionalPoolAddressArgs / PoolAddressArgs
// ────────────────────────────────────────────────────────────────────────────

#[derive(Parser)]
pub struct OptionalPoolAddressArgs {
    /// Address of the Staking pool
    ///
    /// Defaults to the profile's `AccountAddress`
    #[clap(long, value_parser = crate::load_account_arg)]
    pub pool_address: Option<AccountAddress>,
}

#[derive(Parser)]
pub struct PoolAddressArgs {
    /// Address of the Staking pool
    #[clap(long, value_parser = crate::load_account_arg)]
    pub pool_address: AccountAddress,
}

// ────────────────────────────────────────────────────────────────────────────
// MultisigAccount / MultisigAccountWithSequenceNumber
// ────────────────────────────────────────────────────────────────────────────

/// Common options for interactions with a multisig account.
#[derive(Clone, Debug, Parser, Serialize)]
pub struct MultisigAccount {
    /// The address of the multisig account to interact with
    #[clap(long, value_parser = crate::load_account_arg)]
    pub multisig_address: AccountAddress,
}

#[derive(Clone, Debug, Parser, Serialize)]
pub struct MultisigAccountWithSequenceNumber {
    #[clap(flatten)]
    pub multisig_account: MultisigAccount,
    /// Multisig account sequence number to interact with
    #[clap(long)]
    pub sequence_number: u64,
}

// ────────────────────────────────────────────────────────────────────────────
// get_mint_site_url
// ────────────────────────────────────────────────────────────────────────────

/// For minting testnet APT.
pub fn get_mint_site_url(address: Option<AccountAddress>) -> String {
    let params = match address {
        Some(address) => format!("?address={}", address.to_standard_string()),
        None => "".to_string(),
    };
    format!("https://aptos.dev/network/faucet{}", params)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_crypto::ed25519::Ed25519PrivateKey;
    #[cfg(unix)]
    use std::{os::unix::fs::PermissionsExt, path::Path};

    #[test]
    fn profile_account_address_prefers_the_saved_account() {
        let key_bytes = KeyGen::from_os_rng()
            .generate_ed25519_private_key()
            .to_bytes();
        let private_key =
            || AccountPrivateKey::from(Ed25519PrivateKey::try_from(&key_bytes[..]).unwrap());
        let derived = private_key().public_key().account_address();
        let rotated = AccountAddress::from_hex_literal("0xcafe").unwrap();

        let profile = |account, private_key: Option<AccountPrivateKey>| ProfileConfig {
            account,
            private_key,
            ..Default::default()
        };
        assert_eq!(
            profile(Some(rotated), Some(private_key()))
                .resolved_address()
                .ok(),
            Some(rotated)
        );
        assert_eq!(
            profile(None, Some(private_key())).resolved_address().ok(),
            Some(derived)
        );
        assert_eq!(
            profile(Some(rotated), None).resolved_address().ok(),
            Some(rotated)
        );
        assert_eq!(profile(None, None).resolved_address().ok(), None);
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn confidential_file_has_mode_0600_when_created_or_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let save_file = SaveFile {
            output_file: dir.path().join("key"),
            prompt_options: PromptOptions::yes(),
        };
        let path = save_file.output_file.as_path();

        save_file
            .save_to_file_confidential("key", b"first")
            .unwrap();
        assert_eq!(mode(path), 0o600);

        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
        save_file
            .save_to_file_confidential("key", b"second")
            .unwrap();
        assert_eq!(mode(path), 0o600);
        assert_eq!(std::fs::read(path).unwrap(), b"second");
    }
}

// Subprocess fixtures isolate HOME; Windows uses an OS-known profile folder.
#[cfg(all(test, unix))]
mod resolved_account_tests {
    use super::*;
    use aptos_types::{
        chain_id::ChainId,
        transaction::{RawTransaction, Script},
    };
    use std::{fs, process::Command};

    fn fixture_transaction(address: AccountAddress) -> RawTransaction {
        RawTransaction::new_script(
            address,
            0,
            Script::new(vec![], vec![], vec![]),
            1000,
            100,
            1_000_000,
            ChainId::test(),
        )
    }

    #[test]
    fn command_options_before_and_after_upgrade() {
        // Never change the test runner's CWD/HOME; these are global to all tests.
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let work = root.path().join("work");
        fs::create_dir_all(work.join(".aptos")).unwrap();
        fs::create_dir_all(&home).unwrap();
        let mut fixture: CliConfig =
            serde_yaml::from_str(include_str!("account_key/tests/profile_examples.yaml")).unwrap();
        let mut cfg = CliConfig::default();
        let mut legacy = fixture.remove_profile("legacy_ed25519").unwrap();
        legacy.account = Some(AccountAddress::from_str("0x1234").unwrap());
        legacy.rest_url = Some("https://example.invalid/v1".into());
        cfg.profiles
            .as_mut()
            .unwrap()
            .insert("audit_rotated".into(), legacy);
        let ledger = ProfileConfig {
            account: Some(AccountAddress::from_str("0x55").unwrap()),
            public_key: cfg.profiles.as_ref().unwrap()["audit_rotated"]
                .public_key
                .clone(),
            derivation_path: Some("m/44'/637'/0'/0'/0'".into()),
            ..ProfileConfig::default()
        };
        cfg.profiles
            .as_mut()
            .unwrap()
            .insert("audit_ledger".into(), ledger);
        fs::write(
            work.join(".aptos/config.yaml"),
            serde_yaml::to_string(&cfg).unwrap(),
        )
        .unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "options::resolved_account_tests::command_options_child",
                "--ignored",
                "--nocapture",
            ])
            .current_dir(&work)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn direct_key_and_url_without_config() {
        let root = tempfile::tempdir().unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "options::resolved_account_tests::direct_key_child",
                "--ignored",
                "--nocapture",
            ])
            .current_dir(root.path())
            .env("HOME", root.path())
            .env("USERPROFILE", root.path())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    #[ignore = "subprocess helper; run by direct_key_and_url_without_config"]
    fn direct_key_child() {
        const KEY: &str =
            "ed25519-priv-0x9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
        let check = |extra: &[&str]| {
            let mut args = vec![
                "txn",
                "--private-key",
                KEY,
                "--url",
                "https://example.invalid/v1",
            ];
            args.extend_from_slice(extra);
            let options = TransactionOptions::try_parse_from(args).unwrap();
            let account = options.resolve_account().unwrap();
            let signer = account.signing_plan().unwrap();
            assert_eq!(
                account.address(),
                signer.authentication_key().account_address()
            );
            assert!(signer
                .sign_raw_transaction(fixture_transaction(account.address()))
                .unwrap()
                .verify_signature()
                .is_ok());
            assert_eq!(
                account
                    .rest_client(&options.rest_options)
                    .unwrap()
                    .build_path("ledger_info")
                    .unwrap()
                    .host_str(),
                Some("example.invalid")
            );
        };
        check(&[]);
        check(&["--profile", "missing"]);

        fs::create_dir_all(".aptos").unwrap();
        // Use two independently valid public test keys in a mismatched pair,
        // so this exercises semantic validation, not just a malformed YAML.
        fs::write(
            ".aptos/config.yaml",
            format!(
                r#"profiles:
  default:
    private_key: "{KEY}"
    public_key: "ed25519-pub-0x3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"
    account: "0x88"
    rest_url: "https://unrelated.example.invalid/v1"
"#
            ),
        )
        .unwrap();
        let mut config = CliConfig::load(ConfigSearchMode::CurrentDirAndParents).unwrap();
        assert!(config.contains_profile("default"));
        assert!(config.take_profile("default").is_err());
        check(&[]);
        // Explicitly selecting the bad profile still fails, even when
        // the command gives both overrides. Without an endpoint the
        // unnamed command also still depends on the stored default.
        for args in [
            vec![
                "txn",
                "--private-key",
                KEY,
                "--profile",
                "default",
                "--url",
                "https://example.invalid/v1",
            ],
            vec!["txn", "--private-key", KEY],
        ] {
            let options = TransactionOptions::try_parse_from(args).unwrap();
            assert!(options
                .resolve_account()
                .err()
                .unwrap()
                .to_string()
                .contains("default"));
        }

        fs::write(
            ".aptos/config.yaml",
            "profiles:\n  default: {private_key: invalid_test_key}\n",
        )
        .unwrap();
        check(&[]);
    }

    #[test]
    #[ignore = "subprocess helper; run by command_options_before_and_after_upgrade"]
    fn command_options_child() {
        let options =
            TransactionOptions::try_parse_from(["txn", "--profile", "audit_rotated"]).unwrap();
        let expected = AccountAddress::from_str("0x1234").unwrap();
        let check_legacy = || {
            assert_eq!(options.sender_address().unwrap(), expected);
            assert_eq!(load_account_arg("audit_rotated").unwrap(), expected);
            assert_eq!(
                load_manifest_account_arg("audit_rotated").unwrap(),
                Some(expected)
            );
            assert_eq!(load_manifest_account_arg("_").unwrap(), None);
            let resolved = options.resolve_account().unwrap();
            assert_eq!(resolved.address(), expected);
            assert_eq!(
                resolved
                    .rest_client(&options.rest_options)
                    .unwrap()
                    .build_path("ledger_info")
                    .unwrap()
                    .host_str(),
                Some("example.invalid")
            );
            let signer = resolved.signing_plan().unwrap();
            let auth = signer.authentication_key();
            assert!(signer.legacy_ledger().is_none());
            assert!(signer
                .sign_raw_transaction(fixture_transaction(expected))
                .unwrap()
                .verify_signature()
                .is_ok());
            assert_eq!(options.get_key_and_address().unwrap().1, expected);
            assert_eq!(options.get_public_key_and_address().unwrap().1, expected);
            let ledger_options =
                TransactionOptions::try_parse_from(["txn", "--profile", "audit_ledger"]).unwrap();
            let ledger = ledger_options.resolve_account().unwrap();
            let ledger_plan = ledger.signing_plan().unwrap();
            assert_eq!(
                ledger_plan.legacy_ledger().unwrap().1,
                "m/44'/637'/0'/0'/0'"
            );
            assert!(ledger_plan.require_local_signers().is_err());
            assert!(ledger_plan
                .simulation_transaction(fixture_transaction(ledger.address()))
                .is_ok());
            assert!(matches!(
                ledger_options.get_transaction_account_type().unwrap(),
                AccountType::HardwareWallet
            ));
            auth
        };
        let auth_before = check_legacy();
        assert!(CliConfig::upgrade_profiles(ConfigSearchMode::CurrentDirAndParents).unwrap());
        assert_eq!(check_legacy(), auth_before);
        let mut cfg = CliConfig::load(ConfigSearchMode::CurrentDirAndParents).unwrap();
        let mut fixture: CliConfig =
            serde_yaml::from_str(include_str!("account_key/tests/profile_examples.yaml")).unwrap();
        for name in [
            "ed25519",
            "single_key",
            "multi_ed25519",
            "multi_ed_partial",
            "keyless_watch_only",
        ] {
            let mut profile = fixture.remove_profile(name).unwrap();
            profile.rest_url = Some("https://explicit.example.invalid/v1".into());
            cfg.profiles
                .as_mut()
                .unwrap()
                .insert(format!("audit_{name}"), profile);
        }
        cfg.save().unwrap();
        for name in [
            "audit_ed25519",
            "audit_single_key",
            "audit_multi_ed25519",
            "audit_multi_ed_partial",
            "audit_keyless_watch_only",
        ] {
            let options = TransactionOptions::try_parse_from(["txn", "--profile", name]).unwrap();
            let address = options.sender_address().unwrap();
            assert_eq!(load_manifest_account_arg(name).unwrap(), Some(address));
            let resolved = options.resolve_account().unwrap();
            assert_eq!(resolved.address(), address);
            assert_eq!(
                resolved
                    .rest_client(&options.rest_options)
                    .unwrap()
                    .build_path("ledger_info")
                    .unwrap()
                    .host_str(),
                Some("explicit.example.invalid")
            );
            if ["audit_multi_ed_partial", "audit_keyless_watch_only"].contains(&name) {
                assert!(resolved.signing_plan().is_err());
            } else {
                let signer = resolved.signing_plan().unwrap();
                let simulation = signer
                    .simulation_transaction(fixture_transaction(address))
                    .unwrap();
                let signed = signer
                    .sign_raw_transaction(fixture_transaction(address))
                    .unwrap();
                assert!(signed.verify_signature().is_ok());
                assert!(simulation.verify_signature().is_err());
                assert_eq!(
                    simulation.authenticator_ref().sender().authentication_key(),
                    signed.authenticator_ref().sender().authentication_key()
                );
                assert!(signer
                    .check_on_chain_authentication_key(AuthenticationKey::new([0; 32]))
                    .is_err());
                assert!(signer
                    .check_on_chain_authentication_key(signer.authentication_key())
                    .is_ok());
            }
        }
        let options = TransactionOptions::try_parse_from([
            "txn",
            "--profile",
            "audit_single_key",
            "--sender-account",
            "0x1234",
        ])
        .unwrap();
        assert!(options.resolve_account().is_err());
        assert!(options.sender_address().is_err());
        let options = TransactionOptions::try_parse_from([
            "txn",
            "--profile",
            "audit_single_key",
            "--private-key",
            "ed25519-priv-0x9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        ])
        .unwrap();
        assert!(options.resolve_account().is_err());
        assert!(options.sender_address().is_err());
        // Legacy direct key override keeps both CLI sender and URL precedence.
        let options = TransactionOptions::try_parse_from([
            "txn",
            "--profile",
            "audit_rotated",
            "--sender-account",
            "0x88",
            "--private-key",
            "ed25519-priv-0x9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "--url",
            "https://override.example.invalid/v1",
        ])
        .unwrap();
        let resolved = options.resolve_account().unwrap();
        assert_eq!(options.sender_address().unwrap(), resolved.address());
        assert_eq!(
            resolved.address(),
            AccountAddress::from_str("0x88").unwrap()
        );
        assert_eq!(
            resolved
                .rest_client(&options.rest_options)
                .unwrap()
                .build_path("ledger_info")
                .unwrap()
                .host_str(),
            Some("override.example.invalid")
        );
    }
}
