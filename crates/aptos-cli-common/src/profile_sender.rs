// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The keys that sign the transactions that the CLI submits and simulates for
//! a profile with explicit `authentication`.

use crate::{
    AccountPrivateKey, AccountPublicKey, CliError, CliTypedResult, ProfileAuthentication,
    ProfileConfig, SenderPrivateKey, SenderPublicKey,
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
    /// `authentication`: as many of its local signers, the legacy `private_key` among them, as
    /// the account needs signatures, with the lowest public key indices.
    pub fn sender_public_key(&self) -> CliTypedResult<SenderPublicKey> {
        let scheme = self.sender_scheme()?;
        let local_signers = self.local_signers()?.into_iter();
        let signers = select_signers(local_signers, signatures_required(&scheme))?;
        let signer_indices = signers.into_iter().map(|(index, _)| index).collect();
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
        let local_signers = self.into_local_signers()?.into_iter();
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

    /// The account's key, for commands that need a single key: the legacy key of a profile
    /// without `authentication`, or else the key of its `ed25519` authentication or
    /// post-quantum `single_key` authentication. Returns an error for a `multi_key` profile,
    /// whose legacy key alone does not sign for the account.
    pub fn account_public_key(&self) -> CliTypedResult<Option<AccountPublicKey>> {
        if self.authentication.is_none() {
            return Ok(self.legacy_public_key());
        }
        match self.sender_scheme()? {
            SenderScheme::Single(public_key) => Ok(Some(public_key)),
            SenderScheme::MultiKey { .. } => Err(single_key_only_error()),
        }
    }

    /// The private key of [`Self::account_public_key`], if the profile holds it.
    pub fn into_account_private_key(self) -> CliTypedResult<Option<AccountPrivateKey>> {
        if self.authentication.is_none() {
            return Ok(self.private_key);
        }
        match self.sender_scheme()? {
            SenderScheme::Single(_) => {},
            SenderScheme::MultiKey { .. } => return Err(single_key_only_error()),
        }
        let mut signers = self.into_local_signers()?;
        Ok(signers.pop().map(|(_, private_key)| private_key))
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

fn single_key_only_error() -> CliError {
    CliError::CommandArgumentError(
        "The profile's account signs with a MultiKey, which this command does not support. \
         Give the key to use with '--private-key' or '--private-key-file'"
            .to_string(),
    )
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
            "The account needs {} signatures, but the profile holds {} of its private keys, in \
             its legacy `private_key` and its `local_key` signers. The CLI cannot sign with a \
             Ledger signer of a profile with `authentication` yet",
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
