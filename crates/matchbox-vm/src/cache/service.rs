//! The registry of named caches.

use super::config::CacheConfig;
use super::events::CacheEvent;
use super::key::CacheKey;
use super::persist::Persist;
use super::provider::BoxCacheProvider;
use chrono::{DateTime, Utc};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// A shared handle to one cache.
pub type CacheHandle<V> = Arc<Mutex<BoxCacheProvider<V>>>;

/// Locks a mutex, ignoring poisoning: a cache stays usable after a panic elsewhere.
pub trait Locked<T> {
    /// The guard of the lock.
    fn locked(&self) -> MutexGuard<'_, T>;
}

impl<T> Locked<T> for Mutex<T> {
    fn locked(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Name of the cache `cache()` returns without arguments.
pub const DEFAULT_CACHE: &str = "default";

/// The caches BoxLang registers at startup besides `default`, used for its own sessions, HTTP clients, code
/// snippets and regexes, with the properties BoxLang's default configuration gives them. Everything not
/// listed is the cache default.
const INTERNAL_CACHES: [(&str, &[(&str, &str)]); 4] = [
    ("bxSessions", &[("maxObjects", "100000"), ("resetTimeoutOnAccess", "true"), ("useLastAccessTimeouts", "false")]),
    ("bxHttpClients", &[("defaultTimeout", "60"), ("defaultLastAccessTimeout", "30")]),
    ("bxCodeSnippets", &[("maxObjects", "10000"), ("objectStore", "ConcurrentSoftReferenceStore")]),
    ("bxRegex", &[("maxObjects", "500"), ("objectStore", "ConcurrentSoftReferenceStore")]),
];

/// True when `name` is `default` or one of BoxLang's internal caches, which a configuration may redefine.
pub fn is_builtin_cache(name: &str) -> bool {
    DEFAULT_CACHE.eq_ignore_ascii_case(name) || INTERNAL_CACHES.iter().any(|(n, _)| n.eq_ignore_ascii_case(name))
}

/// The provider names `createCache` accepts, in the order `getRegisteredProviders` lists the first.
const PROVIDERS: [&str; 2] = ["BoxCacheProvider", "BoxCache"];

/// Providers and caches by name, both matched ignoring case.
///
/// The core providers (`BoxCacheProvider`, and its alias `BoxCache`) are always there. Providers
/// added by [`CacheService::register_provider`] sit beside them and can be removed again.
pub struct CacheService<V> {
    /// Providers added with `registerProvider`: the name they were registered under and the core provider they build.
    custom_providers: Vec<(CacheKey, String)>,
    /// Caches in registration order.
    caches: Vec<(CacheKey, CacheHandle<V>)>,
    /// Reads free memory for the `freeMemoryPercentageThreshold` setting.
    free_memory_percent: Option<fn() -> f64>,
}

impl<V: Clone + Persist> CacheService<V> {
    /// Creates the service with `default` and BoxLang's internal caches registered.
    ///
    /// # Panics
    ///
    /// Never in practice: the built-in caches use default properties, which always build.
    pub fn new(free_memory_percent: Option<fn() -> f64>, now: DateTime<Utc>) -> Self {
        let mut service = Self { custom_providers: Vec::new(), caches: Vec::new(), free_memory_percent };
        service.create_default_cache(DEFAULT_CACHE, now).expect("default properties always build");
        for (name, properties) in INTERNAL_CACHES {
            let properties: Vec<(String, String)> = properties.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
            service.create_cache(name, PROVIDERS[0], &properties, now).expect("the built-in properties always build");
        }
        service
    }

    /// Names of the registered providers: the core provider, then the custom ones in registration order.
    pub fn registered_providers(&self) -> Vec<String> {
        std::iter::once(PROVIDERS[0].to_string()).chain(self.custom_providers.iter().map(|(k, _)| k.name().to_string())).collect()
    }

    /// True when `name` is a core provider or a custom one.
    pub fn has_provider(&self, name: &str) -> bool {
        Self::is_core_provider(name) || self.custom_providers.iter().any(|(k, _)| *k == CacheKey::new(name))
    }

    /// True when `name` is a core provider (matched ignoring case, `BoxCache` included).
    fn is_core_provider(name: &str) -> bool {
        PROVIDERS.iter().any(|p| p.eq_ignore_ascii_case(name))
    }

    /// Adds a provider under `name` that builds the core provider `class`.
    ///
    /// BoxLang takes a JVM class here. MatchBox has none, so the class is the name of a core provider and
    /// the new name becomes another way to ask for it.
    ///
    /// # Errors
    ///
    /// `Custom Provider [name] already exists.` when the name is a core or custom provider, and
    /// `The provider class [x] is not a core provider.` when `class` names no core provider.
    pub fn register_provider(&mut self, name: &str, class: &str) -> Result<(), String> {
        if self.has_provider(name) {
            return Err(format!("Custom Provider [{name}] already exists."));
        }
        let core = PROVIDERS
            .iter()
            .find(|p| p.eq_ignore_ascii_case(class))
            .ok_or_else(|| format!("The provider class [{class}] is not a core provider. MatchBox providers are the core ones: {}.", PROVIDERS[0]))?;
        self.custom_providers.push((CacheKey::new(name), (*core).to_string()));
        Ok(())
    }

    /// Removes a custom provider. True when there was one. Core providers cannot be removed.
    pub fn remove_provider(&mut self, name: &str) -> bool {
        let key = CacheKey::new(name);
        match self.custom_providers.iter().position(|(k, _)| *k == key) {
            Some(i) => {
                self.custom_providers.remove(i);
                true
            }
            None => false,
        }
    }

    /// The core provider a registered provider name builds.
    ///
    /// # Errors
    ///
    /// `Cache Provider [name] does not exist. Valid providers are: [..]` for an unknown name.
    pub fn provider_class(&self, name: &str) -> Result<String, String> {
        if let Some(core) = PROVIDERS.iter().find(|p| p.eq_ignore_ascii_case(name)) {
            return Ok((*core).to_string());
        }
        let key = CacheKey::new(name);
        match self.custom_providers.iter().find(|(k, _)| *k == key) {
            Some((_, core)) => Ok(core.clone()),
            None => Err(format!("Cache Provider [{name}] does not exist. Valid providers are: [{}]", self.registered_providers().join(", "))),
        }
    }

    /// Registers a cache that is already built, under its own name.
    ///
    /// # Errors
    ///
    /// `Cache [name] already exists.` when the name is taken.
    pub fn register_cache(&mut self, cache: CacheHandle<V>) -> Result<(), String> {
        let name = cache.locked().name().to_string();
        if self.has_cache(&name) {
            return Err(format!("Cache [{name}] already exists."));
        }
        self.caches.push((CacheKey::new(&name), cache));
        Ok(())
    }

    /// True when a cache with this name exists.
    pub fn has_cache(&self, name: &str) -> bool {
        self.find(name).is_some()
    }

    /// Names of every registered cache as they were created.
    pub fn registered_caches(&self) -> Vec<String> {
        self.caches.iter().map(|(k, _)| k.name().to_string()).collect()
    }

    /// Looks a cache up.
    ///
    /// # Errors
    ///
    /// `Cache [name] does not exist. Valid caches are: [..]` when there is none.
    pub fn get_cache(&self, name: &str) -> Result<CacheHandle<V>, String> {
        self.find(name).ok_or_else(|| format!("Cache [{name}] does not exist. Valid caches are: [{}]", self.registered_caches().join(", ")))
    }

    /// The `default` cache.
    pub fn default_cache(&self) -> CacheHandle<V> {
        self.find(DEFAULT_CACHE).expect("the default cache is always registered")
    }

    /// Creates a cache and registers it.
    ///
    /// `properties` hold the string form of each value, like BoxLang's coercion input.
    ///
    /// # Errors
    ///
    /// `Cache [name] already exists.`, `No cache provider with the name [x] is registered. Available providers are: [..]`, a
    /// config cast error, or the provider's creation error.
    pub fn create_cache(
        &mut self,
        name: &str,
        provider: &str,
        properties: &[(String, String)],
        now: DateTime<Utc>,
    ) -> Result<CacheHandle<V>, String> {
        if self.has_cache(name) {
            return Err(format!("Cache [{name}] already exists."));
        }
        if !self.has_provider(provider) {
            return Err(format!("No cache provider with the name [{provider}] is registered. Available providers are: [{}]", self.registered_providers().join(", ")));
        }
        let config = CacheConfig::process(properties).map_err(|e| e.0)?;
        let cache = BoxCacheProvider::new(name, config, self.free_memory_percent, now)?;
        let handle = Arc::new(Mutex::new(cache));
        self.caches.push((CacheKey::new(name), handle.clone()));
        Ok(handle)
    }

    /// Returns the cache when it exists, otherwise creates it.
    ///
    /// # Errors
    ///
    /// The errors of [`CacheService::create_cache`] other than `already exists`.
    pub fn create_cache_if_absent(
        &mut self,
        name: &str,
        provider: &str,
        properties: &[(String, String)],
        now: DateTime<Utc>,
    ) -> Result<CacheHandle<V>, String> {
        match self.find(name) {
            Some(existing) => Ok(existing),
            None => self.create_cache(name, provider, properties, now),
        }
    }

    /// Creates a `BoxCacheProvider` cache with the default properties.
    ///
    /// # Errors
    ///
    /// `Cache [name] already exists.` when the name is taken.
    pub fn create_default_cache(&mut self, name: &str, now: DateTime<Utc>) -> Result<CacheHandle<V>, String> {
        self.create_cache(name, PROVIDERS[0], &[], now)
    }

    /// Shuts a cache down and unregisters it. False when there was no such cache.
    pub fn shutdown_cache(&mut self, name: &str) -> bool {
        let key = CacheKey::new(name);
        match self.caches.iter().position(|(k, _)| *k == key) {
            Some(i) => {
                let (_, cache) = self.caches.remove(i);
                cache.locked().shutdown();
                true
            }
            None => false,
        }
    }

    /// Empties every cache. A failing cache does not stop the others, matching BoxLang, and the
    /// first failure is returned once all of them were tried.
    ///
    /// # Errors
    ///
    /// The first error a cache returned.
    pub fn clear_all_caches(&self) -> Result<(), String> {
        let mut first = Ok(());
        for (_, cache) in &self.caches {
            let result = cache.locked().clear_all(None).map(|_| ());
            first = first.and(result);
        }
        first
    }

    /// Reaps every cache and returns the first reap error, after all of them ran.
    ///
    /// # Errors
    ///
    /// The first error a cache's reap returned.
    pub fn reap_all_caches(&self, now: DateTime<Utc>) -> Result<(), String> {
        let mut first = Ok(());
        for (_, cache) in &self.caches {
            let result = cache.locked().reap(now);
            first = first.and(result);
        }
        first
    }

    /// Takes the events of every cache, with the cache they belong to, for caches that have any.
    pub fn take_events(&self) -> Vec<(CacheHandle<V>, Vec<CacheEvent<V>>)> {
        self.caches
            .iter()
            .filter_map(|(_, cache)| {
                let events = cache.locked().take_events();
                (!events.is_empty()).then(|| (cache.clone(), events))
            })
            .collect()
    }

    /// Reaps every cache that is due. Errors are not reported, as a timer thread would only log them.
    pub fn reap_due_caches(&self, now: DateTime<Utc>) {
        for (_, cache) in &self.caches {
            let _ = cache.locked().reap_if_due(now);
        }
    }

    /// Shuts every cache down and unregisters them all, `default` included.
    pub fn remove_all_caches(&mut self) {
        for (_, cache) in self.caches.drain(..) {
            cache.locked().shutdown();
        }
    }

    /// Finds a cache by name ignoring case.
    fn find(&self, name: &str) -> Option<CacheHandle<V>> {
        let key = CacheKey::new(name);
        self.caches.iter().find(|(k, _)| *k == key).map(|(_, c)| c.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t() -> DateTime<Utc> {
        Utc.timestamp_opt(1_000_000, 0).unwrap()
    }

    fn props(p: &[(&str, &str)]) -> Vec<(String, String)> {
        p.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// Oracle case 12 and 16.
    #[test]
    fn registry_matches_oracle() {
        let mut svc = CacheService::<i32>::new(None, t());
        let mut names = svc.registered_caches();
        names.sort();
        assert_eq!(names, ["bxCodeSnippets", "bxHttpClients", "bxRegex", "bxSessions", "default"]);
        assert!(svc.has_cache("DEFAULT") && !svc.has_cache("svc_missing"));
        assert_eq!(svc.default_cache().locked().name(), "default");
        assert_eq!(svc.registered_providers(), ["BoxCacheProvider"]);
        assert!(svc.has_provider("boxcacheprovider") && !svc.has_provider("Nope"));

        let one = svc.create_cache("svc_one", "BoxCacheProvider", &props(&[("maxObjects", "11")]), t()).unwrap();
        assert_eq!(one.locked().config().int("maxObjects"), Some(11));
        assert_eq!(
            svc.create_cache("svc_one", "BoxCacheProvider", &props(&[("maxObjects", "12")]), t()).err().unwrap(),
            "Cache [svc_one] already exists."
        );
        let again = svc.create_cache_if_absent("svc_one", "BoxCacheProvider", &props(&[("maxObjects", "13")]), t()).unwrap();
        assert_eq!(again.locked().config().int("maxObjects"), Some(11));
        assert_eq!(svc.create_default_cache("svc_three", t()).unwrap().locked().config().int("maxObjects"), Some(1000));
        assert_eq!(
            svc.create_cache("svc_bad", "NoSuchProvider", &[], t()).err().unwrap(),
            "No cache provider with the name [NoSuchProvider] is registered. Available providers are: [BoxCacheProvider]"
        );
        assert_eq!(
            svc.get_cache("svc_never").err().unwrap(),
            "Cache [svc_never] does not exist. Valid caches are: [default, bxSessions, bxHttpClients, bxCodeSnippets, bxRegex, svc_one, svc_three]"
        );
    }

    #[test]
    fn shutdown_clear_and_remove() {
        let mut svc = CacheService::<i32>::new(None, t());
        let c = svc.create_default_cache("two", t()).unwrap();
        c.locked().set("k", 1, 0, None, None, t()).unwrap();
        svc.clear_all_caches().unwrap();
        assert_eq!(c.locked().size(None), 0);
        assert!(svc.shutdown_cache("TWO"));
        assert!(!svc.has_cache("two") && !svc.shutdown_cache("two"));
        assert!(!c.locked().is_enabled());
        svc.remove_all_caches();
        assert!(svc.registered_caches().is_empty());
    }

    /// Oracle case 27: the provider registry. A custom provider is an alias of a core one here,
    /// because MatchBox has no JVM classes, and only custom providers can be removed.
    #[test]
    fn provider_registry_matches_oracle() {
        let mut svc: CacheService<i32> = CacheService::new(None, t());
        assert_eq!(svc.register_provider("BoxCacheProvider", "BoxCacheProvider").unwrap_err(), "Custom Provider [BoxCacheProvider] already exists.");
        assert!(svc.register_provider("Mine", "NoSuchClass").unwrap_err().contains("is not a core provider"));
        svc.register_provider("Mine", "boxcacheprovider").unwrap();
        assert_eq!(svc.register_provider("MINE", "BoxCacheProvider").unwrap_err(), "Custom Provider [MINE] already exists.");
        assert_eq!(svc.registered_providers(), ["BoxCacheProvider", "Mine"]);
        assert_eq!(svc.provider_class("mine").unwrap(), "BoxCacheProvider");
        assert!(svc.create_cache("viaMine", "mine", &[], t()).is_ok());
        assert!(!svc.remove_provider("BoxCacheProvider"), "a core provider cannot be removed");
        assert!(svc.remove_provider("MINE"));
        assert!(!svc.remove_provider("Mine"));
        assert_eq!(
            svc.provider_class("nope").unwrap_err(),
            "Cache Provider [nope] does not exist. Valid providers are: [BoxCacheProvider]"
        );
    }

    /// Oracle case 27: `registerCache` takes a built cache under its own name and refuses a taken name.
    #[test]
    fn register_cache_matches_oracle() {
        let mut svc: CacheService<i32> = CacheService::new(None, t());
        let cache = svc.create_cache("s27a", "BoxCacheProvider", &[], t()).unwrap();
        assert_eq!(svc.register_cache(cache.clone()).unwrap_err(), "Cache [s27a] already exists.");
        assert!(svc.shutdown_cache("s27a"));
        svc.register_cache(cache.clone()).unwrap();
        assert!(svc.has_cache("s27a"));
        assert!(svc.shutdown_cache("s27a"));
        cache.locked().set_name("s27b");
        svc.register_cache(cache).unwrap();
        assert!(svc.has_cache("s27b") && !svc.has_cache("s27a"));
    }
}
