// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! CLI configuration management: profiles, network selection, and persistent settings.
//!
//! Handles loading and saving `CliConfig` profiles (stored in `.aptos/config.yaml`),
//! including network endpoints, keys, and account addresses.

use crate::{
    create_dir_if_not_exist, current_dir, read_from_file,
    types::{APTOS_FOLDER_GIT_IGNORE, CONFIG_FOLDER, DEFAULT_PROFILE, GIT_IGNORE},
    utils::deserialize_address_str,
    write_to_user_only_file, AccountPrivateKey, AccountPublicKey, CliError, CliTypedResult,
};
use aptos_types::{
    account_address::AccountAddress,
    transaction::authenticator::{AnyPublicKey, AuthenticationKey, MultiKey},
};
use clap::ValueEnum;
use serde::{Deserialize as DeserializeTrait, Serialize};
use std::{
    collections::BTreeMap,
    fmt::{Debug, Display, Formatter},
    path::PathBuf,
    str::FromStr,
};

// ── Network ──

/// A simplified list of all networks supported by the CLI
///
/// Any command using this, will be simpler to setup as profiles
#[derive(Copy, Clone, Debug, Default, Serialize, DeserializeTrait, Eq, PartialEq)]
pub enum Network {
    Mainnet,
    Testnet,
    #[default]
    Devnet,
    Local,
    Custom,
}

impl Display for Network {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", match self {
            Network::Mainnet => "mainnet",
            Network::Testnet => "testnet",
            Network::Devnet => "devnet",
            Network::Local => "local",
            Network::Custom => "custom",
        })
    }
}

impl FromStr for Network {
    type Err = CliError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_lowercase().trim() {
            "mainnet" => Self::Mainnet,
            "testnet" => Self::Testnet,
            "devnet" => Self::Devnet,
            "local" => Self::Local,
            "custom" => Self::Custom,
            str => {
                return Err(CliError::CommandArgumentError(format!(
                    "Invalid network {}.  Must be one of [devnet, testnet, mainnet, local, custom]",
                    str
                )));
            },
        })
    }
}

// ── ProfileConfig ──

/// On-chain authentication scheme. Key order is part of the account identity.
#[derive(Clone, Debug, Serialize, DeserializeTrait)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProfileAuthentication {
    Ed25519 {
        public_key: AccountPublicKey,
    },
    MultiEd25519 {
        public_keys: Vec<AccountPublicKey>,
        threshold: u8,
    },
    SingleKey {
        public_key: AccountPublicKey,
    },
    MultiKey {
        public_keys: Vec<AccountPublicKey>,
        threshold: u8,
    },
}

impl ProfileAuthentication {
    pub fn public_keys(&self) -> &[AccountPublicKey] {
        match self {
            Self::Ed25519 { public_key } | Self::SingleKey { public_key } => {
                std::slice::from_ref(public_key)
            },
            Self::MultiEd25519 { public_keys, .. } | Self::MultiKey { public_keys, .. } => {
                public_keys
            },
        }
    }

    /// Compute the authentication key using the explicit scheme, including
    /// SingleKey Ed25519, which differs from legacy Ed25519.
    pub fn authentication_key(&self) -> CliTypedResult<AuthenticationKey> {
        let as_any = |key: &AccountPublicKey| match key {
            AccountPublicKey::Ed25519(key) => AnyPublicKey::ed25519(key.clone()),
            AccountPublicKey::SlhDsaSha2_128s(key) => AnyPublicKey::slh_dsa_sha2_128s(key.clone()),
            AccountPublicKey::MlDsa44(key) => AnyPublicKey::ml_dsa_44(key.clone()),
        };
        let error = |e: anyhow::Error| CliError::CommandArgumentError(e.to_string());
        Ok(match self {
            Self::Ed25519 {
                public_key: AccountPublicKey::Ed25519(key),
            } => AuthenticationKey::ed25519(key),
            Self::Ed25519 { .. } => {
                return Err(CliError::CommandArgumentError(
                    "Ed25519 authentication requires an Ed25519 public key".to_string(),
                ))
            },
            Self::SingleKey { public_key } => AuthenticationKey::any_key(as_any(public_key)),
            Self::MultiEd25519 {
                public_keys,
                threshold,
            } => {
                let keys = public_keys
                    .iter()
                    .map(|key| match key {
                        AccountPublicKey::Ed25519(key) => Ok(key.clone()),
                        _ => Err(CliError::CommandArgumentError(
                            "MultiEd25519 requires Ed25519 public keys".to_string(),
                        )),
                    })
                    .collect::<CliTypedResult<Vec<_>>>()?;
                let keys =
                    aptos_crypto::multi_ed25519::MultiEd25519PublicKey::new(keys, *threshold)
                        .map_err(|err| CliError::CommandArgumentError(err.to_string()))?;
                AuthenticationKey::multi_ed25519(&keys)
            },
            Self::MultiKey {
                public_keys,
                threshold,
            } => {
                let keys = MultiKey::new(public_keys.iter().map(as_any).collect(), *threshold)
                    .map_err(error)?;
                AuthenticationKey::multi_key(keys)
            },
        })
    }
}

