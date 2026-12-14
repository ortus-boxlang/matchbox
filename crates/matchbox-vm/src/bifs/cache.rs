//! The BoxLang cache BIFs and the native objects behind them.
//!
//! The pure cache logic lives in [`crate::cache`]. This module is the VM glue: it keeps one
//! [`CacheService`] per thread, stores values as rooted handles so the garbage collector keeps
//! them alive and `get` returns the very object that was `set`, and exposes the provider, stats,
//! filter, service and attempt objects with BoxLang's method names.

use crate::cache::portable::{MAX_DEPTH, not_portable, too_deep};
use crate::cache::{
    CacheEntry, CacheEvent, CacheHandle, CacheService, ConfigValue, KeyFilter, Locked, Persist, PortableValue, SetOutcome,
};
use crate::types::{BxNativeObject, BxVM, BxValue, NativeBif};
use crate::vm::gc::RootedValue;
use chrono::{DateTime, Utc};
use std::cell::RefCell;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Brand `native_object_data` uses to recognize a [`FilterObject`].
const FILTER_BRAND: &str = "matchbox.cache.filter";

/// Brand `native_object_data` uses to recognize a [`CacheObject`].
const CACHE_BRAND: &str = "matchbox.cache.provider";

/// Whether the caches are shared by every VM of the process (the server) and hold copies.
static SHARED: AtomicBool = AtomicBool::new(false);

/// Makes the caches of this process shared by all VMs, with copy semantics.
///
/// A server runs several VMs on several threads, and a VM's heap values cannot cross threads.
/// With sharing on, `set` stores a copy of plain data, `get` returns a fresh copy, and a value that
/// cannot be copied (a function, an object, a native handle) is rejected. Call this before the
/// first cache is used; it cannot be switched back.
pub fn share_caches_between_vms() {
    SHARED.store(true, Ordering::SeqCst);
}

/// True when the caches are shared by all VMs. Also on when `MATCHBOX_CACHE_SHARED` is set, which
/// exists so the oracle scripts can run against the shared mode.
pub(super) fn shared() -> bool {
    SHARED.load(Ordering::SeqCst) || std::env::var_os("MATCHBOX_CACHE_SHARED").is_some()
}

thread_local! {
    /// The cache service of the VM running on this thread, in the default (reference) mode.
    static ROOTED_SERVICE: Arc<Mutex<CacheService<Held>>> = Arc::new(Mutex::new(new_service()));
}

/// A cache definition read from the `caches` block of `boxlang.json`: the name, the provider and the
/// properties as text.
type CacheDefinition = (String, String, Vec<(String, String)>);

/// The caches the configuration declares, created with every new cache service.
static CONFIGURED_CACHES: Mutex<Vec<CacheDefinition>> = Mutex::new(Vec::new());

/// Sets the caches that `boxlang.json` declares under `caches`, as BoxLang creates them when the
/// runtime starts: `{ "name": { "provider": "BoxCacheProvider", "properties": { ... } } }`. Call
/// this before the first cache is used.
///
/// # Errors
///
/// Fails when `caches` is not an object of objects, or `properties` is not an object.
pub fn set_configured_caches(config: &serde_json::Value) -> Result<(), String> {
    let mut definitions = Vec::new();
    if let Some(caches) = config.get("caches") {
        let caches = caches.as_object().ok_or("The caches setting must be an object")?;
        for (name, definition) in caches {
            let definition = definition.as_object().ok_or_else(|| format!("The definition of the cache [{name}] must be an object"))?;
            let provider = definition.get("provider").and_then(serde_json::Value::as_str).unwrap_or("BoxCacheProvider").to_string();
            let mut properties = Vec::new();
            if let Some(map) = definition.get("properties") {
                for (key, value) in map.as_object().ok_or_else(|| format!("The properties of the cache [{name}] must be an object"))? {
                    let text = match value {
                        serde_json::Value::String(text) => text.clone(),
                        other => other.to_string(),
                    };
                    properties.push((key.clone(), text));
                }
            }
            definitions.push((name.clone(), provider, properties));
        }
    }
    *CONFIGURED_CACHES.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = definitions;
    Ok(())
}

/// A cache service with the default caches and the caches the configuration declares. A declared
/// cache that cannot be created is left out and reported on stderr.
fn new_service<V: CacheValue>() -> CacheService<V> {
    let definitions = CONFIGURED_CACHES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    build_service(&definitions)
}

/// A cache service with the built-in caches and `definitions`. A definition that has the name of a built-in
/// cache (`default`, `bxSessions`, ...) replaces it, as in BoxLang: the cache is built from the declared
/// properties and the cache defaults, and keeps nothing of the built-in's own settings.
fn build_service<V: CacheValue>(definitions: &[CacheDefinition]) -> CacheService<V> {
    let mut service = CacheService::new(free_memory_probe(), Utc::now());
    for (name, provider, properties) in definitions {
        if crate::cache::is_builtin_cache(name) {
            let builtin = service.registered_caches().into_iter().find(|n| n.eq_ignore_ascii_case(name));
            if let Some(builtin) = builtin {
                service.shutdown_cache(&builtin);
            }
        }
        if let Err(message) = service.create_cache_if_absent(name, provider, properties, Utc::now()) {
            eprintln!("The cache [{name}] declared in the configuration could not be created: {message}");
        }
    }
    service
}

/// The one cache service of the process, in shared mode.
static SHARED_SERVICE: OnceLock<Arc<Mutex<CacheService<PortableValue>>>> = OnceLock::new();

/// How a cache holds a value and how it moves in and out of a VM.
pub(super) trait CacheValue: Clone + Persist + 'static {
    /// Takes a VM value into the cache. `copy` asks for plain data even where the cache could keep
    /// the object itself, which a store that writes entries down needs. Fails when the value cannot be held.
    fn from_vm(vm: &mut dyn BxVM, value: BxValue, copy: bool) -> Result<Self, String>;
    /// Gives a value back to a VM.
    fn to_vm(&self, vm: &mut dyn BxVM) -> Result<BxValue, String>;
    /// The cache service for this kind of value.
    fn service() -> Arc<Mutex<CacheService<Self>>>;
}

/// What a cache holds in reference mode: the object itself, or a copy for a store that writes entries down.
#[derive(Clone)]
pub(super) enum Held {
    /// A rooted handle to the very object that was stored.
    Ref(Rc<RootedValue>),
    /// An owned copy of plain data.
    Copy(PortableValue),
}

impl Persist for Held {
    fn encode(&self) -> Result<Vec<u8>, String> {
        match self {
            Held::Copy(value) => value.encode(),
            Held::Ref(_) => Err("A value held by reference cannot be written to a store".to_string()),
        }
    }

    fn decode(bytes: &[u8]) -> Result<Self, String> {
        PortableValue::decode(bytes).map(Held::Copy)
    }

    fn with_path(self, path: &str) -> Self {
        match self {
            Held::Copy(value) => Held::Copy(value.with_path(path)),
            reference => reference,
        }
    }
}

/// Reference mode: the cache keeps a rooted handle to the very object that was stored.
impl CacheValue for Held {
    fn from_vm(vm: &mut dyn BxVM, value: BxValue, copy: bool) -> Result<Self, String> {
        if copy { copy_out(vm, value, 0).map(Held::Copy) } else { vm.retain_value(value).map(Held::Ref) }
    }

    fn to_vm(&self, vm: &mut dyn BxVM) -> Result<BxValue, String> {
        match self {
            Held::Ref(root) => vm.read_retained_value(root),
            Held::Copy(value) => Ok(copy_in(vm, value)),
        }
    }

    fn service() -> Arc<Mutex<CacheService<Self>>> {
        ROOTED_SERVICE.with(Arc::clone)
    }
}

/// Shared mode: the cache keeps an owned copy and hands out fresh copies.
impl CacheValue for PortableValue {
    fn from_vm(vm: &mut dyn BxVM, value: BxValue, _copy: bool) -> Result<Self, String> {
        copy_out(vm, value, 0)
    }

    fn to_vm(&self, vm: &mut dyn BxVM) -> Result<BxValue, String> {
        Ok(copy_in(vm, self))
    }

    fn service() -> Arc<Mutex<CacheService<Self>>> {
        SHARED_SERVICE.get_or_init(|| Arc::new(Mutex::new(new_service()))).clone()
    }
}

