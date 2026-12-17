//! The settings of the `Application.bx` a program runs in: what `getApplicationMetadata()` returns.
//!
//! BoxLang keeps one settings struct per application: its defaults, overlaid with every `this.*` value
//! the `Application.bx` declares. The front end that wraps a program in its `Application.bx` calls
//! [`settings`] once, and [`metadata`] hands the result back to the program. A program with no
//! `Application.bx` gets the defaults.

use crate::types::{BxValue, BxVM};
use md5::{Digest, Md5};
use std::path::{Component, Path, PathBuf};

/// VM global that holds the settings struct of the running application.
const APPLICATION_SETTINGS: &str = "__mb_application_settings";

/// VM global that holds the default time zone of the program (`setTimezone()` sets it too).
const DEFAULT_TIMEZONE: &str = "__default_timezone";

/// The path a mapping of an `Application.bx` in the folder `base` points to, as BoxLang reports it: absolute and
/// without `.` and `..` steps. A relative path starts in `base`, and so does an absolute one that does not exist.
fn mapping_path(base: &Path, value: &str) -> String {
    let given = Path::new(value);
    let joined = if given.is_absolute() && given.exists() {
        given.to_path_buf()
    } else {
        base.join(value.trim_start_matches(['/', '\\']))
    };
    let mut resolved = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir => {}
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved.to_string_lossy().into_owned()
}

/// Rewrites every path of the `mappings` setting with [`mapping_path`]. A mapping is a path or a struct with a `path`.
fn resolve_mappings(vm: &mut dyn BxVM, settings: usize, base: &Path) {
    let mappings = vm.struct_get(settings, "mappings");
    let Some(mappings) = mappings.as_gc_id().filter(|_| vm.is_struct_value(mappings)) else { return };
    for key in vm.struct_key_array(mappings) {
        let value = vm.struct_get(mappings, &key);
        if let Some(definition) = value.as_gc_id().filter(|_| vm.is_struct_value(value)) {
            let path = vm.struct_get(definition, "path");
            if !path.is_null() {
                let resolved = mapping_path(base, &vm.to_string(path));
                let resolved = text(vm, &resolved);
                vm.struct_set(definition, "path", resolved);
            }
        } else if vm.is_string_value(value) {
            let resolved = mapping_path(base, &vm.to_string(value));
            let resolved = text(vm, &resolved);
            vm.struct_set(mappings, &key, resolved);
        }
    }
}

/// A string value.
fn text(vm: &mut dyn BxVM, value: &str) -> BxValue {
    BxValue::new_ptr(vm.string_new(value.to_string()))
}

/// An empty array.
fn array(vm: &mut dyn BxVM) -> BxValue {
    BxValue::new_ptr(vm.array_new())
}

/// An empty struct.
fn empty_struct(vm: &mut dyn BxVM) -> BxValue {
    BxValue::new_ptr(vm.struct_new())
}

/// A struct of the given values, in order.
fn record(vm: &mut dyn BxVM, entries: &[(&str, BxValue)]) -> BxValue {
    let id = vm.struct_new();
    for (key, value) in entries {
        vm.struct_set(id, key, *value);
    }
    BxValue::new_ptr(id)
}

