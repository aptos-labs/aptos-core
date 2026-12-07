// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

// Copyright (c) The Diem Core Contributors
// Copyright (c) The Move Contributors
// SPDX-License-Identifier: Apache-2.0

use crate::string_utils::native_format_debug;
use aptos_native_interface::{
    safely_pop_arg, RawSafeNative, SafeNativeBuilder, SafeNativeContext, SafeNativeError,
    SafeNativeResult,
};
use move_binary_format::errors::PartialVMError;
use move_vm_runtime::native_functions::NativeFunction;
#[allow(unused_imports)]
use move_vm_types::{
    loaded_data::runtime_types::Type,
    natives::function::NativeResult,
    values::{Reference, Struct, Value},
};
use smallvec::{smallvec, SmallVec};
use std::collections::VecDeque;

/***************************************************************************************************
 * native fun print
 *
 **************************************************************************************************/
#[inline]
fn native_print(
    _context: &mut SafeNativeContext,
    ty_args: &[Type],
    mut args: VecDeque<Value>,
) -> SafeNativeResult<SmallVec<[Value; 1]>> {
    debug_assert!(ty_args.is_empty());
    debug_assert!(args.len() == 1);

    let should_print = cfg!(feature = "testing");

    if should_print {
        let val = safely_pop_arg!(args, Struct);
        let bytes = val
            .unpack()
            .map_err(SafeNativeError::InvariantViolation)?
            .next()
            .ok_or_else(|| {
                SafeNativeError::InvariantViolation(PartialVMError::new_invariant_violation(
                    "String has one field",
                ))
            })?
            .value_as::<Vec<u8>>()
            .map_err(SafeNativeError::InvariantViolation)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| {
            SafeNativeError::InvariantViolation(PartialVMError::new_invariant_violation(
                "Every string must be UTF-8",
            ))
        })?;

        println!("[debug] {text}");
    }

    Ok(smallvec![])
}

/***************************************************************************************************
 * native fun print_stack_trace
 *
 **************************************************************************************************/
#[inline]
fn native_stack_trace(
    context: &mut SafeNativeContext,
    ty_args: &[Type],
    args: VecDeque<Value>,
) -> SafeNativeResult<SmallVec<[Value; 1]>> {
    debug_assert!(ty_args.is_empty());
    debug_assert!(args.is_empty());

    let mut s = String::new();

    let should_print = cfg!(feature = "testing");

    if should_print {
        context.print_stack_trace(&mut s)?;
    }

    let move_str = Value::struct_(Struct::pack(vec![Value::vector_u8(s.into_bytes())]));
    Ok(smallvec![move_str])
}

#[inline]
fn native_old_debug_print(
    context: &mut SafeNativeContext,
    ty_args: &[Type],
    mut args: VecDeque<Value>,
) -> SafeNativeResult<SmallVec<[Value; 1]>> {
    let should_print = cfg!(feature = "testing");

    if should_print {
        let x = safely_pop_arg!(args, Reference);
        let val = x.read_ref().map_err(SafeNativeError::InvariantViolation)?;
        let Some(ty) = ty_args.first() else {
            return Err(SafeNativeError::InvariantViolation(
                PartialVMError::new_invariant_violation("wrong number of type arguments"),
            ));
        };

        println!("[debug] {}", native_format_debug(context, ty, val)?);
    }
    Ok(smallvec![])
}

#[inline]
fn native_old_print_stacktrace(
    context: &mut SafeNativeContext,
    ty_args: &[Type],
    args: VecDeque<Value>,
) -> SafeNativeResult<SmallVec<[Value; 1]>> {
    debug_assert!(ty_args.is_empty());
    debug_assert!(args.is_empty());

    let should_print = cfg!(feature = "testing");

    if should_print {
        let mut s = String::new();
        context.print_stack_trace(&mut s)?;
        println!("{}", s);
    }
    Ok(smallvec![])
}

/***************************************************************************************************
 * module
 **************************************************************************************************/
pub fn make_all(
    builder: &SafeNativeBuilder,
) -> impl Iterator<Item = (String, NativeFunction)> + '_ {
    let natives = [
        ("native_print", native_print as RawSafeNative),
        ("native_stack_trace", native_stack_trace),
        // For re-playability on-chain we still implement the old versions of these functions
        ("print", native_old_debug_print),
        ("print_stack_trace", native_old_print_stacktrace),
    ];

    builder.make_named_natives(natives)
}
