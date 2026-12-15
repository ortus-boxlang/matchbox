//! The settings of the `Application.bx` a program runs in: what `getApplicationMetadata()` returns.
//!
//! BoxLang keeps one settings struct per application: its defaults, overlaid with every `this.*` value
//! the `Application.bx` declares. The front end that wraps a program in its `Application.bx` calls
//! [`settings`] once, and [`metadata`] hands the result back to the program. A program with no
//! `Application.bx` gets the defaults.

use crate::types::{BxValue, BxVM};

/// VM global that holds the settings struct of the running application.
const APPLICATION_SETTINGS: &str = "__mb_application_settings";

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
    for key in ["caches", "datasources", "javaSettings", "mappings", "queryOptions", "queryTransformers", "XMLSettings"] {
        let value = empty_struct(vm);
        vm.struct_set(id, key, value);
    }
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

/// `__bxApplicationSettings( app, file )`: the settings of the application `app` (an instance of its
/// `Application.bx` class, read from `file`) and remembers them for [`metadata`]. Every data member
/// of `this` overrides the default of the same name, and a member BoxLang does not know is kept.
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
    let path = vm.to_string(*file);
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