/// The settings of an application that declares none, as BoxLang 1.20 reports them. `javaSettings` is
/// part of the struct so a program can read it, but it never does anything here (there is no JVM).
fn defaults(vm: &mut dyn BxVM) -> usize {
    let id = vm.struct_new();
    for key in [
        "allowedFileOperationExtensions", "classPaths", "componentPaths", "customComponentPaths",
        "disallowedFileOperationExtensions", "schedulers",
    ] {
        let value = array(vm);
        vm.struct_set(id, key, value);
    }
    for key in ["caches", "datasources", "mappings", "queryTransformers"] {
        let value = empty_struct(vm);
        vm.struct_set(id, key, value);
    }
    let load_paths = array(vm);
    let java_settings = record(vm, &[
        ("loadPaths", load_paths),
        ("loadSystemClassPath", BxValue::new_bool(false)),
        ("reloadOnChange", BxValue::new_bool(false)),
    ]);
    vm.struct_set(id, "javaSettings", java_settings);
    let cache_provider = text(vm, "default");
    let return_type = text(vm, "query");
    let query_options = record(vm, &[
        ("cacheProvider", cache_provider),
        ("fetchsize", BxValue::new_int(0)),
        ("maxRows", BxValue::new_int(0)),
        ("returnType", return_type),
        ("timeout", BxValue::new_int(0)),
    ]);
    vm.struct_set(id, "queryOptions", query_options);
    let xml_settings = record(vm, &[
        ("allowExternalEntities", BxValue::new_bool(false)),
        ("disallowDoctypeDeclaration", BxValue::new_bool(true)),
        ("lenientProcessing", BxValue::new_bool(true)),
        ("secureProcessing", BxValue::new_bool(true)),
    ]);
    vm.struct_set(id, "XMLSettings", xml_settings);
    let application_timeout = super::duration::time_span(vm, 0.0, 0.0, 0.0, 0.0);
    vm.struct_set(id, "applicationTimeout", application_timeout);
    let session_timeout = super::duration::time_span(vm, 0.0, 0.0, 30.0, 0.0);
    vm.struct_set(id, "sessionTimeout", session_timeout);
    for (key, value) in [
        ("class", ""), ("datasource", ""), ("defaultDatasource", ""), ("locale", "en_US"), ("name", ""),
        ("secureJsonPrefix", ""), ("sessionStorage", "memory"), ("sessionType", "native"), ("source", ""),
        ("timezone", "Etc/UTC"),
    ] {
        let value = text(vm, value);
        vm.struct_set(id, key, value);
    }
    for (key, value) in [
        ("invokeImplicitAccessor", true), ("secureJson", false), ("sessionManagement", false),
        ("setClientCookies", true), ("setDomainCookies", true),
    ] {
        vm.struct_set(id, key, BxValue::new_bool(value));
    }
    if let Some((config, _home)) = crate::services::process_config() {
        apply_config(vm, id, &config);
    }
    id
}

/// A value of the merged configuration (`boxlang.json`, `--bx-config`), looked up without regard to case.
fn config_value<'a>(config: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    config.as_object()?.iter().find(|(name, _)| name.eq_ignore_ascii_case(key)).map(|(_, value)| value)
}

