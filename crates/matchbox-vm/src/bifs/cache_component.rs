//! The `bx:cache` component: caches values and the output of its body.

use super::cache::{
    CacheValue, Held, application_error, empty_metadata, get_or_set_value, now, find_cache, shared, typed_error,
};
use crate::cache::{CacheHandle, Locked, PortableValue};
use crate::types::{BxVM, BxValue};

/// The seconds in a day: `timespan` and `idleTime` are given in days.
const SECONDS_IN_DAY: f64 = 86_400.0;

/// What the `action` attribute may be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Cache,
    Content,
    ClientCache,
    ServerCache,
    Flush,
    Delete,
    Put,
    Get,
}

impl Action {
    /// Reads the attribute, which defaults to `cache`. `optimal` is another name for `cache`.
    fn parse(text: &str) -> Option<Self> {
        Some(match text.trim().to_ascii_lowercase().as_str() {
            "cache" | "optimal" => Self::Cache,
            "content" => Self::Content,
            "clientcache" => Self::ClientCache,
            "servercache" => Self::ServerCache,
            "flush" => Self::Flush,
            "delete" => Self::Delete,
            "put" => Self::Put,
            "get" => Self::Get,
            _ => return None,
        })
    }

    /// The lower case name, for messages.
    fn name(self) -> &'static str {
        match self {
            Self::Cache => "cache",
            Self::Content => "content",
            Self::ClientCache => "clientcache",
            Self::ServerCache => "servercache",
            Self::Flush => "flush",
            Self::Delete => "delete",
            Self::Put => "put",
            Self::Get => "get",
        }
    }
}

/// The attributes of the component call.
struct Attributes {
    /// The struct the compiler built from the tag.
    id: usize,
}

impl Attributes {
    /// An attribute that was given and is not null.
    fn get(&self, vm: &dyn BxVM, name: &str) -> Option<BxValue> {
        Some(vm.struct_get(self.id, name)).filter(|v| !v.is_null())
    }

    /// A string attribute.
    fn text(&self, vm: &dyn BxVM, name: &str) -> Option<String> {
        self.get(vm, name).map(|v| vm.to_string(v))
    }

    /// A boolean attribute with a default.
    fn flag(&self, vm: &dyn BxVM, name: &str, default: bool) -> bool {
        self.get(vm, name).map_or(default, |v| vm.is_truthy(v))
    }

    /// A duration attribute in days, as seconds.
    fn seconds(&self, vm: &dyn BxVM, name: &str) -> Result<Option<i64>, String> {
        let Some(value) = self.get(vm, name) else { return Ok(None) };
        // A duration (`createTimeSpan()`) is its length, whatever the unit of a plain number.
        if let Some(duration) = super::duration::of(vm, value) {
            return Ok(Some(duration.seconds() as i64));
        }
        let days: f64 = if value.is_number() { value.as_number() } else { vm.to_string(value).trim().parse().map_err(|_| format!("Can't cast [{}] to a double.", vm.to_string(value)))? };
        Ok(Some((days * SECONDS_IN_DAY) as i64))
    }
}

/// Runs the body and returns what it wrote, without writing it.
pub(crate) fn process_body(vm: &mut dyn BxVM, body: BxValue) -> Result<String, String> {
    if body.is_null() {
        return Ok(String::new());
    }
    let context = vm.execution_context()?;
    let chunk = vm.current_chunk().ok_or("Component body context unavailable")?;
    vm.begin_output_capture();
    let result = vm.call_function_by_value(&body, vec![context], chunk);
    let output = vm.end_output_capture().unwrap_or_default();
    result?;
    Ok(output)
}

/// Puts a value in the variable the `name` attribute names: a local of the function the tag is in,
/// or a variable of the program when it is not in a function.
pub(crate) fn set_variable(vm: &mut dyn BxVM, name: &str, value: BxValue) -> Result<(), String> {
    let context = vm.execution_context()?;
    let context_id = context.as_gc_id().ok_or("Execution context unavailable")?;
    let scope = BxValue::new_ptr(vm.string_new("local".to_string()));
    match vm.native_object_call_method(context_id, "getScopeNearby", &[scope]).ok().and_then(|found| found.as_gc_id()) {
        Some(id) => vm.struct_set(id, name, value),
        None => vm.insert_global(name.to_string(), value),
    }
    Ok(())
}

