//! Cache configuration and BoxLang's property coercion.

use std::fmt;

/// A configuration value after coercion.
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigValue {
    /// A 32-bit integer property such as `maxObjects`.
    Int(i32),
    /// A boolean property such as `useLastAccessTimeouts`.
    Bool(bool),
    /// Everything else, including unknown properties and policy or store names.
    Str(String),
}

/// A property value that could not be cast. The message is BoxLang's own text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// The default properties of BoxCacheProvider, in BoxLang's order.
fn defaults() -> Vec<(&'static str, ConfigValue)> {
    use ConfigValue::*;
    vec![
        ("evictCount", Int(1)),
        ("evictionPolicy", Str("LRU".into())),
        ("freeMemoryPercentageThreshold", Int(0)),
        ("maxObjects", Int(1000)),
        ("defaultLastAccessTimeout", Int(1800)),
        ("defaultTimeout", Int(3600)),
        ("objectStore", Str("ConcurrentStore".into())),
        ("reapFrequency", Int(120)),
        ("resetTimeoutOnAccess", Bool(false)),
        ("useLastAccessTimeouts", Bool(true)),
    ]
}

/// Cache properties. Names keep the case they were given and are looked up case-insensitively.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheConfig {
    /// Property names and coerced values in insertion order.
    properties: Vec<(String, ConfigValue)>,
}

impl CacheConfig {
    /// Builds a config from incoming properties, coercing known ones by their default's type.
    ///
    /// Each incoming value is the string form of what the caller passed. Known properties are
    /// cast to their default's type, unknown ones stay strings. Defaults missing from the input
    /// are added afterwards, like BoxCacheProvider's `putIfAbsent`.
    ///
    /// # Errors
    ///
    /// Returns BoxLang's cast error for the first value that cannot be cast.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::cache::{CacheConfig, ConfigValue};
    /// let cfg = CacheConfig::process(&[("MAXOBJECTS".into(), "5".into())]).unwrap();
    /// assert_eq!(cfg.get("maxObjects"), Some(&ConfigValue::Int(5)));
    /// assert_eq!(cfg.get("defaultTimeout"), Some(&ConfigValue::Int(3600)));
    /// ```
    pub fn process(input: &[(String, String)]) -> Result<Self, ConfigError> {
        let defaults = defaults();
        let mut properties: Vec<(String, ConfigValue)> = Vec::new();
        for (name, raw) in input {
            let value = match defaults.iter().find(|(d, _)| d.eq_ignore_ascii_case(name)) {
                Some((_, ConfigValue::Int(_))) => ConfigValue::Int(cast_int(raw)?),
                Some((_, ConfigValue::Bool(_))) => ConfigValue::Bool(cast_bool(raw)?),
                _ => ConfigValue::Str(raw.clone()),
            };
            match properties.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
                Some(slot) => slot.1 = value,
                None => properties.push((name.clone(), value)),
            }
        }
        for (name, value) in defaults {
            if !properties.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
                properties.push((name.to_string(), value));
            }
        }
        Ok(Self { properties })
    }

    /// Looks a property up ignoring case.
    pub fn get(&self, name: &str) -> Option<&ConfigValue> {
        self.properties.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v)
    }

    /// An integer property, or `None` when absent or not an integer.
    pub fn int(&self, name: &str) -> Option<i32> {
        match self.get(name) {
            Some(ConfigValue::Int(i)) => Some(*i),
            _ => None,
        }
    }

    /// A boolean property, or `None` when absent or not a boolean.
    pub fn bool(&self, name: &str) -> Option<bool> {
        match self.get(name) {
            Some(ConfigValue::Bool(b)) => Some(*b),
            _ => None,
        }
    }

    /// A string property, or `None` when absent or not a string.
    pub fn str(&self, name: &str) -> Option<&str> {
        match self.get(name) {
            Some(ConfigValue::Str(s)) => Some(s),
            _ => None,
        }
    }

    /// All properties with the names' original case, in insertion order.
    pub fn properties(&self) -> &[(String, ConfigValue)] {
        &self.properties
    }
}

