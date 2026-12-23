// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{ed25519_only_error, strip_aip_80_prefix};
use crate::{account_address_from_auth_key, CliTypedResult, KeyType};
use aptos_crypto::{
    ed25519::{Ed25519PublicKey, Ed25519Signature, ED25519_SIGNATURE_LENGTH},
    encoding_type::EncodingType,
    ml_dsa_44, slh_dsa_sha2_128s, ValidCryptoMaterial, ValidCryptoMaterialStringExt,
};
use aptos_types::transaction::{
    authenticator::{AnyPublicKey, AuthenticationKey},
    RawTransaction, SignedTransaction,
};
use move_core_types::account_address::AccountAddress;
use serde::{de::Error as _, ser::Error as _, Deserialize, Deserializer, Serialize, Serializer};

/// The public key of an account that the CLI signs transactions for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AccountPublicKey {
    Ed25519(Ed25519PublicKey),
    SlhDsaSha2_128s(slh_dsa_sha2_128s::PublicKey),
    MlDsa44(ml_dsa_44::PublicKey),
}

impl AccountPublicKey {
    /// Parses an AIP-80 string, or a hex Ed25519 key without a prefix.
    pub fn from_aip_80_str(key: &str) -> CliTypedResult<Self> {
        let (encoding, data) = (EncodingType::Hex, key.as_bytes());
        let slh_dsa_prefix = slh_dsa_sha2_128s::PublicKey::AIP_80_PREFIX;
        if let Some(key) = strip_aip_80_prefix(data, slh_dsa_prefix) {
            let key = encoding.decode_key("public key", key.to_vec())?;
            return Ok(Self::SlhDsaSha2_128s(key));
        }
        if let Some(key) = strip_aip_80_prefix(data, ml_dsa_44::PublicKey::AIP_80_PREFIX) {
            return Ok(Self::MlDsa44(
                encoding.decode_key("public key", key.to_vec())?,
            ));
        }
        Ok(Self::Ed25519(
            encoding.decode_key("public key", data.to_vec())?,
        ))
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

    /// The Ed25519 authentication key for an Ed25519 key, and the `SingleKey`
    /// authentication key for any other key.
    pub fn authentication_key(&self) -> AuthenticationKey {
        match self {
            Self::Ed25519(key) => AuthenticationKey::ed25519(key),
            Self::SlhDsaSha2_128s(key) => {
                AuthenticationKey::any_key(AnyPublicKey::slh_dsa_sha2_128s(key.clone()))
            },
            Self::MlDsa44(key) => AuthenticationKey::any_key(AnyPublicKey::ml_dsa_44(key.clone())),
        }
    }

    /// The address of an account that has not rotated this key.
    pub fn account_address(&self) -> AccountAddress {
        account_address_from_auth_key(&self.authentication_key())
    }

    /// Returns the Ed25519 key, or an error saying that `purpose` needs one.
    pub fn try_into_ed25519(self, purpose: &str) -> CliTypedResult<Ed25519PublicKey> {
        match self {
            Self::Ed25519(key) => Ok(key),
            Self::SlhDsaSha2_128s(_) | Self::MlDsa44(_) => {
                Err(ed25519_only_error(purpose, self.key_type()))
            },
        }
    }

    /// Wraps `raw_txn` with this key and an all-zero signature, which only a
    /// simulation accepts.
    pub fn simulation_transaction(
        &self,
        raw_txn: RawTransaction,
    ) -> CliTypedResult<SignedTransaction> {
        Ok(match self {
            Self::Ed25519(key) => {
                let signature = [0u8; ED25519_SIGNATURE_LENGTH];
                let signature = Ed25519Signature::try_from(signature.as_ref())?;
                SignedTransaction::new(raw_txn, key.clone(), signature)
            },
            Self::SlhDsaSha2_128s(key) => {
                let signature = [0u8; slh_dsa_sha2_128s::SIGNATURE_LENGTH];
                let signature = slh_dsa_sha2_128s::Signature::try_from(signature.as_ref())?;
                SignedTransaction::new_slh_dsa_sha2_128s(raw_txn, key.clone(), signature)
            },
            Self::MlDsa44(key) => {
                let signature = [0u8; ml_dsa_44::SIGNATURE_LENGTH];
                let signature = ml_dsa_44::Signature::try_from(signature.as_ref())?;
                SignedTransaction::new_ml_dsa_44(raw_txn, key.clone(), signature)
            },
        })
    }
}

impl From<Ed25519PublicKey> for AccountPublicKey {
    fn from(key: Ed25519PublicKey) -> Self {
        Self::Ed25519(key)
    }
}

impl Serialize for AccountPublicKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let key = self.to_aip_80_string().map_err(S::Error::custom)?;
        serializer.serialize_str(&key)
    }
}

impl<'de> Deserialize<'de> for AccountPublicKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let key = String::deserialize(deserializer)?;
        Self::from_aip_80_str(&key).map_err(D::Error::custom)
    }
}
