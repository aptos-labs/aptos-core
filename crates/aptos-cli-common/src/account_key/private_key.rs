// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{ed25519_only_error, strip_aip_80_prefix, AccountPublicKey};
use crate::{CliError, CliTypedResult, KeyType};
use aptos_crypto::{
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey},
    encoding_type::EncodingType,
    ml_dsa_44, slh_dsa_sha2_128s, PrivateKey, ValidCryptoMaterial, ValidCryptoMaterialStringExt,
};
use serde::{de::Error as _, ser::Error as _, Deserialize, Deserializer, Serialize, Serializer};

/// The private key of an account that the CLI signs transactions for.
///
/// An Ed25519 key signs with an Ed25519 authenticator. Any other key signs
/// with a `SingleKey` authenticator.
#[derive(Debug)]
pub enum AccountPrivateKey {
    Ed25519(Ed25519PrivateKey),
    SlhDsaSha2_128s(slh_dsa_sha2_128s::PrivateKey),
    MlDsa44(ml_dsa_44::PrivateKey),
}

impl AccountPrivateKey {
    /// Decodes a key whose AIP-80 prefix, if any, is followed by the key in `encoding`.
    pub fn decode(
        encoding: EncodingType,
        name: &'static str,
        data: Vec<u8>,
    ) -> CliTypedResult<Self> {
        let slh_dsa_prefix = slh_dsa_sha2_128s::PrivateKey::AIP_80_PREFIX;
        if let Some(key) = strip_aip_80_prefix(&data, slh_dsa_prefix) {
            return Ok(Self::SlhDsaSha2_128s(
                encoding.decode_key(name, key.to_vec())?,
            ));
        }
        if let Some(key) = strip_aip_80_prefix(&data, ml_dsa_44::PrivateKey::AIP_80_PREFIX) {
            return Ok(Self::MlDsa44(encoding.decode_key(name, key.to_vec())?));
        }
        refuse_public_key(name, &data)?;
        Ok(Self::Ed25519(encoding.decode_key(name, data)?))
    }

    /// Parses an AIP-80 string, or a hex Ed25519 key without a prefix.
    pub fn from_aip_80_str(key: &str) -> CliTypedResult<Self> {
        Self::decode(EncodingType::Hex, "private key", key.as_bytes().to_vec())
    }

    pub fn to_aip_80_string(&self) -> anyhow::Result<String> {
        match self {
            Self::Ed25519(key) => key.to_aip_80_string(),
            Self::SlhDsaSha2_128s(key) => key.to_aip_80_string(),
            Self::MlDsa44(key) => key.to_aip_80_string(),
        }
    }

    pub fn key_type(&self) -> KeyType {
        match self {
            Self::Ed25519(_) => KeyType::Ed25519,
            Self::SlhDsaSha2_128s(_) => KeyType::SlhDsaSha2_128s,
            Self::MlDsa44(_) => KeyType::MlDsa44,
        }
    }

    pub fn public_key(&self) -> AccountPublicKey {
        match self {
            Self::Ed25519(key) => AccountPublicKey::Ed25519(key.public_key()),
            Self::SlhDsaSha2_128s(key) => AccountPublicKey::SlhDsaSha2_128s(key.public_key()),
            Self::MlDsa44(key) => AccountPublicKey::MlDsa44(key.public_key()),
        }
    }

    /// Returns the Ed25519 key, or an error saying that `purpose` needs one.
    pub fn try_into_ed25519(self, purpose: &str) -> CliTypedResult<Ed25519PrivateKey> {
        match self {
            Self::Ed25519(key) => Ok(key),
            Self::SlhDsaSha2_128s(_) | Self::MlDsa44(_) => {
                Err(ed25519_only_error(purpose, self.key_type()))
            },
        }
    }
}

/// The AIP-80 prefixes of the public keys of the key types in [`AccountPrivateKey`].
const PUBLIC_KEY_PREFIXES: [&str; 3] = [
    Ed25519PublicKey::AIP_80_PREFIX,
    slh_dsa_sha2_128s::PublicKey::AIP_80_PREFIX,
    ml_dsa_44::PublicKey::AIP_80_PREFIX,
];

/// Returns an error if `data`, given as private key `name`, starts with the AIP-80 prefix of
/// a public key.
fn refuse_public_key(name: &str, data: &[u8]) -> CliTypedResult<()> {
    let is_prefix_of_data = |prefix: &&str| strip_aip_80_prefix(data, prefix).is_some();
    match PUBLIC_KEY_PREFIXES.into_iter().find(is_prefix_of_data) {
        Some(prefix) => Err(CliError::CommandArgumentError(format!(
            "{}: expected a private key, but got a public key (it starts with `{}`)",
            name, prefix
        ))),
        None => Ok(()),
    }
}

impl From<Ed25519PrivateKey> for AccountPrivateKey {
    fn from(key: Ed25519PrivateKey) -> Self {
        Self::Ed25519(key)
    }
}

impl Serialize for AccountPrivateKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let key = self.to_aip_80_string().map_err(S::Error::custom)?;
        serializer.serialize_str(&key)
    }
}

impl<'de> Deserialize<'de> for AccountPrivateKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let key = String::deserialize(deserializer)?;
        Self::from_aip_80_str(&key).map_err(D::Error::custom)
    }
}
