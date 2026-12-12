// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use aptos_crypto::{
    bls12381,
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey},
    hash::{CryptoHasher as _, TestOnlyHasher},
    ml_dsa_44,
    multi_ed25519::{MultiEd25519PublicKey, MultiEd25519Signature},
    secp256k1_ecdsa, secp256r1_ecdsa, slh_dsa_sha2_128s,
    traits::{SigningKey, Uniform},
};
use aptos_crypto_derive::{BCSCryptoHash, CryptoHasher};
use aptos_types::{
    access_path::{AccessPath, Path},
    account_config::{CoinStoreResource, DepositEvent, WithdrawEvent},
    block_metadata_ext::BlockMetadataExt,
    contract_event, event,
    state_store::{
        state_key::{
            inner::{CollateralScope, TradingNativeKey},
            StateKey,
        },
        state_value::PersistedStateValueMetadata,
    },
    transaction::{
        self,
        authenticator::{AccountAuthenticator, TransactionAuthenticator},
        block_epilogue::BlockEpiloguePayload,
    },
    validator_txn::ValidatorTransaction,
    vm_status::AbortLocation,
    write_set, AptosCoinType,
};
use move_core_types::language_storage;
use rand::{rngs::StdRng, SeedableRng};
use serde::{Deserialize, Serialize};
use serde_reflection::{Registry, Result, Samples, Tracer, TracerConfig};

/// Default output file.
pub fn output_file() -> Option<&'static str> {
    Some("tests/staged/api.yaml")
}

/// This aims at signing canonically serializable BCS data
#[derive(CryptoHasher, BCSCryptoHash, Serialize, Deserialize)]
struct TestAptosCrypto(String);

/// Record sample values for crypto types used by transactions.
fn trace_crypto_values(tracer: &mut Tracer, samples: &mut Samples) -> Result<()> {
    let mut hasher = TestOnlyHasher::default();
    hasher.update(b"Test message");
    let hashed_message = hasher.finish();

    let message = TestAptosCrypto("Hello, World".to_string());

    let mut rng: StdRng = SeedableRng::from_seed([0; 32]);
    let private_key = Ed25519PrivateKey::generate(&mut rng);
    let public_key: Ed25519PublicKey = (&private_key).into();
    let signature = private_key.sign(&message).unwrap();

    tracer.trace_value(samples, &hashed_message)?;
    tracer.trace_value(samples, &public_key)?;
    tracer.trace_value::<MultiEd25519PublicKey>(samples, &public_key.clone().into())?;
    tracer.trace_value(samples, &signature)?;
    tracer.trace_value::<MultiEd25519Signature>(samples, &signature.clone().into())?;

    let secp256k1_private_key = secp256k1_ecdsa::PrivateKey::generate(&mut rng);
    let secp256k1_public_key = aptos_crypto::PrivateKey::public_key(&secp256k1_private_key);
    let secp256k1_signature = secp256k1_private_key.sign(&message).unwrap();
    tracer.trace_value(samples, &secp256k1_private_key)?;
    tracer.trace_value(samples, &secp256k1_public_key)?;
    tracer.trace_value(samples, &secp256k1_signature)?;

    let secp256r1_ecdsa_private_key = secp256r1_ecdsa::PrivateKey::generate(&mut rng);
    let secp256r1_ecdsa_public_key =
        aptos_crypto::PrivateKey::public_key(&secp256r1_ecdsa_private_key);
    let secp256r1_ecdsa_signature = secp256r1_ecdsa_private_key.sign(&message).unwrap();
    tracer.trace_value(samples, &secp256r1_ecdsa_private_key)?;
    tracer.trace_value(samples, &secp256r1_ecdsa_public_key)?;
    tracer.trace_value(samples, &secp256r1_ecdsa_signature)?;

    let bls12381_private_key = bls12381::PrivateKey::generate(&mut rng);
    let bls12381_public_key = bls12381::PublicKey::from(&bls12381_private_key);
    let bls12381_signature = bls12381_private_key.sign(&message).unwrap();
    tracer.trace_value(samples, &bls12381_private_key)?;
    tracer.trace_value(samples, &bls12381_public_key)?;
    tracer.trace_value(samples, &bls12381_signature)?;

    crate::trace_encrypted_txn_structs(tracer, samples)?;

    let slh_dsa_sha2_128s_private_key = slh_dsa_sha2_128s::PrivateKey::generate(&mut rng);
    let slh_dsa_sha2_128s_public_key =
        slh_dsa_sha2_128s::PublicKey::from(&slh_dsa_sha2_128s_private_key);
    let slh_dsa_sha2_128s_signature = slh_dsa_sha2_128s_private_key.sign(&message).unwrap();
    tracer.trace_value(samples, &slh_dsa_sha2_128s_private_key)?;
    tracer.trace_value(samples, &slh_dsa_sha2_128s_public_key)?;
    tracer.trace_value(samples, &slh_dsa_sha2_128s_signature)?;

    let ml_dsa_44_private_key = ml_dsa_44::PrivateKey::generate(&mut rng);
    let ml_dsa_44_public_key = ml_dsa_44::PublicKey::from(&ml_dsa_44_private_key);
    let ml_dsa_44_signature = ml_dsa_44_private_key.sign(&message).unwrap();
    tracer.trace_value(samples, &ml_dsa_44_private_key)?;
    tracer.trace_value(samples, &ml_dsa_44_public_key)?;
    tracer.trace_value(samples, &ml_dsa_44_signature)?;

    crate::trace_keyless_structs(tracer, samples, public_key, signature)?;

    Ok(())
}

