//! The BoxLang cache BIFs and the native objects behind them.
//!
//! The pure cache logic lives in [`crate::cache`]. This module is the VM glue: it keeps one
//! [`CacheService`] per thread, stores values as rooted handles so the garbage collector keeps
//! them alive and `get` returns the very object that was `set`, and exposes the provider, stats,
//! filter, service and attempt objects with BoxLang's method names.

use crate::cache::{
    CacheEntry, CacheHandle, CacheService, ConfigValue, KeyFilter, SetOutcome,
};
use crate::types::{BxNativeObject, BxVM, BxValue, NativeBif};
use crate::vm::gc::RootedValue;
use chrono::{DateTime, Utc};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// A cached value: a rooted VM handle.
type Value = Rc<RootedValue>;

/// Brand `native_object_data` uses to recognize a [`FilterObject`].
const FILTER_BRAND: &str = "matchbox.cache.filter";

thread_local! {
    /// The cache service of the VM running on this thread.
    static SERVICE: Rc<RefCell<CacheService<Value>>> = Rc::new(RefCell::new(CacheService::new(free_memory_probe(), Utc::now())));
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

/// The cache service of this thread's VM.
fn service() -> Rc<RefCell<CacheService<Value>>> {
    SERVICE.with(Rc::clone)
}

/// The current time, read in one place so the glue stays easy to follow.
fn now() -> DateTime<Utc> {
    Utc::now()
}

// ----------------------------------------------------------------------------
// Value helpers
// ----------------------------------------------------------------------------

/// Wraps a native object and returns the value that points at it.
fn object(vm: &mut dyn BxVM, obj: impl BxNativeObject + 'static) -> BxValue {
    BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(obj))))
}

/// A BoxLang string value.
fn string(vm: &mut dyn BxVM, s: impl Into<String>) -> BxValue {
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

/// Roots a value so the cache can keep it.
fn root(vm: &mut dyn BxVM, value: BxValue) -> Result<Value, String> {
    vm.retain_value(value)
}

/// Reads a rooted value back.
fn unroot(vm: &dyn BxVM, value: &Value) -> Result<BxValue, String> {
    vm.read_retained_value(value)
}

/// A new empty struct, rooted, the default entry metadata.
fn empty_metadata(vm: &mut dyn BxVM) -> Result<Value, String> {
    let id = vm.struct_new();
    root(vm, BxValue::new_ptr(id))
}

/// A cache key from an argument. A null key is an error.
fn key_arg(vm: &dyn BxVM, value: BxValue) -> Result<String, String> {
    if value.is_null() {
        return Err("Cache key cannot be null".to_string());
    }
    Ok(vm.to_string(value))
}

/// A timeout argument in seconds: `None` when missing, null or blank, otherwise a whole number.
fn long_arg(vm: &dyn BxVM, value: Option<&BxValue>) -> Result<Option<i64>, String> {
    let Some(value) = value.filter(|v| !v.is_null()) else { return Ok(None) };
    let text = vm.to_string(*value);
    if vm.is_string_value(*value) && text.trim().is_empty() {
        return Ok(None);
    }
    let cast_error = || format!("Can't cast [{text}] to a long.");
    let n: f64 = if value.is_number() { value.as_number() } else { text.trim().parse().map_err(|_| cast_error())? };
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

/// Throws a typed BoxLang exception and returns the message to propagate.
fn typed_error(vm: &mut dyn BxVM, kind: &str, message: String) -> String {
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
    /// The value, `None` for an empty attempt.
    value: Option<Value>,
}

impl std::fmt::Debug for AttemptObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.value.is_some() { "Attempt[..]" } else { "Attempt.empty" })
    }
}

/// Builds an attempt from a cached value, empty when there is none or it is null.
fn attempt(vm: &mut dyn BxVM, value: Option<Value>) -> Result<BxValue, String> {
    let value = match value {
        Some(v) if unroot(vm, &v)?.is_null() => None,
        other => other,
    };
    Ok(object(vm, AttemptObject { value }))
}

