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

/// The caches BoxLang registers at startup besides `default`, used for its own sessions, HTTP clients, code snippets and regexes.
const INTERNAL_CACHES: [&str; 4] = ["bxSessions", "bxHttpClients", "bxCodeSnippets", "bxRegex"];

/// The provider names `createCache` accepts, in the order `getRegisteredProviders` lists the first.
const PROVIDERS: [&str; 2] = ["BoxCacheProvider", "BoxCache"];

/// Providers and caches by name, both matched ignoring case.
pub struct CacheService<V> {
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
        let mut service = Self { caches: Vec::new(), free_memory_percent };
        for name in std::iter::once(DEFAULT_CACHE).chain(INTERNAL_CACHES) {
            service.create_default_cache(name, now).expect("default properties always build");
        }
        service
    }

    /// Names of the registered providers.
    pub fn registered_providers(&self) -> Vec<String> {
        vec![PROVIDERS[0].to_string()]
    }

    /// True when `name` is a provider `createCache` accepts.
    pub fn has_provider(&self, name: &str) -> bool {
        PROVIDERS.iter().any(|p| p.eq_ignore_ascii_case(name))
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
    /// `Cache [name] does not exist.` when there is none.
    pub fn get_cache(&self, name: &str) -> Result<CacheHandle<V>, String> {
        self.find(name).ok_or_else(|| format!("Cache [{name}] does not exist."))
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
    /// `Cache [name] already exists.`, `No cache provider with the name [x] is registered.`, a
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
            return Err(format!("No cache provider with the name [{provider}] is registered."));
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
            "No cache provider with the name [NoSuchProvider] is registered."
        );
        assert_eq!(svc.get_cache("svc_never").err().unwrap(), "Cache [svc_never] does not exist.");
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
}