/// Copies a VM value into plain data.
fn copy_out(vm: &mut dyn BxVM, value: BxValue, depth: usize) -> Result<PortableValue, String> {
    if depth > MAX_DEPTH {
        return Err(too_deep());
    }
    if value.is_null() {
        return Ok(PortableValue::Null);
    }
    if value.is_bool() {
        return Ok(PortableValue::Bool(value.as_bool()));
    }
    if value.is_int() {
        return Ok(PortableValue::Int(value.as_int()));
    }
    if value.is_number() {
        return Ok(PortableValue::Number(value.as_number()));
    }
    if vm.is_string_value(value) {
        return Ok(PortableValue::Str(vm.to_string(value)));
    }
    if let Some(instant) = vm.datetime_instant(value) {
        return Ok(PortableValue::Date { instant, zone: vm.datetime_timezone(value) });
    }
    if vm.is_bytes(value) {
        return Ok(PortableValue::Bytes(vm.to_bytes(value)?));
    }
    if let Some(id) = value.as_gc_id() {
        if vm.is_array_value(value) {
            let mut items = Vec::new();
            for i in 0..vm.array_len(id) {
                let item = vm.array_get(id, i);
                items.push(copy_out(vm, item, depth + 1)?);
            }
            return Ok(PortableValue::Array(items));
        }
        if vm.is_struct_value(value) {
            let (ordered, case_sensitive) = (vm.struct_is_ordered(id), vm.struct_is_case_sensitive(id));
            let mut entries = Vec::new();
            for key in vm.struct_key_array(id) {
                let item = vm.struct_get(id, &key);
                entries.push((key, copy_out(vm, item, depth + 1)?));
            }
            return Ok(PortableValue::Struct { ordered, case_sensitive, entries });
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(pointer) = vm.native_object_data(value, crate::datasource::QUERY_BRAND) {
        // SAFETY: only `BxQuery::native_data` hands out a pointer for this brand, and it points at the
        // query that is alive inside the VM for the duration of this call.
        let query = unsafe { &*(pointer as *const crate::datasource::BxQuery) };
        return Ok(PortableValue::Query(Box::new(query.to_portable())));
    }
    Err(not_portable("a function, an object or another value"))
}

/// Builds a new VM value from plain data.
fn copy_in(vm: &mut dyn BxVM, value: &PortableValue) -> BxValue {
    match value {
        PortableValue::Null => BxValue::new_null(),
        PortableValue::Bool(b) => BxValue::new_bool(*b),
        PortableValue::Int(i) => BxValue::new_int(*i),
        PortableValue::Number(n) => BxValue::new_number(*n),
        PortableValue::Str(s) => string(vm, s.clone()),
        PortableValue::Date { instant, zone: Some(zone) } => BxValue::new_ptr(vm.datetime_new_with_timezone(*instant, zone)),
        PortableValue::Date { instant, zone: None } => date(vm, *instant),
        PortableValue::Bytes(bytes) => BxValue::new_ptr(vm.bytes_new(bytes.clone())),
        #[cfg(not(target_arch = "wasm32"))]
        PortableValue::Query(query) => object(vm, crate::datasource::BxQuery::from_portable(query)),
        #[cfg(target_arch = "wasm32")]
        PortableValue::Query(_) => BxValue::new_null(),
        PortableValue::Array(items) => {
            let id = vm.array_new();
            for item in items {
                let v = copy_in(vm, item);
                vm.array_push(id, v);
            }
            BxValue::new_ptr(id)
        }
        PortableValue::Struct { ordered, case_sensitive, entries } => {
            let mut options = Vec::new();
            if *ordered {
                options.push("ordered".to_string());
            }
            if *case_sensitive {
                options.push("casesensitive".to_string());
            }
            let id = vm.struct_new_with_options(&options);
            for (key, item) in entries {
                let v = copy_in(vm, item);
                vm.struct_set(id, key, v);
            }
            BxValue::new_ptr(id)
        }
    }
}

/// Reads the free memory of the machine as a percentage, for `freeMemoryPercentageThreshold`.
///
/// Uses the memory the system reports as available. A platform that reports no total memory
/// counts as fully free, so it never evicts for lack of memory.
#[cfg(all(not(target_arch = "wasm32"), not(target_os = "espidf")))]
fn free_memory_probe() -> Option<fn() -> f64> {
    Some(|| {
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        match system.total_memory() {
            0 => 100.0,
            total => system.available_memory() as f64 / total as f64 * 100.0,
        }
    })
}

/// WebAssembly and ESP32 have no free memory reading yet, so the threshold has no effect there.
#[cfg(not(all(not(target_arch = "wasm32"), not(target_os = "espidf"))))]
fn free_memory_probe() -> Option<fn() -> f64> {
    None
}

/// The current time, read in one place so the glue stays easy to follow.
pub(super) fn now() -> DateTime<Utc> {
    Utc::now()
}

// ----------------------------------------------------------------------------
// Value helpers
// ----------------------------------------------------------------------------

/// Wraps a native object and returns the value that points at it.
pub(super) fn object(vm: &mut dyn BxVM, obj: impl BxNativeObject + 'static) -> BxValue {
    BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(obj))))
}

/// A BoxLang string value.
pub(super) fn string(vm: &mut dyn BxVM, s: impl Into<String>) -> BxValue {
    BxValue::new_ptr(vm.string_new(s.into()))
}

/// A BoxLang date value.
fn date(vm: &mut dyn BxVM, dt: DateTime<Utc>) -> BxValue {
    BxValue::new_ptr(vm.datetime_new(dt))
}

/// A BoxLang integer value, saturating at `i32::MAX`.
fn int(n: impl TryInto<i32>) -> BxValue {
    BxValue::new_int(n.try_into().unwrap_or(i32::MAX))
}

/// A BoxLang array of strings.
fn string_array(vm: &mut dyn BxVM, items: Vec<String>) -> BxValue {
    let id = vm.array_new();
    for item in items {
        let s = string(vm, item);
        vm.array_push(id, s);
    }
    BxValue::new_ptr(id)
}

/// A BoxLang struct from ordered pairs.
fn struct_of(vm: &mut dyn BxVM, pairs: Vec<(&str, BxValue)>) -> BxValue {
    let id = vm.struct_new();
    for (key, value) in pairs {
        vm.struct_set(id, key, value);
    }
    BxValue::new_ptr(id)
}

/// A new empty struct as a cache value, the default entry metadata.
pub(super) fn empty_metadata<V: CacheValue>(vm: &mut dyn BxVM, copy: bool) -> Result<V, String> {
    let id = vm.struct_new();
    V::from_vm(vm, BxValue::new_ptr(id), copy)
}

/// A cache key from an argument. A null key is an error.
pub(super) fn key_arg(vm: &dyn BxVM, value: BxValue) -> Result<String, String> {
    if value.is_null() {
        return Err("Cache key cannot be null".to_string());
    }
    Ok(vm.to_string(value))
}

/// A timeout argument in seconds: `None` when missing, null or blank, otherwise a whole number.
pub(super) fn long_arg(vm: &dyn BxVM, value: Option<&BxValue>) -> Result<Option<i64>, String> {
    let Some(value) = value.filter(|v| !v.is_null()) else { return Ok(None) };
    let text = vm.to_string(*value);
    if vm.is_string_value(*value) && text.trim().is_empty() {
        return Ok(None);
    }
    let cast_error = || format!("Can't cast [{text}] to a long.");
    // A duration (`createTimeSpan()`) is its length in seconds.
    let n: f64 = if value.is_number() {
        value.as_number()
    } else if let Some(duration) = super::duration::of(vm, *value) {
        duration.seconds().trunc()
    } else {
        text.trim().parse().map_err(|_| cast_error())?
    };
    if !n.is_finite() || n.fract() != 0.0 || n.abs() > 9.0e15 {
        return Err(cast_error());
    }
    Ok(Some(n as i64))
}

/// The key filter behind a value, when it is one.
fn filter_arg(vm: &dyn BxVM, value: BxValue) -> Option<KeyFilter> {
    let pointer = vm.native_object_data(value, FILTER_BRAND)?;
    // SAFETY: only `FilterObject::native_data` hands out a pointer for this brand, and it points at
    // the object that is alive inside the VM for the duration of this call.
    Some(unsafe { &*(pointer as *const FilterObject) }.filter.clone())
}

/// The cache behind a value, when it is a cache object of the same value mode as `V`.
fn cache_arg<V: CacheValue>(vm: &dyn BxVM, value: BxValue) -> Option<CacheHandle<V>> {
    let pointer = vm.native_object_data(value, CACHE_BRAND)?;
    // SAFETY: only `CacheObject::native_data` hands out a pointer for this brand, and it points at
    // the object that is alive inside the VM for the duration of this call. The brand is the same for
    // both value modes, but a VM only ever creates cache objects of the mode it runs in.
    Some(unsafe { &*(pointer as *const CacheObject<V>) }.cache.clone())
}

/// Reads the keys of a call: several arguments are several keys, a single array is its items.
fn keys_arg(vm: &dyn BxVM, args: &[BxValue]) -> Result<Vec<String>, String> {
    if let [only] = args
        && vm.is_array_value(*only)
        && let Some(id) = only.as_gc_id()
    {
        return (0..vm.array_len(id)).map(|i| key_arg(vm, vm.array_get(id, i))).collect();
    }
    args.iter().map(|a| key_arg(vm, *a)).collect()
}

/// Makes an error of the cache code an application error, as BoxLang's are. An error that is
/// already a BoxLang exception, thrown by a callback, keeps its own type and message.
pub(super) fn application_error(vm: &mut dyn BxVM, message: String) -> String {
    if vm.has_pending_exception(&message) { message } else { typed_error(vm, "Application", message) }
}

/// Throws a typed BoxLang exception and returns the message to propagate.
pub(super) fn typed_error(vm: &mut dyn BxVM, kind: &str, message: String) -> String {
    let _ = vm.raise_typed_exception(kind, &message, "");
    message
}