/// A signer is bound to an index in the ordered public-key list.
#[derive(Debug, Serialize, DeserializeTrait)]
#[serde(deny_unknown_fields)]
pub struct ProfileSigner {
    pub public_key_index: u8,
    pub source: ProfileSignerSource,
}

/// Supported storage descriptions. A source being representable does not imply
/// that every command can sign with it.
#[derive(Serialize, DeserializeTrait)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProfileSignerSource {
    LocalKey { private_key: AccountPrivateKey },
    Ledger { derivation_path: String },
}

impl Debug for ProfileSignerSource {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LocalKey { .. } => f.write_str("LocalKey([REDACTED])"),
            Self::Ledger { derivation_path } => f
                .debug_struct("Ledger")
                .field("derivation_path", derivation_path)
                .finish(),
        }
    }
}

/// An individual profile
#[derive(Debug, Default, Serialize, DeserializeTrait)]
pub struct ProfileConfig {
    /// Name of network being used, if setup from aptos init
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<Network>,
    /// Private key for commands.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub private_key: Option<AccountPrivateKey>,
    /// Explicit account authentication, separate from locally available signers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authentication: Option<ProfileAuthentication>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signers: Vec<ProfileSigner>,
    /// Public key for commands
    // `Option::deserialize` keeps this field required, as it was before.
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "Option::deserialize"
    )]
    pub public_key: Option<AccountPublicKey>,
    /// Account for commands
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_address_str"
    )]
    pub account: Option<AccountAddress>,
    /// URL for the Aptos rest endpoint
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rest_url: Option<String>,
    /// URL for the Faucet endpoint (if applicable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub faucet_url: Option<String>,
    /// Derivation path index of the account on ledger
    #[serde(skip_serializing_if = "Option::is_none")]
    pub derivation_path: Option<String>,
}

impl ProfileConfig {
    /// Return the scheme represented by a legacy profile without changing its YAML.
    pub fn resolved_authentication(&self) -> CliTypedResult<Option<ProfileAuthentication>> {
        if let Some(auth) = &self.authentication {
            return Ok(Some(auth.clone()));
        }
        let key = self
            .public_key
            .clone()
            .or_else(|| self.private_key.as_ref().map(AccountPrivateKey::public_key));
        Ok(key.map(|public_key| match public_key {
            AccountPublicKey::Ed25519(_) => ProfileAuthentication::Ed25519 { public_key },
            AccountPublicKey::SlhDsaSha2_128s(_) | AccountPublicKey::MlDsa44(_) => {
                ProfileAuthentication::SingleKey { public_key }
            },
        }))
    }

