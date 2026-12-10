//! `rustCast( type, value )` and `javaCast( type, value )`: converting a value to a named primitive type.
//!
//! MatchBox values are Rust values, so the conversion is Rust's. `rustCast` follows the `as` operator: integers wrap to
//! the width of the target (`300` as `u8` is `44`), a fractional number saturates (`-1.5` as `u8` is `0`, `NaN` is `0`),
//! and a string is parsed with `str::parse`. `javaCast` is the BoxLang function of the same name; it names Java types
//! and is a polyfill for the Rust ones, with BoxLang's own rules on top: a conversion to `int`, `long` or `short` that
//! overflows is an error, `byte` wraps like Java's `(byte)`, and a `null` stays `null`.

use super::NativeBif;
use crate::types::{BxVM, BxValue};
use std::collections::HashMap;

/// The primitive types a cast can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Primitive {
    /// A signed integer of the given number of bits (8, 16, 32 or 64).
    Signed(u8),
    /// An unsigned integer of the given number of bits (8, 16, 32 or 64).
    Unsigned(u8),
    /// `f32`.
    Float32,
    /// `f64`.
    Float64,
    /// `bool`.
    Boolean,
    /// One character, as text.
    Char,
    /// Text.
    Text,
    /// Nothing: the result is `null`.
    Null,
}

/// The primitive named by a Rust type, case-insensitively: `i8` to `i64` and `isize`, `u8` to `u64` and `usize`, `f32`,
/// `f64`, `bool`, `char`, `String` and `str`, and `()` or `null` for nothing.
///
/// ```
/// use matchbox_vm::bifs::cast::{rust_primitive, Primitive};
/// assert_eq!(rust_primitive("U8"), Some(Primitive::Unsigned(8)));
/// assert_eq!(rust_primitive("usize"), Some(Primitive::Unsigned(64)));
/// assert_eq!(rust_primitive("nonsense"), None);
/// ```
pub fn rust_primitive(name: &str) -> Option<Primitive> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "i8" => Primitive::Signed(8),
        "i16" => Primitive::Signed(16),
        "i32" => Primitive::Signed(32),
        "i64" | "isize" => Primitive::Signed(64),
        "u8" => Primitive::Unsigned(8),
        "u16" => Primitive::Unsigned(16),
        "u32" => Primitive::Unsigned(32),
        "u64" | "usize" => Primitive::Unsigned(64),
        "f32" => Primitive::Float32,
        "f64" => Primitive::Float64,
        "bool" => Primitive::Boolean,
        "char" => Primitive::Char,
        "string" | "str" => Primitive::Text,
        "()" | "null" => Primitive::Null,
        _ => return None,
    })
}

/// Wraps the integer `value` to `bits` bits, signed or not, as the Rust `as` operator does between integer types.
///
/// ```
/// use matchbox_vm::bifs::cast::wrap_integer;
/// assert_eq!(wrap_integer(300, 8, false), 44);
/// assert_eq!(wrap_integer(200, 8, true), -56);
/// assert_eq!(wrap_integer(-1, 8, false), 255);
/// ```
pub fn wrap_integer(value: i64, bits: u8, signed: bool) -> i64 {
    if bits >= 64 {
        return value;
    }
    let mask = (1i64 << bits) - 1;
    let wrapped = value & mask;
    if signed && wrapped >> (bits - 1) == 1 { wrapped - (1i64 << bits) } else { wrapped }
}

/// A number as Rust's `as` sees it: a whole number that fits `i64` is an integer, anything else a float.
enum Number {
    /// A whole number.
    Whole(i64),
    /// A number with a fraction, or too large for `i64`.
    Fraction(f64),
}

/// Classifies `value` as a whole or fractional number.
fn classify(value: f64) -> Number {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9.2e18 { Number::Whole(value as i64) } else { Number::Fraction(value) }
}