// ----------------------------------------------------------------------------
// Key
// ----------------------------------------------------------------------------

/// BoxLang's `Key` as `getName()` returns it: it prints as its name and has `getName()`.
#[derive(Debug)]
struct KeyObject {
    /// The name with its original case.
    name: String,
}

impl BxNativeObject for KeyObject {
    fn display_string(&self) -> Option<String> {
        Some(self.name.clone())
    }

    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, _args: &[BxValue]) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            "getname" | "tostring" => Ok(string(vm, self.name.clone())),
            "getnamenocase" => Ok(string(vm, self.name.to_lowercase())),
            _ => Err(format!("Key method '{name}' not found")),
        }
    }
}

// ----------------------------------------------------------------------------
// Attempt
// ----------------------------------------------------------------------------

/// BoxLang's `Attempt`: a value that may be missing. A null value counts as missing.
struct AttemptObject {
    /// The value, rooted in this VM, `None` for an empty attempt.
    value: Option<Rc<RootedValue>>,
}

impl std::fmt::Debug for AttemptObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.value.is_some() { "Attempt[..]" } else { "Attempt.empty" })
    }
}

/// Builds an attempt from a cached value, empty when there is none or it is null.
fn attempt<V: CacheValue>(vm: &mut dyn BxVM, value: Option<V>) -> Result<BxValue, String> {
    let value = match value {
        Some(v) => {
            let read = v.to_vm(vm)?;
            if read.is_null() { None } else { Some(vm.retain_value(read)?) }
        }
        None => None,
    };
    Ok(object(vm, AttemptObject { value }))
}

/// An `Attempt` of a script value, empty for none or null. Other BoxLang code that hands out an
/// `Optional` (the scheduler's `after` hook) uses it.
pub(super) fn attempt_of(vm: &mut dyn BxVM, value: Option<BxValue>) -> Result<BxValue, String> {
    let value = match value.filter(|v| !v.is_null()) {
        Some(v) => Some(vm.retain_value(v)?),
        None => None,
    };
    Ok(object(vm, AttemptObject { value }))
}

impl AttemptObject {
    /// The value, or `BxValue` null when empty.
    fn read(&self, vm: &dyn BxVM) -> Result<BxValue, String> {
        match &self.value {
            Some(v) => vm.read_retained_value(v),
            None => Ok(BxValue::new_null()),
        }
    }

    /// Calls a callback with the given arguments.
    fn call(vm: &mut dyn BxVM, func: &BxValue, args: Vec<BxValue>) -> Result<BxValue, String> {
        let chunk = vm.current_chunk().ok_or_else(|| "No chunk context available".to_string())?;
        vm.call_function_by_value(func, args, chunk)
    }
}

impl BxNativeObject for AttemptObject {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        let present = self.value.is_some();
        match name.to_ascii_lowercase().as_str() {
            "ispresent" | "wassuccessful" => Ok(BxValue::new_bool(present)),
            "isempty" | "isnull" | "hasfailed" => Ok(BxValue::new_bool(!present)),
            "get" | "getorfail" | "orthrow" => {
                if present {
                    self.read(vm)
                } else {
                    Err(typed_error(vm, "Application", "Attempt is empty".to_string()))
                }
            }
            "orelse" | "getordefault" => {
                if present { self.read(vm) } else { Ok(args.first().copied().unwrap_or_else(BxValue::new_null)) }
            }
            "orelseget" | "getorsupply" => {
                if present {
                    self.read(vm)
                } else {
                    let func = args.first().ok_or("orElseGet() requires a function")?;
                    Self::call(vm, func, Vec::new())
                }
            }
            "ifpresent" | "ifsuccessful" => {
                if present && let Some(func) = args.first() {
                    let value = self.read(vm)?;
                    Self::call(vm, func, vec![value])?;
                }
                Ok(BxValue::new_ptr(id))
            }
            "ifempty" | "iffailed" => {
                if !present && let Some(func) = args.first() {
                    Self::call(vm, func, Vec::new())?;
                }
                Ok(BxValue::new_ptr(id))
            }
            "map" => {
                if !present {
                    return Ok(object(vm, AttemptObject { value: None }));
                }
                let func = args.first().ok_or("map() requires a function")?;
                let value = self.read(vm)?;
                let mapped = Self::call(vm, func, vec![value])?;
                let value = if mapped.is_null() { None } else { Some(vm.retain_value(mapped)?) };
                Ok(object(vm, AttemptObject { value }))
            }
            "tostring" => {
                if present {
                    let value = self.read(vm)?;
                    let text = vm.to_string(value);
                    Ok(string(vm, format!("Attempt[{text}]")))
                } else {
                    Ok(string(vm, "Attempt.empty"))
                }
            }
            _ => Err(format!("Attempt method '{name}' not found")),
        }
    }
}

// ----------------------------------------------------------------------------
// Filter
// ----------------------------------------------------------------------------

/// The object `cacheFilter()` returns.
#[derive(Debug)]
struct FilterObject {
    /// The compiled filter.
    filter: KeyFilter,
}

impl BxNativeObject for FilterObject {
    fn native_data(&self, kind: &str) -> Option<*mut std::ffi::c_void> {
        (kind == FILTER_BRAND).then_some(self as *const Self as *mut std::ffi::c_void)
    }

    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            "test" => {
                let key = args.first().map(|a| vm.to_string(*a)).unwrap_or_default();
                Ok(BxValue::new_bool(self.filter.test(&crate::cache::CacheKey::new(key))))
            }
            _ => Err(format!("Cache filter method '{name}' not found")),
        }
    }
}

/// `cacheFilter( filter, useRegex )`.
fn cache_filter(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let pattern = args.first().map(|a| vm.to_string(*a)).unwrap_or_default();
    let use_regex = args.get(1).is_some_and(|a| vm.is_truthy(*a));
    let built = if use_regex { KeyFilter::regex(&pattern, true) } else { KeyFilter::wildcard(&pattern, true) };
    match built {
        Ok(filter) => Ok(object(vm, FilterObject { filter })),
        Err(message) => Err(typed_error(vm, "BoxValidationException", message)),
    }
}

// ----------------------------------------------------------------------------
// Stats
// ----------------------------------------------------------------------------

/// The object behind `cache().getStats()`. It reads live counters from the cache.
struct StatsObject<V> {
    /// The cache the counters belong to.
    cache: CacheHandle<V>,
}

impl<V: CacheValue> StatsObject<V> {
    /// The `toStruct()` result.
    fn to_struct(&self, vm: &mut dyn BxVM) -> BxValue {
        let c = self.cache.locked();
        let s = c.stats();
        let (hits, misses, evictions, reaps) = (s.hits, s.misses, s.eviction_count, s.reap_count);
        let (rate, gc, last_reap, started) = (s.hit_rate(), s.garbage_collections, s.last_reap, s.started);
        let (objects, expired) = (c.object_count(), c.expired_count(now()));
        drop(c);
        let last_reap = date(vm, last_reap);
        let started = date(vm, started);
        struct_of(
            vm,
            vec![
                ("garbageCollections", int(gc)),
                ("evictionCount", int(evictions)),
                ("hits", int(hits)),
                ("hitRate", int(rate)),
                ("misses", int(misses)),
                ("lastReapDatetime", last_reap),
                ("reapCount", int(reaps)),
                ("started", started),
                ("size", int(0)),
                ("objectCount", int(objects)),
                ("expiredCount", int(expired)),
            ],
        )
    }
}

impl<V: CacheValue> BxNativeObject for StatsObject<V> {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, _args: &[BxValue]) -> Result<BxValue, String> {
        let _ = self.cache.locked().reap_if_due(now());
        announce_cache_events(vm, &self.cache)?;
        let c = self.cache.locked();
        let s = c.stats();
        Ok(match name.to_ascii_lowercase().as_str() {
            "hits" => int(s.hits),
            "misses" => int(s.misses),
            "hitrate" => int(s.hit_rate()),
            "evictioncount" => int(s.eviction_count),
            "reapcount" => int(s.reap_count),
            "garbagecollections" => int(s.garbage_collections),
            "size" => int(0),
            "objectcount" => int(c.object_count()),
            "expiredcount" => int(c.expired_count(now())),
            "started" => {
                let started = s.started;
                drop(c);
                date(vm, started)
            }
            "lastreapdatetime" => {
                let last = s.last_reap;
                drop(c);
                date(vm, last)
            }
            "tostruct" => {
                drop(c);
                self.to_struct(vm)
            }
            _ => return Err(format!("Cache stats method '{name}' not found")),
        })
    }
}

// ----------------------------------------------------------------------------
// Provider (the object `cache()` returns)
// ----------------------------------------------------------------------------

/// The object behind `cache()`.
struct CacheObject<V> {
    /// The cache this object operates on.
    cache: CacheHandle<V>,
}

impl<V> std::fmt::Debug for StatsObject<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CacheStats")
    }
}

impl<V> std::fmt::Debug for CacheObject<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cache")
    }
}

impl<V> std::fmt::Debug for ServiceObject<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CacheService")
    }
}