/// A boolean setting of the configuration: a JSON boolean, or the text `true` or `false`.
fn config_bool(config: &serde_json::Value, key: &str) -> Option<bool> {
    match config_value(config, key)? {
        serde_json::Value::Bool(value) => Some(*value),
        serde_json::Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" => Some(true),
            "false" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// A text setting of the configuration that is not empty.
fn config_text<'a>(config: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    config_value(config, key)?.as_str().map(str::trim).filter(|text| !text.is_empty())
}

/// A timespan setting of the configuration, written `days,hours,minutes,seconds` (`0,0,30,0`).
fn config_time_span(vm: &mut dyn BxVM, config: &serde_json::Value, key: &str) -> Option<BxValue> {
    let parts: Vec<f64> = config_text(config, key)?.split(',').map(|part| part.trim().parse().ok()).collect::<Option<_>>()?;
    let [days, hours, minutes, seconds] = parts[..] else { return None };
    Some(super::duration::time_span(vm, days, hours, minutes, seconds))
}

/// A number or boolean of a configuration struct as a script value.
fn config_scalar(value: &serde_json::Value) -> Option<BxValue> {
    match value {
        serde_json::Value::Bool(value) => Some(BxValue::new_bool(*value)),
        serde_json::Value::Number(number) => number.as_i64().map(|n| BxValue::new_int(n as i32)).or_else(|| number.as_f64().map(BxValue::new_number)),
        _ => None,
    }
}

/// Lays the application defaults of the configuration over the built-in ones, as BoxLang does: every application
/// starts from `sessionManagement`, `sessionTimeout`, `applicationTimeout`, `sessionStorage`, `timezone`, `locale`,
/// `defaultDatasource`, `invokeImplicitAccessor`, `queries` (the `queryOptions`) and `xml` (the `XMLSettings`) of the
/// merged configuration. What the `Application.bx` declares replaces them.
fn apply_config(vm: &mut dyn BxVM, settings: usize, config: &serde_json::Value) {
    for key in ["timezone", "locale", "sessionStorage"] {
        if let Some(value) = config_text(config, key) {
            let value = text(vm, value);
            vm.struct_set(settings, key, value);
        }
    }
    if let Some(datasource) = config_text(config, "defaultDatasource") {
        for key in ["defaultDatasource", "datasource"] {
            let value = text(vm, datasource);
            vm.struct_set(settings, key, value);
        }
    }
    for key in ["sessionManagement", "invokeImplicitAccessor"] {
        if let Some(value) = config_bool(config, key) {
            vm.struct_set(settings, key, BxValue::new_bool(value));
        }
    }
    for key in ["applicationTimeout", "sessionTimeout"] {
        if let Some(value) = config_time_span(vm, config, key) {
            vm.struct_set(settings, key, value);
        }
    }
    // The names of the `queries` section and of the `queryOptions` setting differ in case for two of the keys.
    for (section, setting, names) in [
        ("queries", "queryOptions", &[("timeout", "timeout"), ("returnType", "returnType"), ("fetchSize", "fetchsize"), ("maxrows", "maxRows"), ("cacheProvider", "cacheProvider")][..]),
        ("xml", "XMLSettings", &[("allowExternalEntities", "allowExternalEntities"), ("disallowDoctypeDeclaration", "disallowDoctypeDeclaration"), ("lenientProcessing", "lenientProcessing"), ("secureProcessing", "secureProcessing")][..]),
    ] {
        let Some(values) = config_value(config, section).and_then(|value| value.as_object()) else { continue };
        let Some(target) = vm.struct_get(settings, setting).as_gc_id() else { continue };
        for (from, to) in names {
            let Some((_, value)) = values.iter().find(|(name, _)| name.eq_ignore_ascii_case(from)) else { continue };
            let value = match value.as_str() {
                Some(string) => Some(text(vm, string)),
                None => config_scalar(value),
            };
            if let Some(value) = value {
                vm.struct_set(target, to, value);
            }
        }
    }
}

/// The name BoxLang gives an application that declares none: a fixed prefix and the MD5 of the absolute path of
/// its `Application.bx`.
fn autogenerated_name(path: &str) -> String {
    format!("Autogenerated_Application_Name_{:x}", Md5::digest(path.as_bytes()))
}

/// `__bxApplicationSettings( app, file )`: the settings of the application `app` (an instance of its
/// `Application.bx` class, read from `file`) and remembers them for [`metadata`]. Every data member
/// of `this` overrides the default of the same name, and a member BoxLang does not know is kept. An
/// application with no `name` gets the one [`autogenerated_name`] makes.
///
/// # Errors
///
/// When `app` or `file` is missing.
pub fn settings(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let [app, file] = args else {
        return Err("__bxApplicationSettings() expects (app, file)".to_string());
    };
    let id = defaults(vm);
    for (key, value) in vm.instance_properties(*app) {
        vm.struct_set(id, &key, value);
    }
    // The time zone of the settings (the configuration's, or `this.timezone`) is the default time zone of the program.
    // A name that is no zone is ignored, as on the JVM.
    let timezone = vm.struct_get(id, "timezone");
    let timezone = vm.to_string(timezone);
    if !timezone.eq_ignore_ascii_case("Etc/UTC") && super::zone::Zone::resolve(&timezone).is_some() {
        let timezone = text(vm, &timezone);
        vm.insert_global(DEFAULT_TIMEZONE.to_string(), timezone);
    }
    let path = vm.to_string(*file);
    let name = vm.struct_get(id, "name");
    if vm.to_string(name).is_empty() {
        let name = text(vm, &autogenerated_name(&path));
        vm.struct_set(id, "name", name);
    }
    // BoxLang tags every datasource the application declares with the application's name.
    let name = vm.struct_get(id, "name");
    let datasources = vm.struct_get(id, "datasources");
    if let Some(datasources) = datasources.as_gc_id().filter(|_| vm.is_struct_value(datasources)) {
        for key in vm.struct_key_array(datasources) {
            let definition = vm.struct_get(datasources, &key);
            if let Some(definition) = definition.as_gc_id().filter(|_| vm.is_struct_value(definition)) {
                vm.struct_set(definition, "applicationName", name);
            }
        }
    }
    resolve_mappings(vm, id, Path::new(&path).parent().unwrap_or_else(|| Path::new(".")));
    let file = text(vm, &path);
    vm.struct_set(id, "class", file);
    vm.struct_set(id, "source", file);
    let settings = BxValue::new_ptr(id);
    vm.insert_global(APPLICATION_SETTINGS.to_string(), settings);
    Ok(settings)
}

/// `getApplicationMetadata()`: the settings of the application the program runs in, or the defaults
/// when it runs in none.
pub fn metadata(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    match vm.get_global_value(APPLICATION_SETTINGS).filter(|value| !value.is_null()) {
        Some(settings) => Ok(settings),
        None => Ok(BxValue::new_ptr(defaults(vm))),
    }
}
