// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The keys that sign the transactions that the CLI submits and simulates for
//! a profile with explicit `authentication`.

use crate::{
    AccountPrivateKey, AccountPublicKey, CliError, CliTypedResult, ProfileAuthentication,
    ProfileConfig, ProfileSignerSource, SenderPrivateKey, SenderPublicKey,
};

/// How the CLI signs for an account, if it submits transactions for its scheme.
enum SenderScheme {
    Single(AccountPublicKey),
    MultiKey {
        public_keys: Vec<AccountPublicKey>,
        threshold: u8,
    },
}

impl ProfileConfig {
    /// The keys that sign as the account of this profile, which has explicit
    /// `authentication`: as many local signers as the account needs signatures,
    /// with the lowest public key indices.
    pub fn sender_public_key(&self) -> CliTypedResult<SenderPublicKey> {
        let scheme = self.sender_scheme()?;
        let local_signers = self
            .signers
            .iter()
            .filter_map(|signer| match signer.source {
                ProfileSignerSource::LocalKey { .. } => Some((signer.public_key_index, ())),
                ProfileSignerSource::Ledger { .. } => None,
            });
        let signers = select_signers(local_signers, signatures_required(&scheme))?;
        let signer_indices = signers.into_iter().map(|(index, ())| index).collect();
        Ok(match scheme {
            SenderScheme::Single(public_key) => SenderPublicKey::Single(public_key),
            SenderScheme::MultiKey {
                public_keys,
                threshold,
            } => SenderPublicKey::MultiKey {
                public_keys,
                threshold,
                signer_indices,
            },
        })
    }

    /// The private keys of [`Self::sender_public_key`].
    pub fn into_sender_private_key(self) -> CliTypedResult<SenderPrivateKey> {
        let scheme = self.sender_scheme()?;
        let local_signers = self
            .signers
            .into_iter()
            .filter_map(|signer| match signer.source {
                ProfileSignerSource::LocalKey { private_key } => {
                    Some((signer.public_key_index, private_key))
                },
                ProfileSignerSource::Ledger { .. } => None,
            });
        let mut signers = select_signers(local_signers, signatures_required(&scheme))?;
        Ok(match scheme {
            SenderScheme::Single(_) => {
                let (_, private_key) = signers.pop().expect("One signer was selected");
                SenderPrivateKey::Single(private_key)
            },
            SenderScheme::MultiKey {
                public_keys,
                threshold,
            } => SenderPrivateKey::MultiKey {
                public_keys,
                threshold,
                private_keys: signers,
            },
        })
    }

    fn sender_scheme(&self) -> CliTypedResult<SenderScheme> {
        self.validate()?;
        let unsupported = |scheme: &str| {
            CliError::CommandArgumentError(format!(
                "The profile signs with {}, which the CLI cannot submit or simulate \
                 transactions with yet. Sign offline with `aptos account sign-transaction`",
                scheme
            ))
        };
        let authentication = self.authentication.clone().ok_or_else(|| {
            CliError::CommandArgumentError("The profile has no `authentication`".to_string())
        })?;
        match authentication {
            ProfileAuthentication::Ed25519 { public_key } => Ok(SenderScheme::Single(public_key)),
            ProfileAuthentication::SingleKey {
                public_key: AccountPublicKey::Ed25519(_),
            } => Err(unsupported("a `single_key` Ed25519 key")),
            ProfileAuthentication::SingleKey {
                public_key:
                    public_key @ (AccountPublicKey::SlhDsaSha2_128s(_) | AccountPublicKey::MlDsa44(_)),
            } => Ok(SenderScheme::Single(public_key)),
            ProfileAuthentication::MultiEd25519 { .. } => Err(unsupported("`multi_ed25519`")),
            ProfileAuthentication::MultiKey {
                public_keys,
                threshold,
            } => Ok(SenderScheme::MultiKey {
                public_keys,
                threshold,
            }),
        }
    }
}

fn signatures_required(scheme: &SenderScheme) -> usize {
    match scheme {
        SenderScheme::Single(_) => 1,
        SenderScheme::MultiKey { threshold, .. } => usize::from(*threshold),
    }
}

/// The `required` signers with the lowest public key indices, in ascending order of index,
/// or an error if there are fewer.
fn select_signers<T>(
    signers: impl Iterator<Item = (u8, T)>,
    required: usize,
) -> CliTypedResult<Vec<(u8, T)>> {
    let mut signers: Vec<_> = signers.collect();
    if signers.len() < required {
        return Err(CliError::CommandArgumentError(format!(
            "The account needs {} signatures, but the profile has {} `local_key` signers. The \
             CLI cannot sign with a Ledger signer of a profile with `authentication` yet",
            required,
            signers.len()
        )));
    }
    signers.sort_by_key(|(index, _)| *index);
    signers.truncate(required);
    Ok(signers)
}

impl From<AccountPrivateKey> for SenderPrivateKey {
    fn from(key: AccountPrivateKey) -> Self {
        Self::Single(key)
    }
}
