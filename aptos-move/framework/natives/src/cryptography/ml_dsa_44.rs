// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Natives for `aptos_std::ml_dsa_44`: ML-DSA-44 (FIPS 204) signature verification.

use aptos_crypto::{ml_dsa_44, traits::Signature as _};
use aptos_gas_schedule::gas_params::natives::aptos_framework::{
    ML_DSA_44_BASE, ML_DSA_44_PER_MSG_BYTE_HASHING,
};
use aptos_native_interface::{
    safely_pop_arg, RawSafeNative, SafeNativeBuilder, SafeNativeContext, SafeNativeResult,
};
use move_core_types::gas_algebra::NumBytes;
use move_vm_runtime::native_functions::NativeFunction;
use move_vm_types::{loaded_data::runtime_types::Type, values::Value};
use smallvec::{smallvec, SmallVec};
use std::collections::VecDeque;

/// `native fun signature_verify_internal(signature, public_key, message): bool`
///
/// Gas: `base + per_msg_byte_hashing * |message|`, charged in full before any input is parsed,
/// so malformed inputs cost as much as well-formed ones.
fn native_signature_verify(
    context: &mut SafeNativeContext,
    ty_args: &[Type],
    mut arguments: VecDeque<Value>,
) -> SafeNativeResult<SmallVec<[Value; 1]>> {
    debug_assert!(ty_args.is_empty());
    debug_assert!(arguments.len() == 3);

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

pub fn make_all(
    builder: &SafeNativeBuilder,
) -> impl Iterator<Item = (String, NativeFunction)> + '_ {
    builder.make_named_natives([(
        "signature_verify_internal",
        native_signature_verify as RawSafeNative,
    )])
}
