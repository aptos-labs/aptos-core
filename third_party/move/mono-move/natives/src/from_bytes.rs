// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Natives for the `from_bcs` and `util` modules, which share one
//! implementation that deserializes a value from its BCS encoding.

use crate::{polymorphic_natives, NativeEntry};
use mono_move_core::{
    native::{NativeContext, NativeContextFamily, NativeStatus, Vector},
    VMResult,
};

/// Abort code on a malformed encoding, matching the legacy `from_bcs`/`util`
/// natives: `error::invalid_argument(EFROM_BYTES)`.
const EFROM_BYTES: u64 = 0x01_0001;

/// `0x1::from_bcs::from_bytes<T>(bytes: vector<u8>): T`, and the identical
/// `0x1::util::from_bytes<T>`
///
/// Decodes a BCS value of type `T` and aborts with `EFROM_BYTES` on a BCS
/// decoding error. An allocation failure propagates as a VM error even if
/// the decoder has yet to reach malformed input.
//
// TODO(metering): charge gas.
pub fn native_from_bytes<C: NativeContext>(ctx: &C) -> VMResult<NativeStatus> {
    let ty = ctx.ty_arg(0)?;
    // SAFETY: arg 0 is `vector<u8>`, passed by value.
    let v: Vector<u8> = unsafe { ctx.arg(0)? };
    // Copy off the VM heap first: deserialization allocates and may relocate it.
    // TODO(perf): avoid the copy to the Rust heap
    // SAFETY: the bytes are copied immediately, before any allocation.
    let bytes = unsafe { v.as_bytes() }.to_vec();
    let value = match ctx.bcs_deserialize_value(ty, &bytes)? {
        Some(value) => value,
        None => {
            return Ok(NativeStatus::Abort {
                code: EFROM_BYTES,
                message: None,
            })
        },
    };
    // SAFETY: `value` is the in-frame representation of type `ty`, which is the
    // return type `T`; it is written before any further heap allocation.
    unsafe { ctx.set_return_raw(0, value.as_uninit_slice())? };
    Ok(NativeStatus::Success)
}

/// Natives for the `from_bcs` and `util` modules.
pub fn make_all_from_bytes_natives<F: NativeContextFamily>() -> Vec<NativeEntry<F>> {
    polymorphic_natives![
        ("0x1::from_bcs::from_bytes", native_from_bytes),
        ("0x1::util::from_bytes", native_from_bytes),
    ]
}