pub fn get_registry() -> Result<Registry> {
    let mut tracer = Tracer::new(
        TracerConfig::default()
            .record_samples_for_structs(true)
            .is_human_readable(bcs::is_human_readable()),
    );
    let mut samples = Samples::new();
    // 1. Record samples for types with custom deserializers.
    trace_crypto_values(&mut tracer, &mut samples)?;
    tracer.trace_value(&mut samples, &event::EventKey::random())?;
    tracer.trace_value(&mut samples, &write_set::WriteOp::legacy_deletion())?;
    crate::trace_type_tags(&mut tracer, &mut samples)?;

    // 2. Trace the main entry point(s) + every enum separately.
    // stdlib types
    tracer.trace_type::<contract_event::ContractEvent>(&samples)?;
    tracer.trace_type::<language_storage::FunctionParamOrReturnTag>(&samples)?;
    tracer.trace_type::<language_storage::TypeTag>(&samples)?;
    tracer.trace_type::<ValidatorTransaction>(&samples)?;
    tracer.trace_type::<BlockMetadataExt>(&samples)?;
    tracer.trace_type::<BlockEpiloguePayload>(&samples)?;
    tracer.trace_type::<transaction::Transaction>(&samples)?;
    tracer.trace_type::<transaction::TransactionArgument>(&samples)?;
    tracer.trace_type::<transaction::TransactionPayload>(&samples)?;
    tracer.trace_type::<transaction::TransactionPayloadInner>(&samples)?;
    tracer.trace_type::<transaction::encrypted_payload::EncryptedPayload>(&samples)?;
    tracer.trace_type::<transaction::encrypted_payload::DecryptionFailureReason>(&samples)?;
    tracer.trace_type::<transaction::TransactionExecutable>(&samples)?;
    tracer.trace_type::<transaction::TransactionExtraConfig>(&samples)?;
    tracer.trace_type::<transaction::UserTxnLimitsRequest>(&samples)?;
    tracer.trace_type::<transaction::WriteSetPayload>(&samples)?;
    tracer.trace_type::<transaction::BlockEpiloguePayload>(&samples)?;
    tracer.trace_type::<transaction::TransactionInfo>(&samples)?;
    tracer.trace_type::<StateKey>(&samples)?;
    tracer.trace_type::<TradingNativeKey>(&samples)?;
    tracer.trace_type::<CollateralScope>(&samples)?;
    tracer.trace_type::<write_set::Extension>(&samples)?;
    tracer.trace_type::<transaction::ExecutionStatus>(&samples)?;
    tracer.trace_type::<TransactionAuthenticator>(&samples)?;
    tracer.trace_type::<write_set::WriteOp>(&samples)?;
    tracer.trace_type::<write_set::WriteSet>(&samples)?;
    tracer.trace_type::<PersistedStateValueMetadata>(&samples)?;
    tracer.trace_type::<AccountAuthenticator>(&samples)?;
    tracer.trace_type::<AbortLocation>(&samples)?;
    tracer.trace_type::<transaction::authenticator::AnyPublicKey>(&samples)?;
    tracer.trace_type::<transaction::authenticator::AnySignature>(&samples)?;
    tracer.trace_type::<transaction::webauthn::AssertionSignature>(&samples)?;
    tracer.trace_type::<aptos_types::keyless::EphemeralCertificate>(&samples)?;
    tracer.trace_type::<transaction::authenticator::AbstractAuthenticationData>(&samples)?;
    tracer.trace_type::<transaction::authenticator::AbstractAuthenticator>(&samples)?;
    tracer.trace_type::<transaction::MultisigTransactionPayload>(&samples)?;
    tracer.trace_type::<transaction::block_epilogue::BlockEndInfo>(&samples)?;
    tracer.trace_type::<transaction::block_epilogue::FeeDistribution>(&samples)?;
    tracer.trace_type::<transaction::RequestedMultipliers>(&samples)?;
    tracer.trace_type::<aptos_types::keyless::ZKP>(&samples)?;

    // events
    tracer.trace_type::<WithdrawEvent>(&samples)?;
    tracer.trace_type::<DepositEvent>(&samples)?;

    // writeset
    tracer.trace_type::<AccessPath>(&samples)?;
    tracer.trace_type::<Path>(&samples)?;

    // api types
    tracer.trace_type::<aptos_api_types::TransactionData>(&samples)?;
    tracer.trace_type::<aptos_api_types::TransactionOnChainData>(&samples)?;

    // output types
    tracer.trace_type::<CoinStoreResource<AptosCoinType>>(&samples)?;

    tracer.registry()
}
