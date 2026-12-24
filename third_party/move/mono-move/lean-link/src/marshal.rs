// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Translation between the stable value schema and MonoMove's BCS
//! representation.
//!
//! Arguments are encoded against the parameter types of the loaded function,
//! which decide the position of an enum variant; a scalar is encoded from the
//! value schema alone, so a mismatch between its declared width and the
//! function's signature surfaces as a placement failure inside MonoMove rather
//! than as adapter-side guessing. Results are serialized by the
//! runtime against the loaded return type (the BCS inverse of placement)
//! and decoded here against the same type; a shape the adapter cannot yet
//! decode is an explicit error, never a silently wrong value.

use crate::payload::Value;
use mono_move_core::{
    struct_tag_of,
    types::{type_to_string, view_name, view_type, InternedType, Type},
    FieldValueLayout, LayoutKind, LayoutProvider, VariantValueLayout,
};
use mono_move_runtime::CompletedCall;
use move_core_types::{
    account_address::AccountAddress,
    int256::{I256, U256},
};

/// Encodes one value as the BCS bytes of a parameter of type `ty`. The type
/// supplies only what the value schema leaves open: the position of an enum
/// variant, which the schema names.
pub fn encode_bcs(
    layouts: &impl LayoutProvider,
    value: &Value,
    ty: InternedType,
) -> Result<Vec<u8>, String> {
    match value {
        Value::Unit => Ok(vec![]),
        Value::Bool { value } => Ok(vec![u8::from(*value)]),
        Value::Integer {
            width,
            signed,
            value,
        } => encode_integer(*width, *signed, value),
        Value::Address { value } => Ok(parse_address(value)?.into_bytes().to_vec()),
        Value::Signer { .. } => Err("a signer is an argument of its own".to_string()),
        Value::Vector { elements } => {
            let Type::Vector { elem } = view_type(ty) else {
                return Err(mismatch("a vector", ty));
            };
            let mut out = uleb128(elements.len() as u64);
            for element in elements {
                out.extend(encode_bcs(layouts, element, *elem)?);
            }
            Ok(out)
        },
        Value::Nominal {
            name,
            variant,
            fields,
        } => {
            if nominal_name(ty).as_ref() != Some(name) {
                return Err(mismatch(name, ty));
            }
            let layout = layouts
                .layout_by_ty(ty)
                .ok_or_else(|| format!("{name} has no published layout"))?;
            let (mut out, body) = match (&layout.kind, variant) {
                (LayoutKind::Struct { fields }, None) => (vec![], &fields[..]),
                (LayoutKind::FrozenEnum { variants, .. }, Some(variant)) => {
                    let tag = variants
                        .iter()
                        .position(|declared| view_name(declared.name) == variant)
                        .ok_or_else(|| format!("{name} has no variant {variant}"))?;
                    (
                        uleb128(tag as u64),
                        variant_fields(layouts, &variants[tag])?,
                    )
                },
                _ => return Err(mismatch(name, ty)),
            };
            if variant.is_none() && is_empty_struct(layouts, body) && fields.is_empty() {
                return Ok(vec![0]);
            }
            if body.len() != fields.len() {
                return Err(format!(
                    "{name} has {} fields, not {}",
                    body.len(),
                    fields.len()
                ));
            }
            for (declared, field) in body.iter().zip(fields) {
                out.extend(encode_bcs(layouts, field, field_type(layouts, declared)?)?);
            }
            Ok(out)
        },
    }
}

/// The diagnostic for a value that is not of its parameter's type.
fn mismatch(value: &str, ty: InternedType) -> String {
    format!("{value} is not a value of type {}", type_to_string(ty))
}

/// The name of a struct or enum type, without its type arguments.
fn nominal_name(ty: InternedType) -> Option<String> {
    let tag = struct_tag_of(ty)?;
    Some(format!(
        "{}::{}::{}",
        tag.address.to_hex_literal(),
        tag.module,
        tag.name
    ))
}

/// The fields of an enum variant's body.
fn variant_fields<'l>(
    layouts: &'l impl LayoutProvider,
    variant: &VariantValueLayout,
) -> Result<&'l [FieldValueLayout], String> {
    match layouts.layout(variant.id).map(|layout| &layout.kind) {
        Some(LayoutKind::Struct { fields }) => Ok(fields),
        _ => Err(format!(
            "variant {} has no published layout",
            view_name(variant.name)
        )),
    }
}

/// The type of a field. References and function values share one layout, which
/// names no type.
fn field_type(
    layouts: &impl LayoutProvider,
    field: &FieldValueLayout,
) -> Result<InternedType, String> {
    layouts
        .layout(field.id)
        .and_then(|layout| layout.ty)
        .ok_or_else(|| {
            format!(
                "field {} holds a value not supported by the adapter",
                view_name(field.name)
            )
        })
}