/// The number a value stands for: a number as it is, a boolean as 1 or 0, a string parsed as a number.
///
/// # Errors
/// Fails when the value is a string that is not a number, or is not a simple value.
fn number_of(vm: &dyn BxVM, value: BxValue) -> Result<f64, String> {
    if value.is_int() {
        Ok(value.as_int() as f64)
    } else if value.is_number() {
        Ok(value.as_number())
    } else if value.is_bool() {
        Ok(if value.as_bool() { 1.0 } else { 0.0 })
    } else if vm.is_string_value(value) {
        let text = vm.to_string(value);
        text.trim().parse::<f64>().map_err(|_| format!("Can't cast [{text}] to a number."))
    } else {
        Err("Can't cast a value that is not a simple value to a number.".to_string())
    }
}

/// Casts a number to an integer type with Rust's `as`: integers wrap, a fraction saturates and `NaN` is `0`.
fn rust_as_integer(number: f64, bits: u8, signed: bool) -> f64 {
    match classify(number) {
        Number::Whole(whole) => wrap_integer(whole, bits, signed) as f64,
        Number::Fraction(fraction) => match (bits, signed) {
            (8, true) => fraction as i8 as f64,
            (16, true) => fraction as i16 as f64,
            (32, true) => fraction as i32 as f64,
            (_, true) => fraction as i64 as f64,
            (8, false) => fraction as u8 as f64,
            (16, false) => fraction as u16 as f64,
            (32, false) => fraction as u32 as f64,
            (_, false) => fraction as u64 as f64,
        },
    }
}

/// Casts `value` to `primitive` with the semantics of Rust's `as` and `str::parse`.
///
/// # Errors
/// Fails when a string or other value cannot stand for the number or boolean asked for.
fn cast_as_rust(vm: &mut dyn BxVM, primitive: Primitive, value: BxValue) -> Result<BxValue, String> {
    Ok(match primitive {
        Primitive::Null => BxValue::new_null(),
        Primitive::Signed(bits) => BxValue::new_number(rust_as_integer(number_of(vm, value)?, bits, true)),
        Primitive::Unsigned(bits) => BxValue::new_number(rust_as_integer(number_of(vm, value)?, bits, false)),
        Primitive::Float32 => BxValue::new_number(number_of(vm, value)? as f32 as f64),
        Primitive::Float64 => BxValue::new_number(number_of(vm, value)?),
        Primitive::Boolean => BxValue::new_bool(boolean_of(vm, value)?),
        Primitive::Char => {
            let text = vm.to_string(value);
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(only), None) => BxValue::new_ptr(vm.string_new(only.to_string())),
                _ => return Err(format!("Can't cast [{text}] to a char: it is not exactly one character.")),
            }
        }
        Primitive::Text => BxValue::new_ptr(vm.string_new(vm.to_string(value))),
    })
}

/// The truth of a value, as BoxLang reads it: booleans, numbers (zero is false), and the strings `true`, `false`, `yes`
/// and `no`.
///
/// # Errors
/// Fails for a string that is none of those.
fn boolean_of(vm: &dyn BxVM, value: BxValue) -> Result<bool, String> {
    if value.is_bool() {
        return Ok(value.as_bool());
    }
    if value.is_number() || value.is_int() {
        return number_of(vm, value).map(|number| number != 0.0);
    }
    let text = vm.to_string(value);
    match text.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" => Ok(true),
        "false" | "no" => Ok(false),
        other => other.parse::<f64>().map(|number| number != 0.0).map_err(|_| format!("String [{text}] cannot be cast to a boolean")),
    }
}

/// Raises the typed exception BoxLang throws for a failed cast and returns its message.
fn cast_error(vm: &mut dyn BxVM, message: String) -> String {
    let _ = vm.raise_typed_exception("BoxCastException", &message, "");
    message
}