/// The entry an event carries, with the methods of BoxLang's `BoxCacheEntry`.
struct EntryObject<V> {
    /// A snapshot of the entry when the event was recorded.
    entry: CacheEntry<V>,
}

impl<V> std::fmt::Debug for EntryObject<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CacheEntry")
    }
}

impl<V: CacheValue> BxNativeObject for EntryObject<V> {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, _args: &[BxValue]) -> Result<BxValue, String> {
        let e = &self.entry;
        match name.to_ascii_lowercase().as_str() {
            "cachename" => Ok(object(vm, KeyObject { name: e.cache_name.clone() })),
            "key" => Ok(object(vm, KeyObject { name: e.key.clone() })),
            "hits" => Ok(int(e.hits)),
            "timeout" => Ok(int(e.timeout)),
            "lastaccesstimeout" => Ok(int(e.last_access_timeout)),
            "created" => Ok(date(vm, e.created)),
            "lastaccessed" => Ok(date(vm, e.last_accessed)),
            "iseternal" => Ok(BxValue::new_bool(e.is_eternal())),
            "value" => attempt(vm, Some(e.value.clone())),
            "rawvalue" => e.value.to_vm(vm),
            "metadata" => e.metadata.to_vm(vm),
            "tostruct" => entry_struct(vm, e),
            "getmemento" => {
                let memento = entry_struct(vm, e)?;
                let value = e.value.to_vm(vm)?;
                memento.as_gc_id().map(|id| vm.struct_set(id, "value", value));
                Ok(memento)
            }
            _ => Err(format!("Cache entry method '{name}' not found")),
        }
    }
}

/// Announces one event to the listeners of this VM. Does nothing when nobody listens.
fn announce_event<V: CacheValue>(vm: &mut dyn BxVM, cache: &CacheHandle<V>, event: CacheEvent<V>) -> Result<(), String> {
    let name = event.name();
    if !vm.has_interceptors(name) {
        return Ok(());
    }
    let cache_value = object(vm, CacheObject::<V> { cache: cache.clone() });
    let mut pairs: Vec<(&str, BxValue)> = vec![("cache", cache_value)];
    match event {
        CacheEvent::Inserted { key, entry } => {
            pairs.push(("key", object(vm, KeyObject { name: key })));
            pairs.push(("entry", object(vm, EntryObject { entry })));
        }
        CacheEvent::Updated { key, old_value, entry } => {
            pairs.push(("key", object(vm, KeyObject { name: key })));
            pairs.push(("oldEntry", attempt(vm, old_value)?));
            pairs.push(("newEntry", object(vm, EntryObject { entry })));
        }
        CacheEvent::BeforeRemoved { key } => pairs.push(("key", string(vm, key))),
        CacheEvent::AfterRemoved { key, cleared } => {
            pairs.push(("key", string(vm, key)));
            pairs.push(("cleared", BxValue::new_bool(cleared)));
        }
        CacheEvent::ClearedAll { filter } => {
            if let Some(filter) = filter {
                pairs.push(("filter", object(vm, FilterObject { filter })));
            }
        }
    }
    let data = struct_of(vm, pairs);
    vm.announce(name, data)
}

/// Announces the events a cache recorded since the last time.
pub(super) fn announce_cache_events<V: CacheValue>(vm: &mut dyn BxVM, cache: &CacheHandle<V>) -> Result<(), String> {
    let events = cache.locked().take_events();
    events.into_iter().try_for_each(|event| announce_event(vm, cache, event))
}

/// Announces the events of every cache of the service, for the ones that were recorded by a timed reap.
pub(super) fn announce_all_events<V: CacheValue>(vm: &mut dyn BxVM) -> Result<(), String> {
    let pending = V::service().locked().take_events();
    for (cache, events) in pending {
        for event in events {
            announce_event(vm, &cache, event)?;
        }
    }
    Ok(())
}

/// The struct form of an entry, `getCachedObjectMetadata`'s result.
fn entry_struct<V: CacheValue>(vm: &mut dyn BxVM, entry: &CacheEntry<V>) -> Result<BxValue, String> {
    let created = date(vm, entry.created);
    let accessed = date(vm, entry.last_accessed);
    let cache_name = string(vm, entry.cache_name.clone());
    let key = string(vm, entry.key.clone());
    let metadata = entry.metadata.to_vm(vm)?;
    Ok(struct_of(
        vm,
        vec![
            ("cacheName", cache_name),
            ("hits", int(entry.hits)),
            ("timeout", int(entry.timeout)),
            ("lastAccessTimeout", int(entry.last_access_timeout)),
            ("created", created),
            ("lastAccessed", accessed),
            ("key", key),
            ("metadata", metadata),
            ("isEternal", BxValue::new_bool(entry.is_eternal())),
        ],
    ))
}

/// Builds a struct whose values are computed per key.
fn map_of<T>(vm: &mut dyn BxVM, items: Vec<(String, T)>, mut value: impl FnMut(&mut dyn BxVM, T) -> Result<BxValue, String>) -> Result<BxValue, String> {
    let id = vm.struct_new();
    for (key, item) in items {
        let v = value(vm, item)?;
        vm.struct_set(id, &key, v);
    }
    Ok(BxValue::new_ptr(id))
}

/// `getOrSet`: returns the cached value, or builds it with `make` and stores it.
///
/// Like BoxLang the key is read twice on a miss, and a stored null counts as a miss. No lock is
/// held while `make` runs, so it may use the same cache.
pub(super) fn get_or_set_value<V: CacheValue>(
    vm: &mut dyn BxVM,
    cache: &CacheHandle<V>,
    key: &str,
    metadata: V,
    timeout: Option<i64>,
    last_access: Option<i64>,
    make: impl FnOnce(&mut dyn BxVM) -> Result<BxValue, String>,
) -> Result<BxValue, String> {
    for _ in 0..2 {
        let found = cache.locked().get(key, now())?;
        if let Some(found) = found {
            let value = found.to_vm(vm)?;
            if !value.is_null() {
                return Ok(value);
            }
        }
    }
    let made = make(vm)?;
    let copy = cache.locked().holds_copies();
    let value = V::from_vm(vm, made, copy)?;
    cache.locked().set(key, value, metadata, timeout, last_access, now())?;
    Ok(made)
}

impl<V: CacheValue> CacheObject<V> {
    /// Stores one value with the arguments of `set( key, value, timeout, lastAccessTimeout, metadata )`.
    fn set_one(&self, vm: &mut dyn BxVM, key: BxValue, value: BxValue, rest: &[BxValue]) -> Result<SetOutcome, String> {
        let key = key_arg(vm, key)?;
        let timeout = long_arg(vm, rest.first())?;
        let last_access = long_arg(vm, rest.get(1))?;
        let copy = self.cache.locked().holds_copies();
        let metadata = match rest.get(2).filter(|m| !m.is_null()) {
            Some(m) => V::from_vm(vm, *m, copy)?,
            None => empty_metadata(vm, copy)?,
        };
        let value = V::from_vm(vm, value, copy)?;
        self.cache.locked().set(&key, value, metadata, timeout, last_access, now())
    }

    /// `get` and `getQuiet` for a list of keys, as a struct of attempts.
    fn attempts(&self, vm: &mut dyn BxVM, keys: Vec<String>, quiet: bool) -> Result<BxValue, String> {
        let mut found: Vec<(String, Option<V>)> = Vec::new();
        for k in keys {
            let v = if quiet { self.cache.locked().get_quiet(&k) } else { self.cache.locked().get(&k, now())? };
            found.push((k, v));
        }
        map_of(vm, found, |vm, v| attempt(vm, v))
    }
}

impl<V: CacheValue> BxNativeObject for CacheObject<V> {
    fn native_data(&self, kind: &str) -> Option<*mut std::ffi::c_void> {
        (kind == CACHE_BRAND).then_some(self as *const Self as *mut std::ffi::c_void)
    }

    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        let result = self.dispatch(vm, id, name, args).map_err(|e| application_error(vm, e));
        // Whatever the call did, the listeners hear about it, in order.
        let announced = announce_cache_events(vm, &self.cache);
        let value = result?;
        announced?;
        Ok(value)
    }
}