/// Casts text to an `i32` the way BoxLang does: surrounding spaces and decimal forms such as
/// `7.0` or `1e2` are fine as long as the value is whole, `7.5`, hex and lists are not.
fn cast_int(raw: &str) -> Result<i32, ConfigError> {
    let fail = || ConfigError(format!("Can't cast [{raw}] to a int."));
    let text = raw.trim();
    let numeric = !text.is_empty()
        && text.chars().all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E'))
        && text.chars().any(|c| c.is_ascii_digit());
    if !numeric {
        return Err(fail());
    }
    let n: f64 = text.parse().map_err(|_| fail())?;
    if !n.is_finite() || n.fract() != 0.0 {
        return Err(fail());
    }
    if n < i32::MIN as f64 || n > i32::MAX as f64 {
        return Err(ConfigError(format!(
            "Can't cast [{raw}] to a int. Value is outside the range of valid integers."
        )));
    }
    Ok(n as i32)
}

/// Casts text to a boolean: `true/false/yes/no` in any case, or any number (non-zero is true).
fn cast_bool(raw: &str) -> Result<bool, ConfigError> {
    let text = raw.trim();
    match text.to_ascii_lowercase().as_str() {
        "true" | "yes" => return Ok(true),
        "false" | "no" => return Ok(false),
        _ => {}
    }
    let numeric = !text.is_empty()
        && text.chars().all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E'))
        && text.chars().any(|c| c.is_ascii_digit());
    match text.parse::<f64>() {
        Ok(n) if numeric && n.is_finite() => Ok(n != 0.0),
        _ => Err(ConfigError(format!("String [{raw}] cannot be cast to a boolean"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(raw: &str) -> Result<i32, String> {
        cast_int(raw).map_err(|e| e.0)
    }

    fn boolean(raw: &str) -> Result<bool, String> {
        cast_bool(raw).map_err(|e| e.0)
    }

    /// Accepted and rejected integers from oracle case 18.
    #[test]
    fn int_matches_oracle() {
        for (raw, want) in [("7", 7), ("7.0", 7), (" 7 ", 7), ("1e2", 100), ("0", 0), ("007", 7), ("+7", 7), ("2147483647", i32::MAX)] {
            assert_eq!(int(raw), Ok(want), "{raw}");
        }
        for raw in ["7.5", "", "7,5", "0x10", "abc", "7 8", "true"] {
            assert_eq!(int(raw), Err(format!("Can't cast [{raw}] to a int.")), "{raw}");
        }
        for raw in ["9999999999", "2147483648"] {
            assert_eq!(
                int(raw),
                Err(format!("Can't cast [{raw}] to a int. Value is outside the range of valid integers.")),
                "{raw}"
            );
        }
    }

    /// Accepted and rejected booleans from oracle case 18.
    #[test]
    fn bool_matches_oracle() {
        for (raw, want) in [
            ("true", true), ("TRUE", true), ("yes", true), ("YES", true), ("no", false), ("false", false),
            ("1", true), ("0", false), ("2", true), ("-1", true), ("1.5", true), ("0.0", false), (" true ", true),
        ] {
            assert_eq!(boolean(raw), Ok(want), "{raw}");
        }
        for raw in ["maybe", "", "on", "off", "y", "n", "t", "f"] {
            assert_eq!(boolean(raw), Err(format!("String [{raw}] cannot be cast to a boolean")), "{raw}");
        }
    }

    #[test]
    fn names_keep_case_and_unknowns_stay_strings() {
        let cfg = CacheConfig::process(&[
            ("MAXOBJECTS".into(), "5".into()),
            ("DefaultTimeout".into(), "9".into()),
            ("custom".into(), "5".into()),
            ("evictionPolicy".into(), "lru".into()),
        ])
        .unwrap();
        assert_eq!(cfg.int("maxobjects"), Some(5));
        assert_eq!(cfg.int("defaultTimeout"), Some(9));
        assert_eq!(cfg.str("custom"), Some("5"));
        assert_eq!(cfg.str("evictionPolicy"), Some("lru"));
        let mut names: Vec<_> = cfg.properties().iter().map(|(n, _)| n.as_str()).collect();
        names.sort();
        assert_eq!(
            names,
            ["DefaultTimeout", "MAXOBJECTS", "custom", "defaultLastAccessTimeout", "evictCount", "evictionPolicy",
             "freeMemoryPercentageThreshold", "objectStore", "reapFrequency", "resetTimeoutOnAccess", "useLastAccessTimeouts"]
        );
    }

    #[test]
    fn first_error_is_returned() {
        let err = CacheConfig::process(&[("maxObjects".into(), "7.5".into())]).unwrap_err();
        assert_eq!(err.0, "Can't cast [7.5] to a int.");
    }
}