    /// Check the scheme and signer bindings, even for partial or watch-only profiles.
    pub fn validate(&self) -> CliTypedResult<()> {
        let fail = |message: &str| CliError::CommandArgumentError(message.to_owned());
        let Some(auth) = &self.authentication else {
            if !self.signers.is_empty() {
                return Err(fail("signers require explicit authentication"));
            }
            return Ok(());
        };
        if self.private_key.is_some() || self.public_key.is_some() || self.derivation_path.is_some()
        {
            return Err(fail(
                "explicit authentication conflicts with legacy key fields",
            ));
        }
        if self.account.is_none() {
            return Err(fail("explicit authentication requires an account address"));
        }
        let keys = auth.public_keys();
        let threshold = match auth {
            ProfileAuthentication::Ed25519 { public_key } => {
                if !matches!(public_key, AccountPublicKey::Ed25519(_)) {
                    return Err(fail(
                        "Ed25519 authentication requires an Ed25519 public key",
                    ));
                }
                1
            },
            ProfileAuthentication::SingleKey { .. } => 1,
            ProfileAuthentication::MultiEd25519 { threshold, .. } => {
                if keys
                    .iter()
                    .any(|k| !matches!(k, AccountPublicKey::Ed25519(_)))
                {
                    return Err(fail("MultiEd25519 requires Ed25519 public keys"));
                }
                *threshold
            },
            ProfileAuthentication::MultiKey { threshold, .. } => *threshold,
        };
        if keys.is_empty()
            || keys.len() > 32
            || threshold == 0
            || usize::from(threshold) > keys.len()
        {
            return Err(fail("invalid public key count or threshold"));
        }
        let mut used = [false; 32];
        for signer in &self.signers {
            let index = usize::from(signer.public_key_index);
            if index >= keys.len() || used[index] {
                return Err(fail("invalid or duplicate signer index"));
            }
            used[index] = true;
            match &signer.source {
                ProfileSignerSource::LocalKey { private_key }
                    if private_key.public_key() != keys[index] =>
                {
                    return Err(fail("signer private key does not match public key"))
                },
                ProfileSignerSource::Ledger { derivation_path }
                    if derivation_path.is_empty()
                        || !matches!(keys[index], AccountPublicKey::Ed25519(_)) =>
                {
                    return Err(fail(
                        "Ledger signer requires an Ed25519 public key and derivation path",
                    ))
                },
                _ => {},
            }
        }
        Ok(())
    }
}

// ── ProfileSummary ──

/// ProfileConfig but without the private parts
#[derive(Debug, Serialize)]
pub struct ProfileSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<Network>,
    pub has_private_key: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_key: Option<AccountPublicKey>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_address_str"
    )]
    pub account: Option<AccountAddress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rest_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub faucet_url: Option<String>,
}

impl From<&ProfileConfig> for ProfileSummary {
    fn from(config: &ProfileConfig) -> Self {
        ProfileSummary {
            network: config.network,
            has_private_key: config.private_key.is_some()
                || config
                    .signers
                    .iter()
                    .any(|signer| matches!(signer.source, ProfileSignerSource::LocalKey { .. })),
            public_key: config.public_key.clone(),
            account: config.account,
            rest_url: config.rest_url.clone(),
            faucet_url: config.faucet_url.clone(),
        }
    }
}

// ── ConfigSearchMode ──

#[derive(Clone, Copy, PartialEq, Eq, Ord, PartialOrd)]
pub enum ConfigSearchMode {
    CurrentDir,
    CurrentDirAndParents,
}

// ── CliConfig ──

const CONFIG_FILE: &str = "config.yaml";
const LEGACY_CONFIG_FILE: &str = "config.yml";

/// Config saved to `.aptos/config.yaml`
#[derive(Debug, Serialize, DeserializeTrait)]
pub struct CliConfig {
    /// Map of profile configs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profiles: Option<BTreeMap<String, ProfileConfig>>,
}

impl Default for CliConfig {
    fn default() -> Self {
        CliConfig {
            profiles: Some(BTreeMap::new()),
        }
    }
}

impl CliConfig {
    /// Checks if the config exists in the current working directory
    pub fn config_exists(mode: ConfigSearchMode) -> bool {
        if let Ok(folder) = Self::aptos_folder(mode) {
            let config_file = folder.join(CONFIG_FILE);
            let old_config_file = folder.join(LEGACY_CONFIG_FILE);
            config_file.exists() || old_config_file.exists()
        } else {
            false
        }
    }

    /// Loads the config from the current working directory or one of its parents.
    pub fn load(mode: ConfigSearchMode) -> CliTypedResult<Self> {
        let folder = Self::aptos_folder(mode)?;

        let config_file = folder.join(CONFIG_FILE);
        let old_config_file = folder.join(LEGACY_CONFIG_FILE);
        let config: Self = if config_file.exists() {
            serde_yaml::from_str(
                &String::from_utf8(read_from_file(config_file.as_path())?)
                    .map_err(CliError::from)?,
            )
            .map_err(|e| CliError::UnexpectedError(e.to_string()))
        } else if old_config_file.exists() {
            serde_yaml::from_str(
                &String::from_utf8(read_from_file(old_config_file.as_path())?)
                    .map_err(CliError::from)?,
            )
            .map_err(|e| CliError::UnexpectedError(e.to_string()))
        } else {
            Err(CliError::ConfigNotFoundError(format!(
                "{}",
                config_file.display()
            )))
        }?;
        if let Some(profiles) = &config.profiles {
            for profile in profiles.values() {
                profile.validate()?;
            }
        }
        Ok(config)
    }

