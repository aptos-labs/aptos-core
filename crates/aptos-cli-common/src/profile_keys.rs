// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Profile key representation is independent of the legacy CLI's locally supported key types.
//! Public identities always use the protocol's AnyPublicKey, including watch-only keys.

use crate::{AccountPrivateKey, AccountPublicKey, CliError, CliTypedResult};
use aptos_crypto::{
    encoding_type::EncodingType, hkdf::Hkdf, secp256k1_ecdsa, secp256r1_ecdsa, slh_dsa_sha2_128s,
    PrivateKey, SigningKey, ValidCryptoMaterial, ValidCryptoMaterialStringExt,
};
use aptos_types::{
    account_address::AccountAddress,
    keyless::{FederatedKeylessPublicKey, IdCommitment, KeylessPublicKey},
    transaction::{
        authenticator::{AnyPublicKey, AnySignature},
        RawTransaction,
    },
};
use serde::{de::Error as _, ser::Error as _, Deserialize, Deserializer, Serialize, Serializer};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfilePublicKey(pub AnyPublicKey);

impl From<AccountPublicKey> for ProfilePublicKey {
    fn from(key: AccountPublicKey) -> Self {
        Self(match key {
            AccountPublicKey::Ed25519(key) => AnyPublicKey::ed25519(key),
            AccountPublicKey::SlhDsaSha2_128s(key) => AnyPublicKey::slh_dsa_sha2_128s(key),
            AccountPublicKey::MlDsa44(key) => AnyPublicKey::ml_dsa_44(key),
        })
    }
}

impl ProfilePublicKey {
    pub fn as_any(&self) -> &AnyPublicKey {
        &self.0
    }

    pub fn is_ed25519(&self) -> bool {
        matches!(self.0, AnyPublicKey::Ed25519 { .. })
    }

    /// Existing AIP-80 strings remain valid; bare hex is reserved for legacy Ed25519.
    fn from_string(value: &str) -> CliTypedResult<Self> {
        let value = value.trim_start();
        if let Some(key) = value.strip_prefix(secp256k1_ecdsa::PublicKey::AIP_80_PREFIX) {
            return Ok(Self(AnyPublicKey::secp256k1_ecdsa(
                EncodingType::Hex.decode_key("public key", key.as_bytes().to_vec())?,
            )));
        }
        if let Some(key) = value.strip_prefix(secp256r1_ecdsa::PublicKey::AIP_80_PREFIX) {
            return Ok(Self(AnyPublicKey::secp256r1_ecdsa(
                EncodingType::Hex.decode_key("public key", key.as_bytes().to_vec())?,
            )));
        }
        Ok(AccountPublicKey::from_aip_80_str(value)?.into())
    }
}

