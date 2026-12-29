// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

mod hybrid;
mod hybrid_profile;
mod old_cli;
mod profile_config;
mod public_key_as_private_key;

use crate::{HybridPrivateKey, ProfileConfig};
use aptos_crypto::{ed25519::Ed25519PrivateKey, ValidCryptoMaterialStringExt};
use aptos_types::{chain_id::ChainId, transaction::RawTransaction};
use indoc::indoc;
use move_core_types::account_address::AccountAddress;

/// A hybrid account that Petra derives, from the known-answer vectors of its tests.
struct HybridVector {
    ed25519_private_key: &'static str,
    ed25519_public_key: &'static str,
    /// The SLH-DSA-SHA2-128s private key: 48 bytes of HKDF-SHA512.
    slh_dsa_private_key: &'static str,
    slh_dsa_public_key: &'static str,
    /// The authentication key of the `MultiKey`, which is the address of an account created
    /// as a hybrid.
    address: &'static str,
}

/// From the Ed25519 private key of RFC 8032's test 1.
const VECTOR_1: HybridVector = HybridVector {
    ed25519_private_key: "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
    ed25519_public_key: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
    slh_dsa_private_key: "a35c194aae6e93f525a3a7a13bff27273d58bfec7125e6d542f2023919e9883bf9076ffdf1b3aec423bb06c0a5685f9a",
    slh_dsa_public_key: "f9076ffdf1b3aec423bb06c0a5685f9a317ca0cf9cdf05f92936e1a5e856edfd",
    address: "5d347e74caeeebb7cf9487968a4a00896177d01fe6e8cbe9f4d64652d287ddad",
};

/// From the Ed25519 private key at `m/44'/637'/0'/0'/0'` of the recovery phrase `abandon`
/// eleven times, then `about`.
const VECTOR_2: HybridVector = HybridVector {
    ed25519_private_key: "cc92c0eaf80206d817f150e21917f797e49cf644a33ac514de3c316baa2f1bf5",
    ed25519_public_key: "a686f0309ab80312979606cfccc10ea2740147ae6888351488d11c46f08fbf60",
    slh_dsa_private_key: "e955adc347037f162c54ac5daadb2549c57e499942b2fdffe36cda93fa1bf217c2832601dc00674dd43781640c6f78d6",
    slh_dsa_public_key: "c2832601dc00674dd43781640c6f78d6c868a0f37d804bf04065764793f9ac5e",
    address: "9fc5eb4477da5ba9df1083bec3b4fa716f5e83cecb3fe1886c1af96e88da9651",
};

fn hybrid_of(vector: &HybridVector) -> HybridPrivateKey {
    let ed25519 = Ed25519PrivateKey::from_encoded_string(vector.ed25519_private_key).unwrap();
    HybridPrivateKey::derive(&ed25519).unwrap()
}

/// The profile that `aptos account pq-migrate` leaves for the Ed25519 account of vector 1's
/// key, as it is in `config.yaml`: the legacy fields as they were, then `authentication`.
const VECTOR_1_HYBRID_PROFILE: &str = indoc! {"
    private_key: ed25519-priv-0x9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60
    public_key: ed25519-pub-0xd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a
    account: 63c5215e87770d17b9f4cd47c777e322f4eb152cfd2054c1080fd9d57c48913b
    authentication:
      type: hybrid
      derivation_scheme: ed25519-hkdf-sha512-v1
"};

fn vector_1_address() -> AccountAddress {
    AccountAddress::from_hex_literal(
        "0x63c5215e87770d17b9f4cd47c777e322f4eb152cfd2054c1080fd9d57c48913b",
    )
    .unwrap()
}

fn parse_profile(yaml: &str) -> ProfileConfig {
    serde_yaml::from_str(yaml).expect("The profile parses")
}

/// A transaction from `sender` that no network accepts.
fn raw_transaction(sender: AccountAddress) -> RawTransaction {
    let payload = aptos_types::transaction::Script::new(vec![], vec![], vec![]);
    RawTransaction::new_script(sender, 0, payload, 0, 0, 0, ChainId::test())
}
