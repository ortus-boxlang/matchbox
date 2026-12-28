//! The conversions behind a navigator's typed getters (`getAsString`, `getAsInteger` and the rest), with the results
//! and error messages BoxLang's casters give, as recorded from BoxLang.
//!
//! A missing value is null here: `getAsDouble` and `getAsBoolean` turn it into `0` and `false`, and every other getter
//! fails with `Can't cast null to a ...`. Every failure is raised as a `BoxCastException`.

use crate::types::{BxVM, BxValue};

/// The type a typed getter converts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    /// `getAsString`
    String,
    /// `getAsBoolean`
    Boolean,
    /// `getAsInteger`: a 32-bit whole number.
    Integer,
    /// `getAsLong`: a 64-bit whole number.
    Long,
    /// `getAsDouble`
    Double,
    /// `getAsDate`
    Date,
    /// `getAsStruct`
    Struct,
    /// `getAsArray`
    Array,
    /// `getAsKey`: a string, as MatchBox has no separate key type.
    Key,
}

impl Target {
    /// The target of a lowercased typed getter name, or `None` when the name is not one.
    pub(super) fn of_method(name: &str) -> Option<Self> {
        Some(match name {
            "getasstring" => Self::String,
            "getasboolean" => Self::Boolean,
            "getasinteger" => Self::Integer,
            "getaslong" => Self::Long,
            "getasdouble" => Self::Double,
            "getasdate" => Self::Date,
            "getasstruct" => Self::Struct,
            "getasarray" => Self::Array,
            "getaskey" => Self::Key,
            _ => return None,
        })
    }
}

/// Converts `value` to `target`.
///
/// # Errors
///
/// Fails with BoxLang's message, raised as a `BoxCastException`, when the value cannot be converted.
pub(super) fn convert(vm: &mut dyn BxVM, target: Target, value: BxValue) -> Result<BxValue, String> {
    let result = match target {
        Target::String | Target::Key => to_string(vm, value).map(|text| BxValue::new_ptr(vm.string_new(text))),
        Target::Boolean => to_boolean(vm, value).map(BxValue::new_bool),
        Target::Integer => to_whole(vm, value, "int", "integers", f64::from(i32::MIN), f64::from(i32::MAX)).map(|n| BxValue::new_int(n as i32)),
        Target::Long => to_whole(vm, value, "long", "longs", i64::MIN as f64, i64::MAX as f64).map(BxValue::new_number),
        Target::Double => to_double(vm, value).map(BxValue::new_number),
        Target::Date => to_date(vm, value),
        Target::Struct => kept(vm, value, vm.is_struct_value(value), "Struct"),
        Target::Array => kept(vm, value, vm.is_array_value(value), "Array"),
    };
    result.map_err(|message| {
        let _ = vm.raise_typed_exception("BoxCastException", &message, "");
        message
    })
}

/// BoxLang's `StringCaster`: a simple value as its text.
///
/// # Errors
///
/// Fails for null, a struct and an array.
pub(super) fn to_string(vm: &dyn BxVM, value: BxValue) -> Result<String, String> {
    if value.is_null() {
        Err("Can't cast null to a string.".to_string())
    } else if vm.is_struct_value(value) {
        Err("Can't cast Struct to a string.".to_string())
    } else if vm.is_array_value(value) {
        Err("Can't cast Array to a string.".to_string())
    } else {
        Ok(vm.to_string(value))
    }
}

/// Reads text as a double the way BoxLang's `DoubleCaster` does: a number, or `true`/`yes` as 1 and `false`/`no`
/// as 0, ignoring case and surrounding space. `None` when the text is none of those.
pub(super) fn text_to_double(text: &str) -> Option<f64> {
    let text = text.trim();
    match text.to_ascii_lowercase().as_str() {
        "true" | "yes" => Some(1.0),
        "false" | "no" => Some(0.0),
        _ => {
            let numeric = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'));
            if numeric { text.parse().ok() } else { None }
        }
    }
}

/// BoxLang's `DoubleCaster`: null is 0, a boolean is 1 or 0, and text goes through [`text_to_double`].
///
/// # Errors
///
/// Fails for text that is not a number or a boolean word, and for anything that is not a simple value.
pub(super) fn to_double(vm: &dyn BxVM, value: BxValue) -> Result<f64, String> {
    if value.is_null() {
        Ok(0.0)
    } else if value.is_int() {
        Ok(f64::from(value.as_int()))
    } else if value.is_number() {
        Ok(value.as_number())
    } else if value.is_bool() {
        Ok(if value.as_bool() { 1.0 } else { 0.0 })
    } else {
        let text = vm.to_string(value);
        let simple = vm.is_string_value(value);
        simple.then(|| text_to_double(&text)).flatten().ok_or_else(|| format!("Can't cast [{text}] to a double."))
    }
}