    pub fn load_profile(
        profile: Option<&str>,
        mode: ConfigSearchMode,
    ) -> CliTypedResult<Option<ProfileConfig>> {
        let mut config = Self::load(mode)?;

        // If no profile was given, use `default`
        if let Some(profile) = profile {
            if let Some(account_profile) = config.remove_profile(profile) {
                Ok(Some(account_profile))
            } else {
                Err(CliError::CommandArgumentError(format!(
                    "Profile {} not found",
                    profile
                )))
            }
        } else {
            Ok(config.remove_profile(DEFAULT_PROFILE))
        }
    }

    pub fn remove_profile(&mut self, profile: &str) -> Option<ProfileConfig> {
        if let Some(ref mut profiles) = self.profiles {
            profiles.remove(&profile.to_string())
        } else {
            None
        }
    }

    /// Saves the config to ./.aptos/config.yaml
    pub fn save(&self) -> CliTypedResult<()> {
        if let Some(profiles) = &self.profiles {
            for profile in profiles.values() {
                profile.validate()?;
            }
        }
        let aptos_folder = Self::aptos_folder(ConfigSearchMode::CurrentDir)?;

        // Create if it doesn't exist
        let no_dir = !aptos_folder.exists();
        create_dir_if_not_exist(aptos_folder.as_path())?;

        // If the `.aptos/` doesn't exist, we'll add a .gitignore in it to ignore the config file
        // so people don't save their credentials...
        if no_dir {
            write_to_user_only_file(
                aptos_folder.join(GIT_IGNORE).as_path(),
                GIT_IGNORE,
                APTOS_FOLDER_GIT_IGNORE.as_bytes(),
            )?;
        }

        // Save over previous config file
        let config_file = aptos_folder.join(CONFIG_FILE);
        let config_bytes = serde_yaml::to_string(&self).map_err(|err| {
            CliError::UnexpectedError(format!("Failed to serialize config {}", err))
        })?;
        write_to_user_only_file(&config_file, CONFIG_FILE, config_bytes.as_bytes())?;

        // As a cleanup, delete the old if it exists
        let legacy_config_file = aptos_folder.join(LEGACY_CONFIG_FILE);
        if legacy_config_file.exists() {
            eprintln!("Removing legacy config file {}", LEGACY_CONFIG_FILE);
            let _ = std::fs::remove_file(legacy_config_file);
        }
        Ok(())
    }

    /// Finds the current directory's .aptos folder
    fn aptos_folder(mode: ConfigSearchMode) -> CliTypedResult<PathBuf> {
        let global_config = GlobalConfig::load()?;
        global_config.get_config_location(mode)
    }
}

// ── GlobalConfig ──

const GLOBAL_CONFIG_FILE: &str = "global_config.yaml";

/// A global configuration for global settings related to a user
#[derive(Serialize, DeserializeTrait, Debug, Default)]
pub struct GlobalConfig {
    /// Whether to be using Global or Workspace mode
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_type: Option<ConfigType>,
    /// Prompt response type
    #[serde(default)]
    pub default_prompt_response: PromptResponseType,
}

impl GlobalConfig {
    /// Fill in defaults for display via the CLI
    pub fn display(mut self) -> CliTypedResult<Self> {
        if self.config_type.is_none() {
            self.config_type = Some(ConfigType::default());
        }

        Ok(self)
    }

    pub fn load() -> CliTypedResult<Self> {
        let path = global_folder()?.join(GLOBAL_CONFIG_FILE);
        if path.exists() {
            serde_yaml::from_str(&String::from_utf8(read_from_file(path.as_path())?)?)
                .map_err(|e| CliError::UnexpectedError(e.to_string()))
        } else {
            // If we don't have a config, let's load the default
            // Let's create the file if it doesn't exist
            let config = GlobalConfig::default();
            config.save()?;
            Ok(config)
        }
    }

    /// Get the config location based on the type
    pub fn get_config_location(&self, mode: ConfigSearchMode) -> CliTypedResult<PathBuf> {
        match self.config_type.unwrap_or_default() {
            ConfigType::Global => global_folder(),
            ConfigType::Workspace => find_workspace_config(current_dir()?, mode),
        }
    }