/// `rustCast( type, value )`.
///
/// # Errors
/// Fails for a type that is not a Rust primitive, or a value that cannot be converted to it.
fn rust_cast(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let [type_name, value] = args else { return Err("rustCast() expects 2 arguments: (type, value)".to_string()) };
    let type_name = vm.to_string(*type_name);
    if value.is_null() {
        return Ok(BxValue::new_null());
    }
    let Some(primitive) = rust_primitive(&type_name) else {
        return Err(cast_error(vm, format!("Could not cast to [{type_name}]: it is not a Rust primitive type (i8 to i64, u8 to u64, f32, f64, bool, char, String).")));
    };
    cast_as_rust(vm, primitive, *value).map_err(|message| cast_error(vm, message))
}

/// `javaCast( type, value )`: a Java type name, converted by the Rust primitive it stands for, with BoxLang's rules.
///
/// # Errors
/// Fails with a `BoxCastException` for a type it does not know, and for a value outside the range of `int`, `long` or
/// `short`, or that is not a number or boolean when one is needed.
fn java_cast(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let [type_name, value] = args else { return Err("javaCast() expects 2 arguments: (type, variable)".to_string()) };
    let type_name = vm.to_string(*type_name);
    if value.is_null() {
        return Ok(BxValue::new_null());
    }
    let lower = type_name.trim().to_ascii_lowercase();
    // Java array types and `array` keep an array as it is.
    if lower.ends_with("[]") || lower == "array" {
        if vm.is_array_value(*value) {
            return Ok(*value);
        }
        return Err(cast_error(vm, "Can't cast [String] to a Array.".to_string()));
    }
    if lower == "struct" {
        if vm.is_struct_value(*value) {
            return Ok(*value);
        }
        let message = format!("Can't cast [{}] to a Struct.", vm.to_string(*value));
        return Err(cast_error(vm, message));
    }
    let result = match lower.as_str() {
        "null" => Ok(BxValue::new_null()),
        // Truncate toward zero, then the range of the Java type decides.
        "int" | "integer" | "long" | "short" => {
            let (bits, name, plural) = match lower.as_str() {
                "long" => (64u8, "long", "longs"),
                "short" => (16, "short", "shorts"),
                _ => (32, "int", "integers"),
            };
            let number = number_of(vm, *value).map_err(|_| format!("Can't cast [{}] to a {name}.", vm.to_string(*value)));
            number.and_then(|number| {
                let truncated = number.trunc();
                let limit = 2f64.powi(i32::from(bits) - 1);
                if truncated.is_nan() || truncated < -limit || truncated >= limit {
                    Err(format!("Can't cast [{}] to a {name}. Value is outside the range of valid {plural}.", vm.to_string(*value)))
                } else {
                    Ok(BxValue::new_number(truncated))
                }
            })
        }
        // Java's `(byte)` wraps.
        "byte" => number_of(vm, *value)
            .map(|number| BxValue::new_number(rust_as_integer(number.trunc(), 8, true)))
            .map_err(|_| format!("Can't cast [{}] to a byte.", vm.to_string(*value))),
        "double" | "bigdecimal" | "numeric" | "number" => cast_as_rust(vm, Primitive::Float64, *value),
        "float" => cast_as_rust(vm, Primitive::Float32, *value),
        "biginteger" => number_of(vm, *value).map(|number| BxValue::new_number(number.trunc())),
        "boolean" => cast_as_rust(vm, Primitive::Boolean, *value),
        "string" => cast_as_rust(vm, Primitive::Text, *value),
        "char" | "character" => cast_as_rust(vm, Primitive::Char, *value),
        other => Err(format!("Could not cast object [{}] to type [{other}]", if value.is_number() || value.is_int() { "Number<Integer>" } else { "String" })),
    };
    result.map_err(|message| cast_error(vm, message))
}

/// Adds `rustCast` and `javaCast` to `bifs`.
pub fn register_cast_bifs(bifs: &mut HashMap<String, NativeBif>) {
    bifs.insert("rustcast".to_string(), NativeBif { func: rust_cast, params: params!["type", "value"] });
    bifs.insert("javacast".to_string(), NativeBif { func: java_cast, params: params!["type", "variable"] });
}