/// BoxLang's `BooleanCaster`: null is false, a number is true unless 0, a struct or an array is true, and text is
/// `true`/`yes`, `false`/`no` (any case) or a number.
///
/// # Errors
///
/// Fails for any other text.
fn to_boolean(vm: &dyn BxVM, value: BxValue) -> Result<bool, String> {
    if value.is_null() {
        return Ok(false);
    }
    if value.is_bool() {
        return Ok(value.as_bool());
    }
    if vm.is_struct_value(value) || vm.is_array_value(value) {
        return Ok(true);
    }
    let text = vm.to_string(value);
    if value.is_int() || value.is_number() {
        return Ok(to_double(vm, value)? != 0.0);
    }
    text_to_double(&text).map(|number| number != 0.0).ok_or_else(|| format!("String [{text}] cannot be cast to a boolean"))
}

/// BoxLang's `IntegerCaster` and `LongCaster`: a whole number within `min..=max`, from a number, a boolean (1 or 0)
/// or numeric text.
///
/// # Errors
///
/// Fails for null, a fraction, text that is not a number, a value out of range, and anything not simple.
fn to_whole(vm: &dyn BxVM, value: BxValue, name: &str, plural: &str, min: f64, max: f64) -> Result<f64, String> {
    if value.is_null() {
        return Err(format!("Can't cast null to a {name}."));
    }
    let text = vm.to_string(value);
    let number = if value.is_bool() {
        Some(if value.as_bool() { 1.0 } else { 0.0 })
    } else if value.is_int() {
        Some(f64::from(value.as_int()))
    } else if value.is_number() {
        Some(value.as_number())
    } else if vm.is_string_value(value) && !matches!(text.trim().to_ascii_lowercase().as_str(), "true" | "yes" | "false" | "no") {
        text_to_double(&text)
    } else {
        None
    };
    let number = number.filter(|number| number.fract() == 0.0).ok_or_else(|| format!("Can't cast [{}] to a {name}.", text.trim()))?;
    if number < min || number > max {
        return Err(format!("Can't cast [{}] to a {name}. Value is outside the range of valid {plural}.", text.trim()));
    }
    Ok(number)
}

/// BoxLang's `DateTimeCaster`: a date as it is, or text parsed as a date.
///
/// # Errors
///
/// Fails for null and for anything that is not a date or text that reads as one.
fn to_date(vm: &mut dyn BxVM, value: BxValue) -> Result<BxValue, String> {
    if value.is_null() {
        return Err("Can't cast null to a DateTime.".to_string());
    }
    if vm.datetime_instant(value).is_some() {
        return Ok(value);
    }
    let text = vm.to_string(value);
    let invalid = || format!("Can't cast [{text}] to a DateTime.");
    if !vm.is_string_value(value) || text.trim().is_empty() || text_to_double(&text).is_some() {
        return Err(invalid());
    }
    crate::bifs::parse_date_time_bif(vm, &[value]).map_err(|_| invalid())
}

/// The value itself when it already is a struct or an array (`ok`), and BoxLang's cast error otherwise.
///
/// # Errors
///
/// Fails with `Can't cast null to a {target}.` or `Can't cast [{type}] to a {target}.` when `ok` is false.
fn kept(vm: &dyn BxVM, value: BxValue, ok: bool, target: &str) -> Result<BxValue, String> {
    if ok {
        return Ok(value);
    }
    if value.is_null() {
        return Err(format!("Can't cast null to a {target}."));
    }
    let kind = if vm.is_struct_value(value) {
        "Struct"
    } else if vm.is_array_value(value) {
        "Array"
    } else if value.is_bool() {
        "Boolean"
    } else if value.is_int() || (value.is_number() && value.as_number().fract() == 0.0) {
        "Number<Integer>"
    } else if value.is_number() {
        "Number<java.math.BigDecimal>"
    } else if vm.datetime_instant(value).is_some() {
        "DateTime"
    } else {
        "String"
    };
    Err(format!("Can't cast [{kind}] to a {target}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_to_double_reads_numbers_and_boolean_words() {
        assert_eq!(text_to_double(" 5 "), Some(5.0));
        assert_eq!(text_to_double("-7"), Some(-7.0));
        assert_eq!(text_to_double("YES"), Some(1.0));
        assert_eq!(text_to_double("no"), Some(0.0));
        assert_eq!(text_to_double("abc"), None);
        assert_eq!(text_to_double(""), None);
        assert_eq!(text_to_double("inf"), None);
    }

    #[test]
    fn typed_getter_names_map_to_targets() {
        assert_eq!(Target::of_method("getasinteger"), Some(Target::Integer));
        assert_eq!(Target::of_method("getaskey"), Some(Target::Key));
        assert_eq!(Target::of_method("get"), None);
    }
}