impl<V: CacheValue> CacheObject<V> {
    /// Runs one method of the cache object.
    fn dispatch(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        let cache = self.cache.clone();
        // The timed reap of this cache, if it is due. See `BoxCacheProvider::reap_if_due`.
        let _ = cache.locked().reap_if_due(now());
        let method = name.to_ascii_lowercase();
        let first_filter = args.first().and_then(|a| filter_arg(vm, *a));
        match method.as_str() {
            "getname" => {
                let name = cache.locked().name().to_string();
                Ok(object(vm, KeyObject { name }))
            }
            "gettype" => Ok(string(vm, "BoxCacheProvider")),
            "setname" => {
                let new_name = args.first().map(|a| vm.to_string(*a)).unwrap_or_default();
                cache.locked().set_name(new_name);
                Ok(object(vm, CacheObject::<V> { cache }))
            }
            "isenabled" => Ok(BxValue::new_bool(cache.locked().is_enabled())),
            // BoxCacheProvider switches reporting on when it is configured, and nothing switches it off.
            "isreportingenabled" => Ok(BxValue::new_bool(true)),
            "getcacheservice" => Ok(object(vm, ServiceObject::<V>(PhantomData))),
            "getsize" => {
                let n = cache.locked().size(first_filter.as_ref());
                Ok(int(n))
            }
            "getkeys" => {
                let keys = cache.locked().get_keys(first_filter.as_ref());
                Ok(string_array(vm, keys))
            }
            "getstats" => Ok(object(vm, StatsObject::<V> { cache })),
            "clearstats" => {
                cache.locked().clear_stats(now());
                Ok(BxValue::new_null())
            }
            "getconfig" => {
                let (cache_name, props): (String, Vec<(String, ConfigValue)>) = {
                    let c = cache.locked();
                    (c.name().to_string(), c.config().properties().to_vec())
                };
                let properties = vm.struct_new();
                for (key, value) in props {
                    let v = match value {
                        ConfigValue::Int(i) => BxValue::new_int(i),
                        ConfigValue::Bool(b) => BxValue::new_bool(b),
                        ConfigValue::Str(s) => string(vm, s),
                    };
                    vm.struct_set(properties, &key, v);
                }
                let cache_name = string(vm, cache_name);
                let provider = string(vm, "BoxCacheProvider");
                Ok(struct_of(vm, vec![("name", cache_name), ("provider", provider), ("properties", BxValue::new_ptr(properties))]))
            }
            "get" | "getquiet" => {
                let quiet = method == "getquiet";
                if let Some(f) = first_filter {
                    let keys = cache.locked().get_keys(Some(&f));
                    return self.attempts(vm, keys, quiet);
                }
                let many = args.len() > 1 || args.first().is_some_and(|a| vm.is_array_value(*a));
                if many {
                    let keys = keys_arg(vm, args)?;
                    return self.attempts(vm, keys, quiet);
                }
                let key = key_arg(vm, *args.first().ok_or("get() requires a key")?)?;
                let value = if quiet { cache.locked().get_quiet(&key) } else { cache.locked().get(&key, now())? };
                attempt(vm, value)
            }
            "getasync" => {
                let key = key_arg(vm, *args.first().ok_or("getAsync() requires a key")?)?;
                let value = cache.locked().get(&key, now())?;
                let result = attempt(vm, value)?;
                let future = vm.future_new();
                vm.future_resolve(future, result)?;
                Ok(future)
            }
            "lookup" | "lookupquiet" => {
                let quiet = method == "lookupquiet";
                let run = |c: &CacheHandle<V>, k: &str| {
                    if quiet { c.locked().lookup_quiet(k, now()) } else { c.locked().lookup(k, now()) }
                };
                if let Some(f) = first_filter {
                    let keys = cache.locked().get_keys(Some(&f));
                    let found = keys.into_iter().map(|k| { let hit = run(&cache, &k); (k, hit) }).collect();
                    return map_of(vm, found, |_, hit| Ok(BxValue::new_bool(hit)));
                }
                let many = args.len() > 1 || args.first().is_some_and(|a| vm.is_array_value(*a));
                if many {
                    let found = keys_arg(vm, args)?.into_iter().map(|k| { let hit = run(&cache, &k); (k, hit) }).collect();
                    return map_of(vm, found, |_, hit| Ok(BxValue::new_bool(hit)));
                }
                let key = key_arg(vm, *args.first().ok_or("lookup() requires a key")?)?;
                Ok(BxValue::new_bool(run(&cache, &key)))
            }
            "set" => {
                let first = *args.first().ok_or("set() requires a key")?;
                if vm.is_struct_value(first) {
                    let id = first.as_gc_id().ok_or("set() requires a struct")?;
                    for key in vm.struct_key_array(id) {
                        let value = vm.struct_get(id, &key);
                        let key_value = string(vm, key);
                        self.set_one(vm, key_value, value, &args[1..])?;
                    }
                } else {
                    let value = args.get(1).copied().unwrap_or_else(BxValue::new_null);
                    self.set_one(vm, first, value, args.get(2..).unwrap_or(&[]))?;
                }
                Ok(BxValue::new_null())
            }
            "getorset" => {
                let key = key_arg(vm, *args.first().ok_or("getOrSet() requires a key")?)?;
                let supplier = *args.get(1).ok_or("getOrSet() requires a supplier")?;
                let timeout = long_arg(vm, args.get(2))?;
                let last_access = long_arg(vm, args.get(3))?;
                let copy = cache.locked().holds_copies();
                let metadata = match args.get(4).filter(|m| !m.is_null()) {
                    Some(m) => V::from_vm(vm, *m, copy)?,
                    None => empty_metadata(vm, copy)?,
                };
                let chunk = vm.current_chunk().ok_or("No chunk context available")?;
                get_or_set_value(vm, &cache, &key, metadata, timeout, last_access, |vm| vm.call_function_by_value(&supplier, Vec::new(), chunk))
            }
            "clear" | "clearquiet" => {
                let quiet = method == "clearquiet";
                let many = args.len() > 1 || args.first().is_some_and(|a| vm.is_array_value(*a));
                if many {
                    let mut found = Vec::new();
                    for k in keys_arg(vm, args)? {
                        let hit = if quiet { cache.locked().clear_quiet(&k)? } else { cache.locked().clear(&k)? };
                        found.push((k, hit));
                    }
                    return map_of(vm, found, |_, hit| Ok(BxValue::new_bool(hit)));
                }
                let key = key_arg(vm, *args.first().ok_or("clear() requires a key")?)?;
                Ok(BxValue::new_bool(if quiet { cache.locked().clear_quiet(&key)? } else { cache.locked().clear(&key)? }))
            }
            "clearall" => Ok(BxValue::new_bool(cache.locked().clear_all(first_filter.as_ref())?)),
            "clearbyprefix" => {
                let prefixes = keys_arg(vm, &args[..1.min(args.len())])?;
                let max = long_arg(vm, args.get(1))?.unwrap_or(i64::MAX).max(0) as usize;
                let started = std::time::Instant::now();
                let victims: Vec<String> = cache
                    .locked()
                    .get_keys(None)
                    .into_iter()
                    .filter(|k| prefixes.iter().any(|p| k.starts_with(p.as_str())))
                    .take(max)
                    .collect();
                for key in &victims {
                    cache.locked().clear(key)?;
                }
                let cache_name = string(vm, cache.locked().name().to_string());
                let prefixes = string_array(vm, prefixes);
                Ok(struct_of(
                    vm,
                    vec![
                        ("cacheName", cache_name),
                        ("prefixes", prefixes),
                        ("deleted", int(victims.len())),
                        ("durationMs", int(started.elapsed().as_millis())),
                    ],
                ))
            }
            "getcachedobjectmetadata" => {
                let key = key_arg(vm, *args.first().ok_or("getCachedObjectMetadata() requires a key")?)?;
                let entry = cache.locked().cached_object_metadata(&key, now())?;
                match entry {
                    Some(e) => entry_struct(vm, &e),
                    None => Ok(BxValue::new_ptr(vm.struct_new())),
                }
            }
            "getstoremetadatareport" => {
                let limit = long_arg(vm, args.first())?.map_or(usize::MAX, |n| n.max(0) as usize);
                let report = cache.locked().store_metadata_report(limit, now())?;
                let id = vm.struct_new();
                for (key, entry) in report {
                    let v = match entry {
                        Some(e) => entry_struct(vm, &e)?,
                        None => BxValue::new_ptr(vm.struct_new()),
                    };
                    vm.struct_set(id, &key, v);
                }
                Ok(BxValue::new_ptr(id))
            }
            "getstoremetadatakeymap" => {
                let id = vm.struct_new();
                for field in ["cacheName", "hits", "timeout", "lastAccessTimeout", "created", "lastAccessed", "metadata", "key", "isEternal"] {
                    let v = string(vm, field);
                    vm.struct_set(id, field, v);
                }
                Ok(BxValue::new_ptr(id))
            }
            "reap" => {
                cache.locked().reap(now())?;
                Ok(BxValue::new_null())
            }
            "shutdown" => {
                cache.locked().shutdown();
                Ok(BxValue::new_null())
            }
            _ => Err(format!("Cache method '{name}' not found")),
        }
    }
}

/// The BoxValidationException BoxLang raises when a cache is missing.
pub(super) fn missing_cache<V: CacheValue>(vm: &mut dyn BxVM, name: &str) -> String {
    let available = V::service().locked().registered_caches().join(", ");
    let message = format!("Input [cacheName] for component [cache] Cache {name} does not exist. Available caches are: [{available}]");
    typed_error(vm, "BoxValidationException", message)
}

/// Finds a cache by name for the program running now: the application's own cache of that name
/// first, then the global one. Fails with the cache service's own message.
pub(super) fn find_cache<V: CacheValue>(vm: &mut dyn BxVM, name: &str) -> Result<CacheHandle<V>, String> {
    V::service().locked().reap_due_caches(now());
    announce_all_events::<V>(vm)?;
    let service = V::service();
    let service = service.locked();
    match application_name(vm) {
        Some(app) if service.has_cache(&format!("{app}:{name}")) => service.get_cache(&format!("{app}:{name}")),
        _ => service.get_cache(name),
    }
}

