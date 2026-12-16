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
    id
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
    let mut declared_timezone = None;
    for (key, value) in vm.instance_properties(*app) {
        if key.eq_ignore_ascii_case("timezone") {
            declared_timezone = Some(vm.to_string(value));
        }
        vm.struct_set(id, &key, value);
    }
    // `this.timezone` is the default time zone of the program. A name that is no zone is ignored, as on the JVM.
    if let Some(timezone) = declared_timezone.filter(|timezone| super::zone::Zone::resolve(timezone).is_some()) {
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