/// Runs `bx:cache` for one kind of cached value.
fn run_of<V: CacheValue>(vm: &mut dyn BxVM, attributes: BxValue, body: BxValue) -> Result<(), String> {
    let id = attributes.as_gc_id().ok_or("Component attributes must be a struct")?;
    let attrs = Attributes { id };
    let action_text = attrs.text(vm, "action").unwrap_or_else(|| "cache".to_string());
    let action = Action::parse(&action_text).ok_or("Invalid action")?;
    let key = attrs.text(vm, "key").or_else(|| attrs.text(vm, "id"));
    let value = attrs.get(vm, "value");
    let variable = attrs.text(vm, "name");
    let use_cache = attrs.flag(vm, "usecache", true);
    let throw_on_error = attrs.flag(vm, "throwonerror", false);
    let mut timespan = attrs.seconds(vm, "timespan")?;
    let idle = attrs.seconds(vm, "idletime")?;
    if timespan.is_none() {
        timespan = idle;
    }
    if matches!(action, Action::Get | Action::Put) && key.is_none() {
        return Err(format!("An explict key attribute is required for the cache action [{}]", action.name()));
    }
    let mut result: Option<BxValue> = None;
    if !use_cache {
        if matches!(action, Action::ClientCache | Action::ServerCache) {
            return Ok(());
        }
        result = Some(match value {
            Some(v) => v,
            None => {
                let text = process_body(vm, body)?;
                BxValue::new_ptr(vm.string_new(text))
            }
        });
    }
    if matches!(action, Action::ClientCache | Action::ServerCache) {
        // Another part of the runtime would have to take these over, and none does.
        return Err(format!("The specified cache action [{}] is is not valid in the current runtime", action.name()));
    }
    let cache = target_cache::<V>(vm, &attrs)?;
    let timeout = timespan.unwrap_or(0);
    let last_access = idle.unwrap_or(0);
    match action {
        Action::Get => {
            let variable_name = variable.as_deref().ok_or("A variable name is required when specifying the cache action [get]")?;
            let key = key.as_deref().unwrap_or_default();
            let found = if throw_on_error { cache.locked().get(key, now())? } else { cache.locked().get_quiet(key) };
            let Some(found) = found else {
                return Err(typed_error(vm, "Application", "Attempt is empty".to_string()));
            };
            let read = found.to_vm(vm)?;
            if read.is_null() {
                return Err(typed_error(vm, "Application", "Attempt is empty".to_string()));
            }
            let read = trimmed(vm, read, &attrs);
            return set_variable(vm, variable_name, read);
        }
        Action::Put => {
            let key = key.as_deref().unwrap_or_default();
            let stored = match value {
                Some(v) => v,
                None => {
                    let text = process_body(vm, body)?;
                    BxValue::new_ptr(vm.string_new(text))
                }
            };
            let copy = cache.locked().holds_copies();
            let outcome = V::from_vm(vm, stored, copy).and_then(|held| {
                let metadata = empty_metadata::<V>(vm, copy)?;
                cache.locked().set(key, held, metadata, Some(timeout), Some(last_access), now()).map(|_| ())
            });
            if let Err(error) = outcome {
                if throw_on_error {
                    return Err(format!("An error occurred while attempting to set the cache value: {error}"));
                }
            }
        }
        Action::Cache | Action::Content => {
            // Every tag in the program has its own entry, and a `key` adds to it, as in BoxLang.
            let mut body_key = implicit_key(vm, body);
            if let Some(key) = &key {
                body_key.push('_');
                body_key.push_str(key);
            }
            let copy = cache.locked().holds_copies();
            let metadata = empty_metadata::<V>(vm, copy)?;
            let output = get_or_set_value(vm, &cache, &body_key, metadata, Some(timeout), Some(last_access), |vm| {
                let text = process_body(vm, body)?;
                Ok(BxValue::new_ptr(vm.string_new(text)))
            })?;
            let text = vm.to_string(output);
            if !text.is_empty() {
                vm.write_output(&text);
            }
        }
        Action::Flush => match key {
            Some(key) => {
                if throw_on_error { cache.locked().clear(&key)?; } else { cache.locked().clear_quiet(&key)?; }
            }
            None => {
                if let Err(error) = cache.locked().clear_all(None) && throw_on_error {
                    return Err(format!("An error occurred while attempting to flush the cache: {error}"));
                }
            }
        },
        Action::Delete => {
            let key = key.ok_or("The cache method [delete] was specified but no key was provided for deletion")?;
            if throw_on_error { cache.locked().clear(&key)?; } else { cache.locked().clear_quiet(&key)?; }
        }
        Action::ClientCache | Action::ServerCache => {}
    }
    if let (Some(name), Some(result)) = (variable, result) {
        let result = trimmed(vm, result, &attrs);
        set_variable(vm, &name, result)?;
    }
    Ok(())
}