/// Like [`find_cache`], failing with the validation error `cache()` throws.
pub(super) fn resolve_cache<V: CacheValue>(vm: &mut dyn BxVM, name: &str) -> Result<CacheHandle<V>, String> {
    find_cache::<V>(vm, name).map_err(|_| missing_cache::<V>(vm, name))
}

// ----------------------------------------------------------------------------
// Query caching
// ----------------------------------------------------------------------------

/// The name of the cache that holds a query for the call that names `requested` (the `cacheProvider`
/// option) or none. The lookup is the one `cache()` makes, so inside an application `<app>:default` wins.
///
/// # Errors
///
/// An `Application` exception, `Cache [x] does not exist. Valid caches are: [..]`, when the cache does not exist.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn query_cache_name(vm: &mut dyn BxVM, requested: Option<&str>) -> Result<String, String> {
    let name = requested.unwrap_or(crate::cache::DEFAULT_CACHE);
    if shared() { query_cache_name_of::<PortableValue>(vm, name) } else { query_cache_name_of::<Held>(vm, name) }
}

/// [`query_cache_name`] for one value mode.
#[cfg(not(target_arch = "wasm32"))]
fn query_cache_name_of<V: CacheValue>(vm: &mut dyn BxVM, name: &str) -> Result<String, String> {
    // BoxLang raises the service's own error here, an `Application` exception, not the validation error `cache()` throws.
    let handle = find_cache::<V>(vm, name).map_err(|message| typed_error(vm, "Application", message))?;
    let resolved = handle.locked().name().to_string();
    Ok(resolved)
}

/// Reads a cached query, counting a hit or a miss like `cache().get()`. `None` is a miss.
///
/// # Errors
///
/// Fails when the cache is missing, its store cannot be read, or the key holds something that is not a query.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn query_cache_get(vm: &mut dyn BxVM, cache: &str, key: &str) -> Result<Option<crate::datasource::traits::QueryResult>, String> {
    if shared() { query_cache_get_of::<PortableValue>(vm, cache, key) } else { query_cache_get_of::<Held>(vm, cache, key) }
}

/// [`query_cache_get`] for one value mode.
#[cfg(not(target_arch = "wasm32"))]
fn query_cache_get_of<V: CacheValue>(vm: &mut dyn BxVM, cache: &str, key: &str) -> Result<Option<crate::datasource::traits::QueryResult>, String> {
    let handle = V::service().locked().get_cache(cache)?;
    let found = handle.locked().get(key, now())?;
    announce_all_events::<V>(vm)?;
    let Some(found) = found else { return Ok(None) };
    let value = found.to_vm(vm)?;
    let pointer = vm
        .native_object_data(value, crate::datasource::QUERY_BRAND)
        .ok_or_else(|| format!("The cache entry [{key}] of the cache [{cache}] is not a query."))?;
    // SAFETY: only `BxQuery::native_data` hands out a pointer for this brand, and it points at the query
    // that is alive inside the VM for the duration of this call.
    Ok(Some(unsafe { &*(pointer as *const crate::datasource::BxQuery) }.to_result()))
}

/// Stores a query result under `key`. A `None` timeout is the cache's default and 0 is eternal.
///
/// # Errors
///
/// Fails when the cache is missing, the timeouts are negative, or its store cannot write the entry.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn query_cache_set(
    vm: &mut dyn BxVM,
    cache: &str,
    key: &str,
    result: &crate::datasource::traits::QueryResult,
    timeout: Option<i64>,
    last_access_timeout: Option<i64>,
) -> Result<(), String> {
    if shared() {
        query_cache_set_of::<PortableValue>(vm, cache, key, result, timeout, last_access_timeout)
    } else {
        query_cache_set_of::<Held>(vm, cache, key, result, timeout, last_access_timeout)
    }
}

/// [`query_cache_set`] for one value mode.
#[cfg(not(target_arch = "wasm32"))]
fn query_cache_set_of<V: CacheValue>(
    vm: &mut dyn BxVM,
    cache: &str,
    key: &str,
    result: &crate::datasource::traits::QueryResult,
    timeout: Option<i64>,
    last_access_timeout: Option<i64>,
) -> Result<(), String> {
    let handle = V::service().locked().get_cache(cache)?;
    let copy = handle.locked().holds_copies();
    let query = object(vm, crate::datasource::BxQuery::from_result(result.clone()));
    let value = V::from_vm(vm, query, copy)?;
    let metadata = empty_metadata::<V>(vm, copy)?;
    handle.locked().set(key, value, metadata, timeout, last_access_timeout, now())?;
    announce_all_events::<V>(vm)
}

/// Removes a cached query, as `cache().clear( key )` does. A missing key is not an error.
///
/// # Errors
///
/// Fails when the cache is missing or its store cannot remove the entry.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn query_cache_clear(vm: &mut dyn BxVM, cache: &str, key: &str) -> Result<(), String> {
    if shared() { query_cache_clear_of::<PortableValue>(vm, cache, key) } else { query_cache_clear_of::<Held>(vm, cache, key) }
}

/// [`query_cache_clear`] for one value mode.
#[cfg(not(target_arch = "wasm32"))]
fn query_cache_clear_of<V: CacheValue>(vm: &mut dyn BxVM, cache: &str, key: &str) -> Result<(), String> {
    let handle = V::service().locked().get_cache(cache)?;
    handle.locked().clear(key)?;
    announce_all_events::<V>(vm)
}

/// `cache( cacheName )` for one kind of cached value.
fn cache_of<V: CacheValue>(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = match args.first() {
        Some(v) if !v.is_null() => vm.to_string(*v),
        _ => crate::cache::DEFAULT_CACHE.to_string(),
    };
    let handle = resolve_cache::<V>(vm, &name)?;
    Ok(object(vm, CacheObject::<V> { cache: handle }))
}

/// `cache( cacheName )`.
fn cache(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if shared() { cache_of::<PortableValue>(vm, args) } else { cache_of::<Held>(vm, args) }
}

/// `cacheNames()`.
fn cache_names(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let names = if shared() {
        PortableValue::service().locked().registered_caches()
    } else {
        Held::service().locked().registered_caches()
    };
    Ok(string_array(vm, names))
}

/// `cacheProviders()`.
fn cache_providers(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let names = if shared() {
        PortableValue::service().locked().registered_providers()
    } else {
        Held::service().locked().registered_providers()
    };
    Ok(string_array(vm, names))
}

// ----------------------------------------------------------------------------
// Service
// ----------------------------------------------------------------------------

/// The object `cacheService()` returns.
struct ServiceObject<V>(PhantomData<V>);

/// Reads a properties struct as the strings BoxLang's coercion starts from.
fn properties_arg(vm: &dyn BxVM, value: Option<&BxValue>) -> Result<Vec<(String, String)>, String> {
    let Some(value) = value.filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
    let id = value.as_gc_id().filter(|_| vm.is_struct_value(*value)).ok_or("Cache properties must be a struct")?;
    Ok(vm.struct_key_array(id).into_iter().map(|k| { let v = vm.to_string(vm.struct_get(id, &k)); (k, v) }).collect())
}

impl<V: CacheValue> BxNativeObject for ServiceObject<V> {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        V::service().locked().reap_due_caches(now());
        announce_all_events::<V>(vm)?;
        let result = self.dispatch(vm, id, name, args).map_err(|e| application_error(vm, e));
        let announced = announce_all_events::<V>(vm);
        let value = result?;
        announced?;
        Ok(value)
    }
}

impl<V: CacheValue> ServiceObject<V> {
    /// Announces a service event with the data BoxLang sends: the service and a cache or a cache name.
    fn announce(vm: &mut dyn BxVM, event: &str, cache: Option<&CacheHandle<V>>, cache_name: Option<&str>) -> Result<(), String> {
        if !vm.has_interceptors(event) {
            return Ok(());
        }
        let mut pairs = vec![("cacheService", object(vm, ServiceObject::<V>(PhantomData)))];
        if let Some(cache) = cache {
            pairs.push(("cache", object(vm, CacheObject::<V> { cache: cache.clone() })));
        }
        if let Some(name) = cache_name {
            pairs.push(("cacheName", object(vm, KeyObject { name: name.to_string() })));
        }
        let data = struct_of(vm, pairs);
        vm.announce(event, data)
    }

    /// Announces a service event with the service and the given named caches, as `replaceCache` does.
    fn announce_caches(vm: &mut dyn BxVM, event: &str, caches: &[(&str, &CacheHandle<V>)]) -> Result<(), String> {
        if !vm.has_interceptors(event) {
            return Ok(());
        }
        let mut pairs = vec![("cacheService", object(vm, ServiceObject::<V>(PhantomData)))];
        for (key, cache) in caches {
            pairs.push((*key, object(vm, CacheObject::<V> { cache: (*cache).clone() })));
        }
        let data = struct_of(vm, pairs);
        vm.announce(event, data)
    }