    /// Get the prompt options from global config
    pub fn get_default_prompt_response(&self) -> Option<bool> {
        match self.default_prompt_response {
            PromptResponseType::Prompt => None,    // prompt
            PromptResponseType::Yes => Some(true), // assume_yes
            PromptResponseType::No => Some(false), // assume_no
        }
    }

    pub fn save(&self) -> CliTypedResult<()> {
        let global_folder = global_folder()?;
        create_dir_if_not_exist(global_folder.as_path())?;

        let yaml =
            serde_yaml::to_string(&self).map_err(|e| CliError::UnexpectedError(e.to_string()))?;
        write_to_user_only_file(
            global_folder.join(GLOBAL_CONFIG_FILE).as_path(),
            "Global Config",
            yaml.as_bytes(),
        )?;
        // Let's also write a .gitignore that ignores this folder
        write_to_user_only_file(
            global_folder.join(GIT_IGNORE).as_path(),
            ".gitignore",
            APTOS_FOLDER_GIT_IGNORE.as_bytes(),
        )
    }
}

// ── Helper functions ──

pub fn global_folder() -> CliTypedResult<PathBuf> {
    if let Some(dir) = dirs::home_dir() {
        Ok(dir.join(CONFIG_FOLDER))
    } else {
        Err(CliError::UnexpectedError(
            "Unable to retrieve home directory".to_string(),
        ))
    }
}

pub fn find_workspace_config(
    starting_path: PathBuf,
    mode: ConfigSearchMode,
) -> CliTypedResult<PathBuf> {
    match mode {
        ConfigSearchMode::CurrentDir => Ok(starting_path.join(CONFIG_FOLDER)),
        ConfigSearchMode::CurrentDirAndParents => {
            let mut current_path = starting_path.clone();
            loop {
                current_path.push(CONFIG_FOLDER);
                if current_path.is_dir() {
                    break Ok(current_path);
                } else if !(current_path.pop() && current_path.pop()) {
                    // If we aren't able to find the folder, we'll create a new one right here
                    break Ok(starting_path.join(CONFIG_FOLDER));
                }
            }
        },
    }
}

// ── ConfigType ──

const GLOBAL: &str = "global";
const WORKSPACE: &str = "workspace";

/// A configuration for where to place and use the config
///
/// Workspace allows for multiple configs based on location, where
/// Global allows for one config for every part of the code
#[derive(Debug, Copy, Clone, Default, Serialize, DeserializeTrait, ValueEnum)]
pub enum ConfigType {
    /// Per system user configuration put in `<HOME>/.aptos`
    Global,
    /// Per directory configuration put in `<CURRENT_DIR>/.aptos`
    #[default]
    Workspace,
}

impl Display for ConfigType {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ConfigType::Global => GLOBAL,
            ConfigType::Workspace => WORKSPACE,
        })
    }
}

impl FromStr for ConfigType {
    type Err = CliError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().trim() {
            GLOBAL => Ok(Self::Global),
            WORKSPACE => Ok(Self::Workspace),
            _ => Err(CliError::CommandArgumentError(
                "Invalid config type, must be one of [global, workspace]".to_string(),
            )),
        }
    }
}

// ── PromptResponseType ──

const PROMPT: &str = "prompt";
const ASSUME_YES: &str = "yes";
const ASSUME_NO: &str = "no";

/// A configuration for how to expect the prompt response
///
/// Option can be one of ["yes", "no", "prompt"], "yes" runs cli with "--assume-yes", where
/// "no" runs cli with "--assume-no", default: "prompt"
#[derive(Debug, Copy, Clone, Default, Serialize, DeserializeTrait, ValueEnum)]
pub enum PromptResponseType {
    /// normal prompt
    #[default]
    Prompt,
    /// `--assume-yes`
    Yes,
    /// `--assume-no`
    No,
}

impl Display for PromptResponseType {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PromptResponseType::Prompt => PROMPT,
            PromptResponseType::Yes => ASSUME_YES,
            PromptResponseType::No => ASSUME_NO,
        })
    }
}

impl FromStr for PromptResponseType {
    type Err = CliError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().trim() {
            PROMPT => Ok(Self::Prompt),
            ASSUME_YES => Ok(Self::Yes),
            ASSUME_NO => Ok(Self::No),
            _ => Err(CliError::CommandArgumentError(
                "Invalid prompt response type, must be one of [yes, no, prompt]".to_string(),
            )),
        }
    }
}