/// Whether these are the fields of a struct declared without any: bytecode has
/// no such struct, so the compiler gives it one `bool` named `dummy_field`.
fn is_empty_struct(layouts: &impl LayoutProvider, fields: &[FieldValueLayout]) -> bool {
    matches!(fields, [field] if view_name(field.name) == "dummy_field"
        && matches!(layouts.layout(field.id).map(|layout| &layout.kind), Some(LayoutKind::Bool)))
}

/// Parses an address written as a canonical `0x…` hex literal.
pub fn parse_address(text: &str) -> Result<AccountAddress, String> {
    AccountAddress::from_hex_literal(text).map_err(|error| format!("{error}"))
}

/// Encodes a decimal integer literal as `width`-wide little-endian BCS.
fn encode_integer(width: u16, signed: bool, text: &str) -> Result<Vec<u8>, String> {
    if !matches!(width, 8 | 16 | 32 | 64 | 128 | 256) {
        return Err(format!("{width}-bit integers are not supported"));
    }
    let byte_width = width as usize / 8;
    if signed {
        if width == 256 {
            let value: I256 = text
                .parse()
                .map_err(|_| format!("invalid signed integer literal {text:?}"))?;
            return Ok(value.to_le_bytes().to_vec());
        }
        let value: i128 = text
            .parse()
            .map_err(|_| format!("invalid signed integer literal {text:?}"))?;
        let limit = 1i128 << (width - 1);
        if !(-limit..=limit - 1).contains(&value) {
            return Err(format!(
                "signed integer {value} does not fit in {width} bits"
            ));
        }
        Ok(value.to_le_bytes()[..byte_width].to_vec())
    } else {
        if width == 256 {
            let value: U256 = text
                .parse()
                .map_err(|_| format!("invalid unsigned integer literal {text:?}"))?;
            return Ok(value.to_le_bytes().to_vec());
        }
        let value: u128 = text
            .parse()
            .map_err(|_| format!("invalid unsigned integer literal {text:?}"))?;
        if width < 128 && value >= 1u128 << width {
            return Err(format!(
                "unsigned integer {value} does not fit in {width} bits"
            ));
        }
        Ok(value.to_le_bytes()[..byte_width].to_vec())
    }
}