impl AttemptObject {
    /// The value, or `BxValue` null when empty.
    fn read(&self, vm: &dyn BxVM) -> Result<BxValue, String> {
        match &self.value {
            Some(v) => unroot(vm, v),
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
                    Err(typed_error(vm, "NoElementException", "Attempt is empty".to_string()))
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
                    return attempt(vm, None);
                }
                let func = args.first().ok_or("map() requires a function")?;
                let value = self.read(vm)?;
                let mapped = Self::call(vm, func, vec![value])?;
                let rooted = root(vm, mapped)?;
                attempt(vm, Some(rooted))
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
#[derive(Debug)]
struct StatsObject {
    /// The cache the counters belong to.
    cache: CacheHandle<Value>,
}

impl StatsObject {
    /// The `toStruct()` result.
    fn to_struct(&self, vm: &mut dyn BxVM) -> BxValue {
        let c = self.cache.borrow();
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

impl BxNativeObject for StatsObject {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, _args: &[BxValue]) -> Result<BxValue, String> {
        let c = self.cache.borrow();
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
#[derive(Debug)]
struct CacheObject {
    /// The cache this object operates on.
    cache: CacheHandle<Value>,
}

/// The struct form of an entry, `getCachedObjectMetadata`'s result.
fn entry_struct(vm: &mut dyn BxVM, entry: &CacheEntry<Value>) -> Result<BxValue, String> {
    let created = date(vm, entry.created);
    let accessed = date(vm, entry.last_accessed);
    let cache_name = string(vm, entry.cache_name.clone());
    let key = string(vm, entry.key.clone());
    let metadata = unroot(vm, &entry.metadata)?;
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

impl CacheObject {
    /// Stores one value with the arguments of `set( key, value, timeout, lastAccessTimeout, metadata )`.
    fn set_one(&self, vm: &mut dyn BxVM, key: BxValue, value: BxValue, rest: &[BxValue]) -> Result<SetOutcome, String> {
        let key = key_arg(vm, key)?;
        let timeout = long_arg(vm, rest.first())?;
        let last_access = long_arg(vm, rest.get(1))?;
        let metadata = match rest.get(2).filter(|m| !m.is_null()) {
            Some(m) => root(vm, *m)?,
            None => empty_metadata(vm)?,
        };
        let value = root(vm, value)?;
        self.cache.borrow_mut().set(&key, value, metadata, timeout, last_access, now())
    }

    /// `get` and `getQuiet` for a list of keys, as a struct of attempts.
    fn attempts(&self, vm: &mut dyn BxVM, keys: Vec<String>, quiet: bool) -> Result<BxValue, String> {
        let found: Vec<(String, Option<Value>)> = keys
            .into_iter()
            .map(|k| {
                let v = if quiet { self.cache.borrow().get_quiet(&k) } else { self.cache.borrow_mut().get(&k, now()) };
                (k, v)
            })
            .collect();
        map_of(vm, found, |vm, v| attempt(vm, v))
    }
}

impl BxNativeObject for CacheObject {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        let cache = self.cache.clone();
        let method = name.to_ascii_lowercase();
        let first_filter = args.first().and_then(|a| filter_arg(vm, *a));
        match method.as_str() {
            "getname" => {
                let name = cache.borrow().name().to_string();
                Ok(object(vm, KeyObject { name }))
            }
            "gettype" => Ok(string(vm, "BoxCacheProvider")),
            "isenabled" => Ok(BxValue::new_bool(cache.borrow().is_enabled())),
            "getsize" => {
                let n = cache.borrow().size(first_filter.as_ref());
                Ok(int(n))
            }
            "getkeys" => {
                let keys = cache.borrow().get_keys(first_filter.as_ref());
                Ok(string_array(vm, keys))
            }
            "getstats" => Ok(object(vm, StatsObject { cache })),
            "clearstats" => {
                cache.borrow_mut().clear_stats(now());
                Ok(BxValue::new_null())
            }
            "getconfig" => {
                let (cache_name, props): (String, Vec<(String, ConfigValue)>) = {
                    let c = cache.borrow();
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
                    let keys = cache.borrow().get_keys(Some(&f));
                    return self.attempts(vm, keys, quiet);
                }
                let many = args.len() > 1 || args.first().is_some_and(|a| vm.is_array_value(*a));
                if many {
                    let keys = keys_arg(vm, args)?;
                    return self.attempts(vm, keys, quiet);
                }
                let key = key_arg(vm, *args.first().ok_or("get() requires a key")?)?;
                let value = if quiet { cache.borrow().get_quiet(&key) } else { cache.borrow_mut().get(&key, now()) };
                attempt(vm, value)
            }
            "getasync" => {
                let key = key_arg(vm, *args.first().ok_or("getAsync() requires a key")?)?;
                let value = cache.borrow_mut().get(&key, now());
                let result = attempt(vm, value)?;
                let future = vm.future_new();
                vm.future_resolve(future, result)?;
                Ok(future)
            }
            "lookup" | "lookupquiet" => {
                let quiet = method == "lookupquiet";
                let run = |c: &CacheHandle<Value>, k: &str| {
                    if quiet { c.borrow().lookup_quiet(k, now()) } else { c.borrow_mut().lookup(k, now()) }
                };
                if let Some(f) = first_filter {
                    let keys = cache.borrow().get_keys(Some(&f));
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
            "set" | "setquiet" => {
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
                let metadata = match args.get(4).filter(|m| !m.is_null()) {
                    Some(m) => root(vm, *m)?,
                    None => empty_metadata(vm)?,
                };
                let chunk = vm.current_chunk().ok_or("No chunk context available")?;
                // Like BoxLang the key is read twice on a miss, and a stored null counts as a miss.
                for _ in 0..2 {
                    let found = cache.borrow_mut().get(&key, now());
                    if let Some(found) = found {
                        let value = unroot(vm, &found)?;
                        if !value.is_null() {
                            return Ok(value);
                        }
                    }
                }
                let made = vm.call_function_by_value(&supplier, Vec::new(), chunk)?;
                let value = root(vm, made)?;
                cache.borrow_mut().set(&key, value, metadata, timeout, last_access, now())?;
                Ok(made)
            }
            "clear" | "clearquiet" => {
                let many = args.len() > 1 || args.first().is_some_and(|a| vm.is_array_value(*a));
                if many {
                    let found = keys_arg(vm, args)?.into_iter().map(|k| { let hit = cache.borrow_mut().clear(&k); (k, hit) }).collect();
                    return map_of(vm, found, |_, hit| Ok(BxValue::new_bool(hit)));
                }
                let key = key_arg(vm, *args.first().ok_or("clear() requires a key")?)?;
                Ok(BxValue::new_bool(cache.borrow_mut().clear(&key)))
            }
            "clearall" => Ok(BxValue::new_bool(cache.borrow_mut().clear_all(first_filter.as_ref()))),
            "clearbyprefix" => {
                let prefixes = keys_arg(vm, &args[..1.min(args.len())])?;
                let max = long_arg(vm, args.get(1))?.unwrap_or(i64::MAX).max(0) as usize;
                let started = std::time::Instant::now();
                let victims: Vec<String> = cache
                    .borrow()
                    .get_keys(None)
                    .into_iter()
                    .filter(|k| prefixes.iter().any(|p| k.starts_with(p.as_str())))
                    .take(max)
                    .collect();
                for key in &victims {
                    cache.borrow_mut().clear(key);
                }
                let cache_name = string(vm, cache.borrow().name().to_string());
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
                let entry = cache.borrow_mut().cached_object_metadata(&key, now());
                match entry {
                    Some(e) => entry_struct(vm, &e),
                    None => Ok(BxValue::new_ptr(vm.struct_new())),
                }
            }
            "getstoremetadatareport" => {
                let limit = long_arg(vm, args.first())?.map_or(usize::MAX, |n| n.max(0) as usize);
                let report = cache.borrow_mut().store_metadata_report(limit, now());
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
                cache.borrow_mut().reap(now())?;
                Ok(BxValue::new_null())
            }
            "shutdown" => {
                cache.borrow_mut().shutdown();
                Ok(BxValue::new_null())
            }
            _ => Err(format!("Cache method '{name}' not found")),
        }
    }
}

/// The BoxValidationException BoxLang raises when a cache is missing.
fn missing_cache(vm: &mut dyn BxVM, name: &str) -> String {
    let available = service().borrow().registered_caches().join(", ");
    let message = format!("Input [cacheName] for component [cache] Cache {name} does not exist. Available caches are: [{available}]");
    typed_error(vm, "BoxValidationException", message)
}

/// `cache( cacheName )`.
fn cache(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = match args.first() {
        Some(v) if !v.is_null() => vm.to_string(*v),
        _ => crate::cache::DEFAULT_CACHE.to_string(),
    };
    let found = service().borrow().get_cache(&name);
    match found {
        Ok(handle) => Ok(object(vm, CacheObject { cache: handle })),
        Err(_) => Err(missing_cache(vm, &name)),
    }
}

/// `cacheNames()`.
fn cache_names(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let names = service().borrow().registered_caches();
    Ok(string_array(vm, names))
}

/// `cacheProviders()`.
fn cache_providers(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let names = service().borrow().registered_providers();
    Ok(string_array(vm, names))
}

// ----------------------------------------------------------------------------
// Service
// ----------------------------------------------------------------------------

/// The object `cacheService()` returns.
#[derive(Debug)]
struct ServiceObject;

/// Reads a properties struct as the strings BoxLang's coercion starts from.
fn properties_arg(vm: &dyn BxVM, value: Option<&BxValue>) -> Result<Vec<(String, String)>, String> {
    let Some(value) = value.filter(|v| !v.is_null()) else { return Ok(Vec::new()) };
    let id = value.as_gc_id().filter(|_| vm.is_struct_value(*value)).ok_or("Cache properties must be a struct")?;
    Ok(vm.struct_key_array(id).into_iter().map(|k| { let v = vm.to_string(vm.struct_get(id, &k)); (k, v) }).collect())
}

impl BxNativeObject for ServiceObject {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        let svc = service();
        let text = |vm: &dyn BxVM, i: usize| args.get(i).map(|a| vm.to_string(*a)).unwrap_or_default();
        match name.to_ascii_lowercase().as_str() {
            "hascache" => Ok(BxValue::new_bool(svc.borrow().has_cache(&text(vm, 0)))),
            "hasprovider" => Ok(BxValue::new_bool(svc.borrow().has_provider(&text(vm, 0)))),
            "getcache" => {
                let handle = svc.borrow().get_cache(&text(vm, 0))?;
                Ok(object(vm, CacheObject { cache: handle }))
            }
            "getdefaultcache" => {
                let handle = svc.borrow().default_cache();
                Ok(object(vm, CacheObject { cache: handle }))
            }
            "getregisteredcaches" => {
                let names = svc.borrow().registered_caches();
                Ok(string_array(vm, names))
            }
            "getregisteredproviders" => {
                let names = svc.borrow().registered_providers();
                Ok(string_array(vm, names))
            }
            "createcache" | "createcacheifabsent" => {
                let props = properties_arg(vm, args.get(2))?;
                let (cache_name, provider) = (text(vm, 0), text(vm, 1));
                let created = if name.eq_ignore_ascii_case("createcache") {
                    svc.borrow_mut().create_cache(&cache_name, &provider, &props, now())
                } else {
                    svc.borrow_mut().create_cache_if_absent(&cache_name, &provider, &props, now())
                }?;
                Ok(object(vm, CacheObject { cache: created }))
            }
            "createdefaultcache" => {
                let created = svc.borrow_mut().create_default_cache(&text(vm, 0), now())?;
                Ok(object(vm, CacheObject { cache: created }))
            }
            "shutdowncache" => {
                svc.borrow_mut().shutdown_cache(&text(vm, 0));
                Ok(BxValue::new_null())
            }
            "clearallcaches" => {
                svc.borrow().clear_all_caches();
                Ok(BxValue::new_null())
            }
            "reapallcaches" => {
                svc.borrow().reap_all_caches(now())?;
                Ok(BxValue::new_null())
            }
            "removeallcaches" => {
                svc.borrow_mut().remove_all_caches();
                Ok(BxValue::new_null())
            }
            other => Err(format!("Cache service method '{other}' is not supported yet")),
        }
    }
}

/// `cacheService()`.
fn cache_service(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    Ok(object(vm, ServiceObject))
}

/// Registers the five BoxLang cache BIFs.
pub fn register_cache_bifs(bifs: &mut HashMap<String, NativeBif>) {
    bifs.insert("cache".to_string(), NativeBif { func: cache, params: params!["cachename" = Str("default")] });
    bifs.insert("cacheFilter".to_string(), NativeBif { func: cache_filter, params: params!["filter", "useregex" = Bool(false)] });
    bifs.insert("cacheNames".to_string(), NativeBif { func: cache_names, params: params![] });
    bifs.insert("cacheProviders".to_string(), NativeBif { func: cache_providers, params: params![] });
    bifs.insert("cacheService".to_string(), NativeBif { func: cache_service, params: params![] });
}
