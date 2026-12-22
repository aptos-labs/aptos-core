// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Natives for `aptos_std::ml_dsa_44`: ML-DSA-44 (FIPS 204) signature verification.

#[cfg(feature = "testing")]
use aptos_crypto::traits::{SigningKey, Uniform};
use aptos_crypto::{ml_dsa_44, traits::Signature as _};
use aptos_gas_schedule::{
    gas_feature_versions::RELEASE_V1_51,
    gas_params::natives::aptos_framework::{ML_DSA_44_BASE, ML_DSA_44_PER_MSG_BYTE_HASHING},
};
use aptos_native_interface::{
    safely_pop_arg, RawSafeNative, SafeNativeBuilder, SafeNativeContext, SafeNativeError,
    SafeNativeResult,
};
use aptos_types::error;
use move_core_types::gas_algebra::NumBytes;
use move_vm_runtime::native_functions::NativeFunction;
use move_vm_types::{loaded_data::runtime_types::Type, values::Value};
#[cfg(feature = "testing")]
use rand::rngs::OsRng;
use smallvec::{smallvec, SmallVec};
use std::collections::VecDeque;

/// `error::invalid_state(E_NATIVE_FUN_NOT_AVAILABLE)` of `aptos_std::ml_dsa_44`, the code
/// `signature_verify` also aborts with while `ML_DSA_44_NATIVES` is off.
const E_NATIVE_FUN_NOT_AVAILABLE: u64 = error::invalid_state(3);

/// `error::internal(1)`, as for Ed25519's `sign_internal`: the secret key given to the test-only
/// `sign_internal` is not a 32-byte seed. `ml_dsa_44::SecretKey` only holds seeds from
/// `generate_keys`, so Move code cannot cause it.
#[cfg(feature = "testing")]
const E_SIGN_FAILED: u64 = error::internal(1);

/// `native fun signature_verify_internal(signature, public_key, message): bool`
///
/// Gas: `base + per_msg_byte_hashing * |message|`, charged in full before any input is parsed,
/// so malformed inputs cost as much as well-formed ones.
///
/// Aborts with `E_NATIVE_FUN_NOT_AVAILABLE` below gas feature version `RELEASE_V1_51`, where
/// both gas parameters are zero: governance can turn on `ML_DSA_44_NATIVES` before it upgrades
/// the gas schedule, and verification must not run for free in between.
fn native_signature_verify(
    context: &mut SafeNativeContext,
    ty_args: &[Type],
    mut arguments: VecDeque<Value>,
) -> SafeNativeResult<SmallVec<[Value; 1]>> {
    debug_assert!(ty_args.is_empty());
    debug_assert!(arguments.len() == 3);

    if context.gas_feature_version() < RELEASE_V1_51 {
        return Err(SafeNativeError::abort(E_NATIVE_FUN_NOT_AVAILABLE));
    }

    let message = safely_pop_arg!(arguments, Vec<u8>);
    let public_key = safely_pop_arg!(arguments, Vec<u8>);
    let signature = safely_pop_arg!(arguments, Vec<u8>);

    let message_len = NumBytes::new(message.len() as u64);
    context.charge(ML_DSA_44_BASE + ML_DSA_44_PER_MSG_BYTE_HASHING * message_len)?;

    let valid = verify(&signature, &public_key, &message);
    Ok(smallvec![Value::bool(valid)])
}

/// Pure ML-DSA-44 verification of `message` with an empty context string. A signature or public
/// key of the wrong length does not verify.
fn verify(signature: &[u8], public_key: &[u8], message: &[u8]) -> bool {
    let Ok(signature) = ml_dsa_44::Signature::try_from(signature) else {
        return false;
    };
    let Ok(public_key) = ml_dsa_44::PublicKey::try_from(public_key) else {
        return false;
    };
    signature.verify_arbitrary_msg(message, &public_key).is_ok()
}

/// Test-only `native fun generate_keys_internal(): (vector<u8>, vector<u8>)`: a fresh key pair, as
/// the 32-byte seed and the 1312-byte public key.
#[cfg(feature = "testing")]
fn native_test_only_generate_keys_internal(
    _context: &mut SafeNativeContext,
    _ty_args: &[Type],
    _arguments: VecDeque<Value>,
) -> SafeNativeResult<SmallVec<[Value; 1]>> {
    let private_key = ml_dsa_44::PrivateKey::generate(&mut OsRng);
    let public_key = ml_dsa_44::PublicKey::from(&private_key);
    Ok(smallvec![
        Value::vector_u8(private_key.to_bytes()),
        Value::vector_u8(public_key.to_bytes())
    ])
}

/// Test-only `native fun sign_internal(sk: vector<u8>, message: vector<u8>): vector<u8>`: a
/// randomized pure ML-DSA-44 signature with an empty context string, as `signature_verify` expects.
#[cfg(feature = "testing")]
fn native_test_only_sign_internal(
    _context: &mut SafeNativeContext,
    _ty_args: &[Type],
    mut arguments: VecDeque<Value>,
) -> SafeNativeResult<SmallVec<[Value; 1]>> {
    let message = safely_pop_arg!(arguments, Vec<u8>);
    let seed = safely_pop_arg!(arguments, Vec<u8>);
    let private_key = ml_dsa_44::PrivateKey::try_from(seed.as_slice()).map_err(|_| {
        SafeNativeError::abort_with_message(E_SIGN_FAILED, "ML-DSA-44 secret key must be 32 bytes")
    })?;
    let signature = SigningKey::sign_arbitrary_message(&private_key, &message);
    Ok(smallvec![Value::vector_u8(signature.to_bytes())])
}

pub fn make_all(
    builder: &SafeNativeBuilder,
) -> impl Iterator<Item = (String, NativeFunction)> + '_ {
    let mut natives = vec![(
        "signature_verify_internal",
        native_signature_verify as RawSafeNative,
    )];

    // Test-only natives.
    #[cfg(feature = "testing")]
    natives.extend([
        (
            "generate_keys_internal",
            native_test_only_generate_keys_internal as RawSafeNative,
        ),
        ("sign_internal", native_test_only_sign_internal),
    ]);

    builder.make_named_natives(natives)
}