/// Writes `value` as its ULEB128 encoding, the BCS vector length prefix.
fn uleb128(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

/// Decodes the root frame's results against the loaded return types.
///
/// The runtime serializes each completed call's results to BCS by their
/// return types; this decodes those bytes back into the value schema.
pub fn read_root_results(
    layouts: &impl LayoutProvider,
    call: &CompletedCall<'_, '_>,
) -> Result<Vec<Value>, String> {
    call.bcs_serialize_return_values()
        .map_err(|error| format!("{error}"))?
        .iter()
        .map(|(ty, bytes)| decode_bcs(layouts, bytes, *ty))
        .collect()
}

/// Strictly decodes a complete BCS value of the given type.
pub fn decode_bcs(
    layouts: &impl LayoutProvider,
    bytes: &[u8],
    ty: InternedType,
) -> Result<Value, String> {
    let mut cursor = 0;
    let value = decode_value(layouts, bytes, &mut cursor, ty)?;
    if cursor != bytes.len() {
        return Err(format!(
            "BCS value of this type decodes {cursor} of {} bytes",
            bytes.len()
        ));
    }
    Ok(value)
}

/// Decodes one value of `ty` starting at `cursor`, advancing it.
fn decode_value(
    layouts: &impl LayoutProvider,
    bytes: &[u8],
    cursor: &mut usize,
    interned: InternedType,
) -> Result<Value, String> {
    let ty = view_type(interned);
    match ty {
        Type::Bool => {
            let byte = take(bytes, cursor, 1)?[0];
            Ok(Value::Bool { value: byte != 0 })
        },
        Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::U128 => {
            let width = int_width(ty);
            let raw = read_le_u128(bytes, cursor, width as usize / 8)?;
            Ok(integer_value(width, false, raw.to_string()))
        },
        Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::I128 => {
            let width = int_width(ty);
            let raw = read_le_u128(bytes, cursor, width as usize / 8)?;
            let limit = 1u128 << (width - 1);
            let signed = if raw >= limit {
                (raw as i128).wrapping_sub(1i128 << width)
            } else {
                raw as i128
            };
            Ok(integer_value(width, true, signed.to_string()))
        },
        Type::U256 => {
            let raw = U256::from_le_bytes(take_fixed::<32>(bytes, cursor)?);
            Ok(integer_value(256, false, raw.to_string()))
        },
        Type::I256 => {
            let raw = I256::from_le_bytes(take_fixed::<32>(bytes, cursor)?);
            Ok(integer_value(256, true, raw.to_string()))
        },
        Type::Address => {
            let raw = take_fixed::<{ AccountAddress::LENGTH }>(bytes, cursor)?;
            Ok(Value::Address {
                value: AccountAddress::new(raw).to_hex_literal(),
            })
        },
        Type::Vector { elem } => {
            let len = read_uleb128(bytes, cursor)?;
            let mut elements = Vec::new();
            for _ in 0..len {
                elements.push(decode_value(layouts, bytes, cursor, *elem)?);
            }
            Ok(Value::Vector { elements })
        },
        Type::Nominal { .. } => {
            let name = nominal_name(interned)
                .ok_or_else(|| format!("{} has no name", type_to_string(interned)))?;
            let layout = layouts
                .layout_by_ty(interned)
                .ok_or_else(|| format!("{name} has no published layout"))?;
            let (variant, declared) = match &layout.kind {
                LayoutKind::Struct { fields } => (None, &fields[..]),
                LayoutKind::FrozenEnum { variants, .. } => {
                    let tag = read_uleb128(bytes, cursor)?;
                    let variant = variants
                        .get(tag as usize)
                        .ok_or_else(|| format!("{name} has no variant {tag}"))?;
                    (
                        Some(view_name(variant.name).to_string()),
                        variant_fields(layouts, variant)?,
                    )
                },
                _ => return Err(format!("{name} has the layout of no struct or enum")),
            };
            let mut fields = Vec::new();
            for field in declared {
                let ty = field_type(layouts, field)?;
                fields.push(decode_value(layouts, bytes, cursor, ty)?);
            }
            if variant.is_none() && is_empty_struct(layouts, declared) {
                fields.clear();
            }
            Ok(Value::Nominal {
                name,
                variant,
                fields,
            })
        },
        other => Err(format!(
            "a {} value is not yet supported by the adapter",
            describe_type(other)
        )),
    }
}

/// The bit width of a supported integer type.
fn int_width(ty: &Type) -> u16 {
    match ty {
        Type::U8 | Type::I8 => 8,
        Type::U16 | Type::I16 => 16,
        Type::U32 | Type::I32 => 32,
        Type::U64 | Type::I64 => 64,
        Type::U128 | Type::I128 => 128,
        _ => unreachable!("int_width is only called for integer types"),
    }
}

/// Takes `n` bytes at `cursor`.
fn take<'b>(bytes: &'b [u8], cursor: &mut usize, n: usize) -> Result<&'b [u8], String> {
    let end = cursor
        .checked_add(n)
        .filter(|end| *end <= bytes.len())
        .ok_or_else(|| format!("BCS input ends inside a value at byte {cursor}"))?;
    let slice = &bytes[*cursor..end];
    *cursor = end;
    Ok(slice)
}

/// Takes a fixed-width slice at `cursor`.
fn take_fixed<const N: usize>(bytes: &[u8], cursor: &mut usize) -> Result<[u8; N], String> {
    let slice = take(bytes, cursor, N)?;
    let mut out = [0; N];
    out.copy_from_slice(slice);
    Ok(out)
}

/// Reads `n` little-endian bytes as a `u128` at `cursor`.
fn read_le_u128(bytes: &[u8], cursor: &mut usize, n: usize) -> Result<u128, String> {
    let slice = take(bytes, cursor, n)?;
    Ok(slice
        .iter()
        .enumerate()
        .fold(0u128, |acc, (i, byte)| acc | (u128::from(*byte)) << (8 * i)))
}

/// Reads a ULEB128 length at `cursor`.
fn read_uleb128(bytes: &[u8], cursor: &mut usize) -> Result<u64, String> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = take(bytes, cursor, 1)?[0];
        value |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err("BCS vector length is not a valid ULEB128".to_string())
}

/// Names a type in the unsupported-shape diagnostic; the runtime `Type` does
/// not implement `Debug`.
fn describe_type(ty: &Type) -> &'static str {
    match ty {
        Type::Bool => "bool",
        Type::U8 => "u8",
        Type::U16 => "u16",
        Type::U32 => "u32",
        Type::U64 => "u64",
        Type::U128 => "u128",
        Type::U256 => "u256",
        Type::I8 => "i8",
        Type::I16 => "i16",
        Type::I32 => "i32",
        Type::I64 => "i64",
        Type::I128 => "i128",
        Type::I256 => "i256",
        Type::Address => "address",
        Type::Signer => "signer",
        Type::Vector { .. } => "vector",
        Type::Nominal { .. } => "nominal",
        Type::ImmutRef { .. } => "immutable reference",
        Type::MutRef { .. } => "mutable reference",
        Type::Function { .. } => "function",
        Type::TypeParam { .. } => "type parameter",
    }
}

fn integer_value(width: u16, signed: bool, value: String) -> Value {
    Value::Integer {
        width,
        signed,
        value,
    }
}