    /// Shuts a cache down and unregisters it, announcing each step. Nothing happens for an unknown name.
    fn shutdown_named(vm: &mut dyn BxVM, cache_name: &str) -> Result<(), String> {
        let svc = V::service();
        let Ok(cache) = svc.locked().get_cache(cache_name) else { return Ok(()) };
        Self::announce(vm, "beforeCacheShutdown", Some(&cache), None)?;
        cache.locked().shutdown();
        Self::announce(vm, "afterCacheShutdown", Some(&cache), None)?;
        Self::announce(vm, "beforeCacheRemoval", Some(&cache), None)?;
        svc.locked().shutdown_cache(cache_name);
        Self::announce(vm, "afterCacheRemoval", None, Some(cache_name))
    }

    /// Runs one method of the service object.
    fn dispatch(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        let svc = V::service();
        let text = |vm: &dyn BxVM, i: usize| args.get(i).map(|a| vm.to_string(*a)).unwrap_or_default();
        match name.to_ascii_lowercase().as_str() {
            "hascache" => Ok(BxValue::new_bool(svc.locked().has_cache(&text(vm, 0)))),
            "hasprovider" => Ok(BxValue::new_bool(svc.locked().has_provider(&text(vm, 0)))),
            "getcache" => {
                let handle = svc.locked().get_cache(&text(vm, 0))?;
                Ok(object(vm, CacheObject::<V> { cache: handle }))
            }
            "getdefaultcache" => {
                let handle = svc.locked().default_cache();
                Ok(object(vm, CacheObject::<V> { cache: handle }))
            }
            "getregisteredcaches" => {
                let names = svc.locked().registered_caches();
                Ok(string_array(vm, names))
            }
            "getregisteredproviders" => {
                let names = svc.locked().registered_providers();
                Ok(string_array(vm, names))
            }
            "createcache" | "createcacheifabsent" => {
                let props = properties_arg(vm, args.get(2))?;
                let (cache_name, provider) = (text(vm, 0), text(vm, 1));
                let existed = svc.locked().has_cache(&cache_name);
                let created = if name.eq_ignore_ascii_case("createcache") {
                    svc.locked().create_cache(&cache_name, &provider, &props, now())
                } else {
                    svc.locked().create_cache_if_absent(&cache_name, &provider, &props, now())
                }?;
                if !existed {
                    Self::announce(vm, "afterCacheRegistration", Some(&created), None)?;
                }
                Ok(object(vm, CacheObject::<V> { cache: created }))
            }
            "createdefaultcache" => {
                let created = svc.locked().create_default_cache(&text(vm, 0), now())?;
                Self::announce(vm, "afterCacheRegistration", Some(&created), None)?;
                Ok(object(vm, CacheObject::<V> { cache: created }))
            }
            "registercache" => {
                let cache = args.first().and_then(|a| cache_arg::<V>(vm, *a)).ok_or("registerCache needs a cache")?;
                svc.locked().register_cache(cache.clone())?;
                Self::announce(vm, "afterCacheRegistration", Some(&cache), None)?;
                Ok(object(vm, CacheObject::<V> { cache }))
            }
            "replacecache" => {
                let cache_name = text(vm, 0);
                let new_cache = args.get(1).and_then(|a| cache_arg::<V>(vm, *a)).ok_or("replaceCache needs a cache")?;
                let old = svc.locked().get_cache(&cache_name).ok();
                if let Some(old) = old {
                    Self::announce_caches(vm, "beforeCacheReplacement", &[("oldCache", &old), ("newCache", &new_cache)])?;
                    Self::shutdown_named(vm, &cache_name)?;
                }
                svc.locked().register_cache(new_cache.clone())?;
                Self::announce(vm, "afterCacheRegistration", Some(&new_cache), None)?;
                Ok(object(vm, ServiceObject::<V>(PhantomData)))
            }
            "registerprovider" => {
                svc.locked().register_provider(&text(vm, 0), &text(vm, 1))?;
                Ok(object(vm, ServiceObject::<V>(PhantomData)))
            }
            "removeprovider" => Ok(BxValue::new_bool(svc.locked().remove_provider(&text(vm, 0)))),
            "getprovider" => {
                let class = svc.locked().provider_class(&text(vm, 0))?;
                Ok(string(vm, class))
            }
            "shutdowncache" => {
                let cache_name = text(vm, 0);
                Self::shutdown_named(vm, &cache_name)?;
                Ok(BxValue::new_null())
            }
            "clearallcaches" => {
                svc.locked().clear_all_caches()?;
                Ok(BxValue::new_null())
            }
            "reapallcaches" => {
                svc.locked().reap_all_caches(now())?;
                Ok(BxValue::new_null())
            }
            "removeallcaches" => {
                svc.locked().remove_all_caches();
                Ok(BxValue::new_null())
            }
            other => Err(format!("Cache service method '{other}' is not supported yet")),
        }
    }
}

// ----------------------------------------------------------------------------
// Application caches
// ----------------------------------------------------------------------------

/// VM global that holds the name of the application the program runs in.
const APPLICATION_NAME: &str = "__mb_application_name";

/// The name of the application this VM runs, when it runs in one.
pub(super) fn application_name(vm: &dyn BxVM) -> Option<String> {
    let value = vm.get_global_value(APPLICATION_NAME)?;
    (!value.is_null()).then(|| vm.to_string(value))
}

/// Reads the `caches` an application declares: names and their `provider` and `properties`.
fn declared_caches(vm: &dyn BxVM, caches: Option<BxValue>) -> Result<Vec<(String, String, Vec<(String, String)>)>, String> {
    let Some(caches) = caches.filter(|c| !c.is_null()) else { return Ok(Vec::new()) };
    let id = caches.as_gc_id().filter(|_| vm.is_struct_value(caches)).ok_or("The application's caches setting must be a struct")?;
    let mut declared = Vec::new();
    for name in vm.struct_key_array(id) {
        let definition = vm.struct_get(id, &name);
        let def_id = definition.as_gc_id().filter(|_| vm.is_struct_value(definition)).ok_or_else(|| format!("The definition of the cache [{name}] must be a struct"))?;
        let provider = Some(vm.struct_get(def_id, "provider")).filter(|p| !p.is_null()).map_or("BoxCacheProvider".to_string(), |p| vm.to_string(p));
        let properties = properties_arg(vm, Some(&vm.struct_get(def_id, "properties")))?;
        declared.push((name, provider, properties));
    }
    Ok(declared)
}

/// Creates the caches an application declares, named `<application>:<cache>`, and makes `cache()`
/// look there first. A cache that already exists is kept.
fn application_start_of<V: CacheValue>(vm: &mut dyn BxVM, app: &str, caches: Option<BxValue>) -> Result<(), String> {
    for (name, provider, properties) in declared_caches(vm, caches)? {
        let full = format!("{app}:{name}");
        let existed = V::service().locked().has_cache(&full);
        let created = V::service().locked().create_cache_if_absent(&full, &provider, &properties, now())?;
        if !existed {
            ServiceObject::<V>::announce(vm, "afterCacheRegistration", Some(&created), None)?;
        }
    }
    announce_all_events::<V>(vm)
}

/// Shuts down the caches an application declared.
fn application_end_of<V: CacheValue>(vm: &mut dyn BxVM, app: &str, caches: Option<BxValue>) -> Result<(), String> {
    for (name, _, _) in declared_caches(vm, caches)? {
        ServiceObject::<V>::shutdown_named(vm, &format!("{app}:{name}"))?;
    }
    announce_all_events::<V>(vm)
}

/// Announces the end of the cache service, as BoxLang does when the runtime shuts down: the
/// service event, every cache shut down and removed with its own events, then the service event again.
///
/// A host calls this once, after the last script line. Listeners registered with
/// `boxRegisterInterceptor()` hear `beforeCacheServiceShutdown` and `afterCacheServiceShutdown` with
/// the data `cacheService`.
///
/// # Errors
///
/// Fails when a listener throws.
pub fn service_shutdown(vm: &mut dyn BxVM) -> Result<(), String> {
    if shared() { service_shutdown_of::<PortableValue>(vm) } else { service_shutdown_of::<Held>(vm) }
}

/// [`service_shutdown`] for one value mode.
fn service_shutdown_of<V: CacheValue>(vm: &mut dyn BxVM) -> Result<(), String> {
    let none: [(&str, &CacheHandle<V>); 0] = [];
    ServiceObject::<V>::announce_caches(vm, "beforeCacheServiceShutdown", &none)?;
    let names = V::service().locked().registered_caches();
    for name in names {
        ServiceObject::<V>::shutdown_named(vm, &name)?;
    }
    ServiceObject::<V>::announce_caches(vm, "afterCacheServiceShutdown", &none)?;
    announce_all_events::<V>(vm)
}

/// Tells the cache that this VM runs in the application `name`, without creating anything. A host
/// that keeps globals per request calls this at the start of each request.
pub fn set_application_name(vm: &mut dyn BxVM, name: &str) {
    let value = string(vm, name);
    vm.insert_global(APPLICATION_NAME.to_string(), value);
}

