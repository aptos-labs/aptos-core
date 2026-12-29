// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Keys of the accounts that the CLI signs transactions for.
//!
//! A key's type comes from its AIP-80 prefix. A key without a known prefix is
//! an Ed25519 key, as it was before AIP-80.
//!
//! [Read about AIP-80](https://github.com/aptos-foundation/AIPs/blob/main/aips/aip-80.md)

mod hybrid;
mod private_key;
mod profile;
mod public_key;
mod sender;
#[cfg(test)]
mod tests;

use crate::{CliError, KeyType};
pub use hybrid::{HybridPrivateKey, HybridPublicKey};
pub use private_key::AccountPrivateKey;
pub use profile::{DerivationScheme, ProfileAuthentication};
pub use public_key::AccountPublicKey;
pub use sender::{SenderPrivateKey, SenderPublicKey};

/// The error for a key that `purpose` cannot use because it is not Ed25519.
fn ed25519_only_error(purpose: &str, key_type: KeyType) -> CliError {
    CliError::CommandArgumentError(format!(
        "{} only supports {} keys, but the given key is {}",
        purpose,
        KeyType::Ed25519,
        key_type
    ))
}

/// Strips the AIP-80 `prefix` from `data`, if present after any leading whitespace.
fn strip_aip_80_prefix<'a>(data: &'a [u8], prefix: &str) -> Option<&'a [u8]> {
    data.trim_ascii_start().strip_prefix(prefix.as_bytes())
}