/// Trims a string result when `stripWhitespace` is on.
fn trimmed(vm: &mut dyn BxVM, value: BxValue, attrs: &Attributes) -> BxValue {
    if attrs.flag(vm, "stripwhitespace", false) && vm.is_string_value(value) {
        let text = vm.to_string(value);
        return BxValue::new_ptr(vm.string_new(text.trim().to_string()));
    }
    value
}

/// The key of a body that has no `key`: the same for every run of the same tag.
fn implicit_key(vm: &mut dyn BxVM, body: BxValue) -> String {
    // A body function is named after the line and position of its tag, so it tells the tags apart.
    let name = vm.to_string(body);
    let mut hash: u32 = 17;
    for byte in name.bytes() {
        hash = hash.wrapping_mul(31).wrapping_add(u32::from(byte));
    }
    format!("BL_TEMPLATE_{hash:x}")
}

/// The cache the call works on: `cacheName`, a cache of the folder in `directory`, or the default.
fn target_cache<V: CacheValue>(vm: &mut dyn BxVM, attrs: &Attributes) -> Result<CacheHandle<V>, String> {
    if let Some(name) = attrs.text(vm, "cachename") {
        return find_cache::<V>(vm, &name);
    }
    if let Some(directory) = attrs.text(vm, "directory") {
        let service = V::service();
        if !service.locked().has_cache(&directory) {
            let properties = vec![
                ("objectStore".to_string(), "FileSystemStore".to_string()),
                ("directory".to_string(), directory.clone()),
                ("useLastAccessTimeouts".to_string(), "true".to_string()),
            ];
            service.locked().create_cache(&directory, "BoxCacheProvider", &properties, now())?;
        }
        return find_cache::<V>(vm, &directory);
    }
    find_cache::<V>(vm, crate::cache::DEFAULT_CACHE)
}

/// Runs `bx:cache`: `attributes` is the struct of the tag, `body` its body function or null.
///
/// # Errors
///
/// Fails like BoxLang's component: an invalid `action`, a missing `key` or `name`, an unavailable
/// cache, or an error of the body.
pub(crate) fn run(vm: &mut dyn BxVM, attributes: BxValue, body: BxValue) -> Result<(), String> {
    let id = attributes.as_gc_id().ok_or("Component attributes must be a struct")?;
    let action = Some(vm.struct_get(id, "action")).filter(|v| !v.is_null()).map(|v| vm.to_string(v));
    if action.as_deref().is_some_and(|text| Action::parse(text).is_none()) {
        let message = "Input [action] for component [Cache] must be one of the following values: flush, get, clientcache, content, servercache, put, cache, optimal, delete".to_string();
        return Err(typed_error(vm, "BoxValidationException", message));
    }
    // BoxLang reports every other failure of the component as an application error.
    let result = if shared() { run_of::<PortableValue>(vm, attributes, body) } else { run_of::<Held>(vm, attributes, body) };
    result.map_err(|e| application_error(vm, e))
}