/// Keyless identities are not secret keys or raw curve keys.
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum KeylessIdentity {
    Keyless {
        issuer: String,
        identity_commitment: String,
    },
    FederatedKeyless {
        issuer: String,
        identity_commitment: String,
        jwk_address: AccountAddress,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum PublicKeyWire {
    String(String),
    Keyless(KeylessIdentity),
}

fn keyless_public_key(issuer: String, commitment: &str) -> anyhow::Result<KeylessPublicKey> {
    let bytes = hex::decode(commitment.strip_prefix("0x").unwrap_or(commitment))?;
    anyhow::ensure!(
        bytes.len() == IdCommitment::NUM_BYTES,
        "invalid identity commitment length"
    );
    anyhow::ensure!(!issuer.is_empty(), "empty keyless issuer");
    let idc = IdCommitment::try_from(bcs::to_bytes(&bytes)?.as_slice())?;
    let key = KeylessPublicKey {
        iss_val: issuer,
        idc,
    };
    anyhow::ensure!(
        key.to_bytes().len() <= KeylessPublicKey::MAX_LEN,
        "keyless public key too large"
    );
    Ok(key)
}

fn commitment_hex(key: &KeylessPublicKey) -> anyhow::Result<String> {
    let bytes: Vec<u8> = bcs::from_bytes(&key.idc.to_bytes())?;
    anyhow::ensure!(
        bytes.len() == IdCommitment::NUM_BYTES,
        "invalid identity commitment length"
    );
    Ok(format!("0x{}", hex::encode(bytes)))
}

impl Serialize for ProfilePublicKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = match &self.0 {
            AnyPublicKey::Ed25519 { public_key } => {
                PublicKeyWire::String(public_key.to_aip_80_string().map_err(S::Error::custom)?)
            },
            AnyPublicKey::Secp256k1Ecdsa { public_key } => {
                PublicKeyWire::String(public_key.to_aip_80_string().map_err(S::Error::custom)?)
            },
            AnyPublicKey::Secp256r1Ecdsa { public_key } => {
                PublicKeyWire::String(public_key.to_aip_80_string().map_err(S::Error::custom)?)
            },
            AnyPublicKey::SlhDsa_Sha2_128s { public_key } => {
                PublicKeyWire::String(public_key.to_aip_80_string().map_err(S::Error::custom)?)
            },
            AnyPublicKey::MlDsa44 { public_key } => {
                PublicKeyWire::String(public_key.to_aip_80_string().map_err(S::Error::custom)?)
            },
            AnyPublicKey::Keyless { public_key } => {
                PublicKeyWire::Keyless(KeylessIdentity::Keyless {
                    issuer: public_key.iss_val.clone(),
                    identity_commitment: commitment_hex(public_key).map_err(S::Error::custom)?,
                })
            },
            AnyPublicKey::FederatedKeyless { public_key } => {
                PublicKeyWire::Keyless(KeylessIdentity::FederatedKeyless {
                    issuer: public_key.pk.iss_val.clone(),
                    identity_commitment: commitment_hex(&public_key.pk)
                        .map_err(S::Error::custom)?,
                    jwk_address: public_key.jwk_addr,
                })
            },
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ProfilePublicKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match PublicKeyWire::deserialize(deserializer)? {
            PublicKeyWire::String(value) => Self::from_string(&value).map_err(D::Error::custom),
            PublicKeyWire::Keyless(KeylessIdentity::Keyless {
                issuer,
                identity_commitment,
            }) => Ok(Self(AnyPublicKey::keyless(
                keyless_public_key(issuer, &identity_commitment).map_err(D::Error::custom)?,
            ))),
            PublicKeyWire::Keyless(KeylessIdentity::FederatedKeyless {
                issuer,
                identity_commitment,
                jwk_address,
            }) => Ok(Self(AnyPublicKey::federated_keyless(
                FederatedKeylessPublicKey {
                    jwk_addr: jwk_address,
                    pk: keyless_public_key(issuer, &identity_commitment)
                        .map_err(D::Error::custom)?,
                },
            ))),
        }
    }
}

/// Locally signable keys. WebAuthn and Keyless need their own signing flows;
/// a P-256 raw signature cannot substitute for a WebAuthn assertion.
pub enum ProfilePrivateKey {
    AccountKey(AccountPrivateKey),
    Secp256k1(secp256k1_ecdsa::PrivateKey),
}

impl From<AccountPrivateKey> for ProfilePrivateKey {
    fn from(key: AccountPrivateKey) -> Self {
        Self::AccountKey(key)
    }
}

impl ProfilePrivateKey {
    pub fn public_key(&self) -> ProfilePublicKey {
        match self {
            Self::AccountKey(key) => key.public_key().into(),
            Self::Secp256k1(key) => {
                ProfilePublicKey(AnyPublicKey::secp256k1_ecdsa(key.public_key()))
            },
        }
    }

    pub fn as_ed25519(&self) -> CliTypedResult<&aptos_crypto::ed25519::Ed25519PrivateKey> {
        match self {
            Self::AccountKey(AccountPrivateKey::Ed25519(key)) => Ok(key),
            _ => Err(CliError::CommandArgumentError(
                "expected an Ed25519 signing key".into(),
            )),
        }
    }

    /// Exactly the Petra v1 derivation, from the Ed25519 seed (not its expanded scalar).
    pub fn derive_petra_slh_dsa(&self) -> CliTypedResult<Self> {
        let seed = self.as_ed25519()?.to_bytes();
        let derived = Hkdf::<sha2::Sha512>::extract_then_expand(
            Some(b"aptos-slh-dsa-sha2-128s-v1"),
            &seed,
            Some(b"SLH-DSA-SHA2-128s private key from Ed25519 private key"),
            slh_dsa_sha2_128s::PrivateKey::LENGTH,
        )
        .map_err(|e| CliError::UnexpectedError(format!("HKDF failed: {e}")))?;
        Ok(Self::AccountKey(AccountPrivateKey::SlhDsaSha2_128s(
            slh_dsa_sha2_128s::PrivateKey::try_from(derived.as_slice())?,
        )))
    }

    pub fn sign_any(&self, raw: &RawTransaction) -> CliTypedResult<AnySignature> {
        match self {
            Self::AccountKey(key) => sign_account_key(key, raw),
            Self::Secp256k1(key) => Ok(AnySignature::secp256k1_ecdsa(
                key.sign(raw).map_err(signature_failure)?,
            )),
        }
    }
}

fn signature_failure(error: aptos_crypto::CryptoMaterialError) -> CliError {
    CliError::CommandArgumentError(error.to_string())
}

pub(crate) fn sign_account_key(
    key: &AccountPrivateKey,
    raw: &RawTransaction,
) -> CliTypedResult<AnySignature> {
    Ok(match key {
        AccountPrivateKey::Ed25519(key) => {
            AnySignature::ed25519(key.sign(raw).map_err(signature_failure)?)
        },
        AccountPrivateKey::SlhDsaSha2_128s(key) => {
            AnySignature::slh_dsa_sha2_128s(key.sign(raw).map_err(signature_failure)?)
        },
        AccountPrivateKey::MlDsa44(key) => {
            AnySignature::ml_dsa_44(key.sign(raw).map_err(signature_failure)?)
        },
    })
}

impl Serialize for ProfilePrivateKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::AccountKey(key) => key.serialize(serializer),
            Self::Secp256k1(key) => {
                serializer.serialize_str(&key.to_aip_80_string().map_err(S::Error::custom)?)
            },
        }
    }
}

