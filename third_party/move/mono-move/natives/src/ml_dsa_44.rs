// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Natives for the `ml_dsa_44` module (`aptos_std::ml_dsa_44`).

use crate::{monomorphic_natives, NativeEntry};
use aptos_crypto::{ml_dsa_44, traits::Signature};
use mono_move_core::{
    native::{NativeContext, NativeContextFamily, NativeStatus, Vector},
    VMResult,
};

/// `0x1::ml_dsa_44::signature_verify_internal(signature: vector<u8>, public_key: vector<u8>, message: vector<u8>): bool`
///
/// Pure ML-DSA-44 verification of `message` with an empty context string. A signature or public
/// key of the wrong length does not verify.
///
/// TODO(metering): charge gas.
/// TODO(correctness): V1 aborts with `E_NATIVE_FUN_NOT_AVAILABLE` below gas feature version
/// `RELEASE_V1_51`, which adds this native's gas parameters. Do the same once natives can read
/// the gas feature version.
pub fn native_signature_verify<C: NativeContext>(ctx: &C) -> VMResult<NativeStatus> {
    // SAFETY: args 0, 1, and 2 are `vector<u8>`.
    let sig: Vector<u8> = unsafe { ctx.arg(0)? };
    let pk: Vector<u8> = unsafe { ctx.arg(1)? };
    let msg: Vector<u8> = unsafe { ctx.arg(2)? };

    // SAFETY: byte slices consumed before any allocation.
    let valid = unsafe { verify(sig.as_bytes(), pk.as_bytes(), msg.as_bytes()) };
    // SAFETY: return slot 0 is `bool`.
    unsafe { ctx.set_return(0, valid)? };
    Ok(NativeStatus::Success)
}

fn verify(signature: &[u8], public_key: &[u8], message: &[u8]) -> bool {
    let Ok(signature) = ml_dsa_44::Signature::try_from(signature) else {
        return false;
    };
    let Ok(public_key) = ml_dsa_44::PublicKey::try_from(public_key) else {
        return false;
    };
    signature.verify_arbitrary_msg(message, &public_key).is_ok()
}

/// Production natives for the `ml_dsa_44` module.
pub fn make_all_ml_dsa_44_natives<F: NativeContextFamily>() -> Vec<NativeEntry<F>> {
    monomorphic_natives![(
        "0x1::ml_dsa_44::signature_verify_internal",
        native_signature_verify
    )]
}