/// Tells the cache that this VM runs in the application `name`, and creates its declared caches.
///
/// # Errors
///
/// Fails when the `caches` setting is not a struct of struct definitions, or a cache cannot be created.
pub fn application_start(vm: &mut dyn BxVM, name: &str, caches: Option<BxValue>) -> Result<(), String> {
    set_application_name(vm, name);
    let names: Vec<String> = declared_caches(vm, caches)?.into_iter().map(|(cache, _, _)| cache).collect();
    RUNNING_APPLICATIONS.with(|apps| {
        let mut apps = apps.borrow_mut();
        apps.retain(|(app, _)| app != name);
        apps.push((name.to_string(), names));
    });
    if shared() { application_start_of::<PortableValue>(vm, name, caches) } else { application_start_of::<Held>(vm, name, caches) }
}

thread_local! {
    /// The applications of this thread that started and have not ended, for the runtime to end when it goes down.
    static RUNNING_APPLICATIONS: RefCell<Vec<(String, Vec<String>)>> = const { RefCell::new(Vec::new()) };
}

/// Ends the applications that started on this thread and have not ended: shuts down the caches each declared,
/// with their events. The runtime does this when it goes down.
///
/// # Errors
///
/// The first error of shutting a cache down. Every application gets its turn.
pub fn end_running_applications(vm: &mut dyn BxVM) -> Result<(), String> {
    let running: Vec<(String, Vec<String>)> = RUNNING_APPLICATIONS.with(|apps| std::mem::take(&mut *apps.borrow_mut()));
    let mut first = None;
    for (app, names) in running {
        for name in names {
            let full = format!("{app}:{name}");
            let ended = if shared() { ServiceObject::<PortableValue>::shutdown_named(vm, &full) } else { ServiceObject::<Held>::shutdown_named(vm, &full) };
            if let Err(error) = ended {
                first.get_or_insert(error);
            }
        }
    }
    let announced = if shared() { announce_all_events::<PortableValue>(vm) } else { announce_all_events::<Held>(vm) };
    first.map_or(announced, Err)
}

/// Shuts down the caches the application `name` declared.
///
/// # Errors
///
/// The errors of shutting a cache down.
pub fn application_end(vm: &mut dyn BxVM, name: &str, caches: Option<BxValue>) -> Result<(), String> {
    RUNNING_APPLICATIONS.with(|apps| apps.borrow_mut().retain(|(app, _)| app != name));
    if shared() { application_end_of::<PortableValue>(vm, name, caches) } else { application_end_of::<Held>(vm, name, caches) }
}

/// `__bxCacheApplicationStart( name, caches )`, called by the application wrapper of a program.
fn application_start_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = args.first().map(|a| vm.to_string(*a)).unwrap_or_default();
    application_start(vm, &name, args.get(1).copied())?;
    Ok(BxValue::new_null())
}

/// `__bxCacheApplicationEnd( name, caches )`.
fn application_end_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = args.first().map(|a| vm.to_string(*a)).unwrap_or_default();
    application_end(vm, &name, args.get(1).copied())?;
    Ok(BxValue::new_null())
}

/// `cacheService()`.
fn cache_service(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    Ok(if shared() {
        object(vm, ServiceObject::<PortableValue>(PhantomData))
    } else {
        object(vm, ServiceObject::<Held>(PhantomData))
    })
}

/// The values `systemCacheClear()` accepts, in BoxLang's spelling. Most name a JVM structure that MatchBox
/// does not have (class resolvers, compiled pages, method handles): BoxLang accepts those names too, and
/// they clear nothing here.
const SYSTEM_CACHES: [&str; 17] = [
    "all", "applicationdescriptor", "cfc", "class", "classfiles", "codesnippets", "component", "ct", "customtag", "function", "http",
    "methodhandle", "object", "page", "query", "tag", "template",
];

/// The key prefix of a cached query, which `systemCacheClear( "query" )` removes.
pub(crate) const QUERY_CACHE_PREFIX: &str = "BL_QUERY_";

/// `systemCacheClear( cacheName = "all" )`: clears system level caches. Of BoxLang's list, `query` removes
/// the keys of cached queries from the default cache, `object` and `template` empty the default cache, and
/// `codesnippets` and `http` empty the internal cache of that name. The other names are accepted and clear nothing.
///
/// # Errors
///
/// A `BoxValidationException` for a name that is not in the list.
fn system_cache_clear(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = args.first().filter(|a| !a.is_null()).map_or_else(|| "all".to_string(), |a| vm.to_string(*a)).to_lowercase();
    if !SYSTEM_CACHES.contains(&name.as_str()) {
        let message = format!(
            "Input [cacheName] for component [systemCacheClear] must be one of the following values: {}",
            SYSTEM_CACHES.join(", ")
        );
        return Err(typed_error(vm, "BoxValidationException", message));
    }
    if shared() { system_cache_clear_of::<PortableValue>(vm, &name)? } else { system_cache_clear_of::<Held>(vm, &name)? }
    Ok(BxValue::new_null())
}

/// [`system_cache_clear`] for one value mode, with the name already checked and lower case.
fn system_cache_clear_of<V: CacheValue>(vm: &mut dyn BxVM, name: &str) -> Result<(), String> {
    let all = name == "all";
    let svc = V::service();
    let default = svc.locked().default_cache();
    if all || name == "query" {
        let filter = KeyFilter::wildcard(&format!("{QUERY_CACHE_PREFIX}*"), true)?;
        default.locked().clear_all(Some(&filter))?;
    }
    if all || name == "object" || name == "template" {
        default.locked().clear_all(None)?;
    }
    for (kind, cache_name) in [("http", "bxHttpClients"), ("codesnippets", "bxCodeSnippets")] {
        if all || name == kind {
            let cache = svc.locked().get_cache(cache_name).ok();
            if let Some(cache) = cache {
                cache.locked().clear_all(None)?;
            }
        }
    }
    announce_all_events::<V>(vm)
}

/// Registers the BoxLang cache BIFs.
pub fn register_cache_bifs(bifs: &mut HashMap<String, NativeBif>) {
    bifs.insert("cache".to_string(), NativeBif { func: cache, params: params!["cachename" = Str("default")] });
    bifs.insert("cacheFilter".to_string(), NativeBif { func: cache_filter, params: params!["filter", "useregex" = Bool(false)] });
    bifs.insert("cacheNames".to_string(), NativeBif { func: cache_names, params: params![] });
    bifs.insert("cacheProviders".to_string(), NativeBif { func: cache_providers, params: params![] });
    bifs.insert("cacheService".to_string(), NativeBif { func: cache_service, params: params![] });
    bifs.insert("systemCacheClear".to_string(), NativeBif { func: system_cache_clear, params: params!["cachename" = Str("all")] });
    bifs.insert("__bxcacheapplicationstart".to_string(), NativeBif::positional(application_start_bif));
    bifs.insert("__bxcacheapplicationend".to_string(), NativeBif::positional(application_end_bif));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cache definition with text properties, as the configuration reader builds them.
    fn definition(name: &str, properties: &[(&str, &str)]) -> CacheDefinition {
        (name.to_string(), "BoxCacheProvider".to_string(), properties.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect())
    }

    /// Oracle case 32: BoxLang's built-in caches have their own properties.
    #[test]
    fn built_in_caches_have_boxlangs_properties() {
        let service = build_service::<Held>(&[]);
        let max_objects = |name: &str| service.get_cache(name).unwrap().locked().config().int("maxObjects");
        assert_eq!(max_objects("default"), Some(1000));
        assert_eq!(max_objects("bxSessions"), Some(100_000));
        assert_eq!(max_objects("bxRegex"), Some(500));
        assert_eq!(service.get_cache("bxHttpClients").unwrap().locked().config().int("defaultTimeout"), Some(60));
        assert_eq!(service.get_cache("bxCodeSnippets").unwrap().locked().config().str("objectStore"), Some("ConcurrentSoftReferenceStore"));
    }

    /// A configured cache with a built-in name replaces it and keeps none of its settings, as BoxLang does
    /// (probe of `boxlang.json` with `bxSessions`, `bxRegex` and `default` declared).
    #[test]
    fn a_configured_cache_replaces_a_built_in_one() {
        let service = build_service::<Held>(&[
            definition("bxSessions", &[("maxObjects", "5")]),
            definition("bxRegex", &[("defaultTimeout", "11")]),
            definition("default", &[("maxObjects", "55")]),
            definition("extra", &[("maxObjects", "7")]),
        ]);
        let config = |name: &str| service.get_cache(name).unwrap().locked().config().clone();
        assert_eq!(config("default").int("maxObjects"), Some(55));
        assert_eq!(config("bxSessions").int("maxObjects"), Some(5));
        assert_eq!(config("bxSessions").int("defaultTimeout"), Some(3600), "nothing of the built-in's own properties is kept");
        assert_eq!(config("bxRegex").int("maxObjects"), Some(1000));
        assert_eq!(config("bxRegex").str("objectStore"), Some("ConcurrentStore"));
        assert_eq!(config("bxRegex").int("defaultTimeout"), Some(11));
        assert_eq!(config("extra").int("maxObjects"), Some(7));
        assert_eq!(service.registered_caches().len(), 6, "a replaced cache is not registered twice");
    }
}