impl<'de> Deserialize<'de> for ProfilePrivateKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        if let Some(key) = value
            .trim_start()
            .strip_prefix(secp256k1_ecdsa::PrivateKey::AIP_80_PREFIX)
        {
            return Ok(Self::Secp256k1(
                EncodingType::Hex
                    .decode_key("private key", key.as_bytes().to_vec())
                    .map_err(D::Error::custom)?,
            ));
        }
        Ok(Self::AccountKey(
            AccountPrivateKey::from_aip_80_str(&value).map_err(D::Error::custom)?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProfileAuthentication, ProfileConfig};
    use aptos_types::transaction::authenticator::{AuthenticationKey, MultiKey};

    #[test]
    fn all_core_public_key_variants_round_trip_and_preserve_authentication_key() {
        let mut generator = aptos_keygen::KeyGen::from_seed([42; 32]);
        let ed: ProfilePublicKey =
            AccountPrivateKey::Ed25519(generator.generate_ed25519_private_key())
                .public_key()
                .into();
        let slh: ProfilePublicKey =
            AccountPrivateKey::SlhDsaSha2_128s(generator.generate_slh_dsa_sha2_128s_private_key())
                .public_key()
                .into();
        let ml: ProfilePublicKey =
            AccountPrivateKey::MlDsa44(generator.generate_ml_dsa_44_private_key())
                .public_key()
                .into();
        let k1 = ProfilePublicKey(AnyPublicKey::secp256k1_ecdsa(
            secp256k1_ecdsa::PrivateKey::try_from([1u8; 32].as_slice())
                .unwrap()
                .public_key(),
        ));
        let r1 = ProfilePublicKey(AnyPublicKey::secp256r1_ecdsa(
            secp256r1_ecdsa::PrivateKey::try_from([1u8; 32].as_slice())
                .unwrap()
                .public_key(),
        ));
        let normal =
            keyless_public_key("https://example.invalid".into(), &"01".repeat(32)).unwrap();
        let keyless = ProfilePublicKey(AnyPublicKey::keyless(normal.clone()));
        let federated =
            ProfilePublicKey(AnyPublicKey::federated_keyless(FederatedKeylessPublicKey {
                jwk_addr: AccountAddress::ONE,
                pk: normal,
            }));
        let keys = vec![ed, k1, r1, keyless, federated, slh, ml];
        for key in &keys {
            let yaml = serde_yaml::to_string(key).unwrap();
            let restored: ProfilePublicKey = serde_yaml::from_str(&yaml).unwrap();
            assert_eq!(restored, *key);
            assert_eq!(restored.as_any().to_bytes(), key.as_any().to_bytes());
            let auth = ProfileAuthentication::SingleKey {
                public_key: restored,
            };
            assert_eq!(
                auth.authentication_key().unwrap(),
                AuthenticationKey::any_key(key.as_any().clone())
            );
        }
        let expected = AuthenticationKey::multi_key(
            MultiKey::new(keys.iter().map(|key| key.as_any().clone()).collect(), 2).unwrap(),
        );
        let profile = ProfileConfig {
            account: Some(AccountAddress::ONE),
            authentication: Some(ProfileAuthentication::MultiKey {
                public_keys: keys,
                threshold: 2,
            }),
            ..ProfileConfig::default()
        };
        let restored: ProfileConfig =
            serde_yaml::from_str(&serde_yaml::to_string(&profile).unwrap()).unwrap();
        restored.validate().unwrap();
        assert_eq!(
            restored
                .authentication
                .unwrap()
                .authentication_key()
                .unwrap(),
            expected
        );
    }

    #[test]
    fn malformed_keyless_identities_and_private_key_prefixes_are_rejected() {
        assert!(serde_yaml::from_str::<ProfilePublicKey>(
            "type: keyless\nissuer: https://example.invalid\nidentity_commitment: '0x01'"
        )
        .is_err());
        assert!(serde_yaml::from_str::<ProfilePublicKey>(
            "type: federated_keyless\nissuer: https://example.invalid\nidentity_commitment: '0x01'"
        )
        .is_err());
        assert!(serde_yaml::from_str::<ProfilePrivateKey>(&format!(
            "secp256r1-priv-0x{}",
            "01".repeat(32)
        ))
        .is_err());
        assert!(serde_yaml::from_str::<ProfilePrivateKey>(&format!(
            "secp256k1-pub-0x{}",
            "01".repeat(32)
        ))
        .is_err());
        assert!(serde_yaml::from_str::<ProfileAuthentication>("type: abstract").is_err());
        assert!(serde_yaml::from_str::<ProfileAuthentication>("type: derivable_abstract").is_err());
    }
}
