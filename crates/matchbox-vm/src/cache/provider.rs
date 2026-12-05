//! `BoxCacheProvider`: the cache BoxLang runs by default.

use super::config::CacheConfig;
use super::entry::CacheEntry;
use super::filter::KeyFilter;
use super::key::CacheKey;
use super::stats::CacheStats;
use super::store::{ObjectStore, build_store};
use chrono::{DateTime, Utc};

/// What a [`BoxCacheProvider::set`] did, so the caller can announce the right event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOutcome {
    /// The key was new.
    Inserted,
    /// An existing key was replaced.
    Updated,
}

/// A cache over an [`ObjectStore`] with timeouts, statistics and a reaper entry point.
///
/// Every method that reads the clock takes `now`, so the same code serves tests and the real
/// clock. Events, locking and the reaper schedule belong to the layers above.
pub struct BoxCacheProvider<V> {
    /// Cache name, as registered.
    name: String,
    /// Processed properties.
    config: CacheConfig,
    /// Where the entries live.
    store: Box<dyn ObjectStore<V>>,
    /// Hit, miss, eviction and reap counters.
    stats: CacheStats,
    /// False after [`BoxCacheProvider::shutdown`].
    enabled: bool,
    /// Seconds an entry lives when `set` gets no timeout.
    default_timeout: i64,
    /// Seconds of idleness an entry survives when `set` gets no last access timeout.
    default_last_access_timeout: i64,
    /// Entry count at which a reap starts evicting.
    max_objects: i64,
    /// Percentage of free memory, when the platform can report it.
    free_memory_percent: Option<fn() -> i64>,
}

impl<V: Clone + 'static> BoxCacheProvider<V> {
    /// Creates a provider from processed properties.
    ///
    /// `free_memory_percent` reports the free memory as a whole percentage, `None` when the
    /// platform cannot tell. It is only read when `freeMemoryPercentageThreshold` is not 0.
    ///
    /// # Errors
    ///
    /// Fails like BoxLang's store initialization: an unknown store, an invalid `evictionPolicy`,
    /// a negative `evictCount`, or a negative `maxObjects` (BoxLang gives an empty message there).
    pub fn new(
        name: impl Into<String>,
        config: CacheConfig,
        free_memory_percent: Option<fn() -> i64>,
        now: DateTime<Utc>,
    ) -> Result<Self, String> {
        let store_name = config.str("objectStore").unwrap_or("ConcurrentStore").to_string();
        let store = build_store(&store_name, &config)?;
        let max_objects = i64::from(config.int("maxObjects").unwrap_or(1000));
        if max_objects < 0 {
            return Err(String::new());
        }
        Ok(Self {
            name: name.into(),
            default_timeout: i64::from(config.int("defaultTimeout").unwrap_or(3600)),
            default_last_access_timeout: i64::from(config.int("defaultLastAccessTimeout").unwrap_or(1800)),
            max_objects,
            config,
            store,
            stats: CacheStats::new(now),
            enabled: true,
            free_memory_percent,
        })
    }

    /// The cache name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The processed properties.
    pub fn config(&self) -> &CacheConfig {
        &self.config
    }

    /// True until [`BoxCacheProvider::shutdown`].
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// The BoxLang class name of the store.
    pub fn store_name(&self) -> &'static str {
        self.store.name()
    }

    /// The counters.
    pub fn stats(&self) -> &CacheStats {
        &self.stats
    }

    /// Entries held right now, expired ones included. This is the stats `objectCount`.
    pub fn object_count(&self) -> usize {
        self.store.size()
    }

    /// Entries held right now that are already expired. This is the stats `expiredCount`.
    pub fn expired_count(&self, now: DateTime<Utc>) -> usize {
        self.store.entries().iter().filter(|e| e.is_expired(now)).count()
    }

    /// Zeroes the counters.
    pub fn clear_stats(&mut self, now: DateTime<Utc>) {
        self.stats.reset(now);
    }

    /// Stops the cache and empties it.
    pub fn shutdown(&mut self) {
        self.enabled = false;
        self.store.shutdown();
    }

    /// Reads a value, counting a hit or a miss. An expired entry is removed and counts as a miss.
    pub fn get(&mut self, key: &str, now: DateTime<Utc>) -> Option<V> {
        let k = CacheKey::new(key);
        match self.store.get_quiet(&k) {
            None => {
                self.stats.misses += 1;
                None
            }
            Some(entry) if entry.is_expired(now) => {
                self.clear(key);
                self.stats.misses += 1;
                None
            }
            Some(_) => {
                self.stats.hits += 1;
                self.store.get(&k, now).map(|e| e.value.clone())
            }
        }
    }

    /// Reads a value without counting anything. An expired entry is still returned.
    pub fn get_quiet(&self, key: &str) -> Option<V> {
        self.store.get_quiet(&CacheKey::new(key)).map(|e| e.value.clone())
    }

    /// Reads several keys, in order.
    pub fn get_many(&mut self, keys: &[&str], now: DateTime<Utc>) -> Vec<(String, Option<V>)> {
        keys.iter().map(|k| (k.to_string(), self.get(k, now))).collect()
    }

    /// Reads every key a filter matches, counting each read.
    pub fn get_filtered(&mut self, filter: &KeyFilter, now: DateTime<Utc>) -> Vec<(String, Option<V>)> {
        let keys = self.get_keys(Some(filter));
        keys.into_iter().map(|k| { let v = self.get(&k, now); (k, v) }).collect()
    }

    /// True when a live entry exists, without counting.
    pub fn lookup_quiet(&self, key: &str, now: DateTime<Utc>) -> bool {
        self.store.get_quiet(&CacheKey::new(key)).is_some_and(|e| !e.is_expired(now))
    }

    /// True when a live entry exists, counting a hit or a miss.
    pub fn lookup(&mut self, key: &str, now: DateTime<Utc>) -> bool {
        let found = self.lookup_quiet(key, now);
        if found {
            self.stats.hits += 1;
        } else {
            self.stats.misses += 1;
        }
        found
    }

    /// Stores a value. `None` timeouts use the cache defaults and 0 makes the entry eternal.
    ///
    /// # Errors
    ///
    /// `Timeout cannot be negative` or `Last access timeout cannot be negative`.
    pub fn set(
        &mut self,
        key: &str,
        value: V,
        metadata: V,
        timeout: Option<i64>,
        last_access_timeout: Option<i64>,
        now: DateTime<Utc>,
    ) -> Result<SetOutcome, String> {
        let existed = self.store.get_quiet(&CacheKey::new(key)).is_some();
        let entry = CacheEntry::new(
            &self.name,
            key,
            value,
            metadata,
            timeout.unwrap_or(self.default_timeout),
            last_access_timeout.unwrap_or(self.default_last_access_timeout),
            now,
        )?;
        self.store.set(CacheKey::new(key), entry);
        Ok(if existed { SetOutcome::Updated } else { SetOutcome::Inserted })
    }

    /// Returns the cached value or builds it with `supplier` and stores it.
    ///
    /// Like BoxLang the key is read twice on a miss, so a miss is counted twice. A supplier error
    /// stores nothing and is returned as is.
    ///
    /// # Errors
    ///
    /// The supplier's error, or the negative timeout errors of [`BoxCacheProvider::set`], which are
    /// converted with `From<String>`.
    pub fn get_or_set<E: From<String>>(
        &mut self,
        key: &str,
        supplier: impl FnOnce() -> Result<V, E>,
        metadata: V,
        timeout: Option<i64>,
        last_access_timeout: Option<i64>,
        now: DateTime<Utc>,
    ) -> Result<V, E> {
        if let Some(found) = self.get(key, now) {
            return Ok(found);
        }
        if let Some(found) = self.get(key, now) {
            return Ok(found);
        }
        let value = supplier()?;
        self.set(key, value.clone(), metadata, timeout, last_access_timeout, now)?;
        Ok(value)
    }

    /// Removes a key without any other bookkeeping.
    pub fn clear_quiet(&mut self, key: &str) -> bool {
        self.store.clear(&CacheKey::new(key))
    }

    /// Removes a key, true when it was present.
    pub fn clear(&mut self, key: &str) -> bool {
        self.clear_quiet(key)
    }

    /// Removes every key, or the keys a filter matches.
    pub fn clear_all(&mut self, filter: Option<&KeyFilter>) -> bool {
        self.store.clear_all(filter)
    }

    /// Keys as first stored, in no particular order.
    pub fn get_keys(&self, filter: Option<&KeyFilter>) -> Vec<String> {
        self.store.keys(filter).iter().map(|k| k.name().to_string()).collect()
    }

    /// Number of entries, or of the entries a filter matches.
    pub fn size(&self, filter: Option<&KeyFilter>) -> usize {
        match filter {
            None => self.store.size(),
            Some(f) => self.store.keys(Some(f)).len(),
        }
    }

    /// The entry behind a key for `getCachedObjectMetadata`. An expired entry is removed and gives `None`.
    pub fn cached_object_metadata(&mut self, key: &str, now: DateTime<Utc>) -> Option<CacheEntry<V>> {
        let entry = self.store.get_quiet(&CacheKey::new(key))?;
        if entry.is_expired(now) {
            self.clear(key);
            return None;
        }
        Some(entry.clone())
    }

    /// Metadata of up to `limit` keys, as `getStoreMetadataReport` builds it.
    pub fn store_metadata_report(&mut self, limit: usize, now: DateTime<Utc>) -> Vec<(String, Option<CacheEntry<V>>)> {
        let keys: Vec<String> = self.get_keys(None).into_iter().take(limit).collect();
        keys.into_iter().map(|k| { let m = self.cached_object_metadata(&k, now); (k, m) }).collect()
    }

    /// Removes expired entries, counts the reap, then evicts when the cache is full.
    ///
    /// `useLastAccessTimeouts` only matters here: it decides whether idle entries are removed by
    /// the reaper. Reads always honor an entry's last access timeout.
    pub fn reap(&mut self, now: DateTime<Utc>) {
        let use_idle = self.config.bool("useLastAccessTimeouts").unwrap_or(true);
        let expired: Vec<String> = self
            .store
            .entries()
            .iter()
            .filter(|e| !e.is_eternal())
            .filter(|e| {
                e.created + chrono::Duration::seconds(e.timeout) < now
                    || (use_idle
                        && e.last_access_timeout > 0
                        && e.last_accessed + chrono::Duration::seconds(e.last_access_timeout) < now)
            })
            .map(|e| e.key.clone())
            .collect();
        for key in expired {
            self.clear(&key);
        }
        self.stats.reap_count += 1;
        self.stats.last_reap = now;
        if self.memory_threshold_hit() || self.store.size() as i64 >= self.max_objects {
            self.stats.eviction_count += self.store.evict() as u64;
        }
    }

    /// BoxLang's memory check: with a threshold set, evict when it is below the free memory percentage.
    fn memory_threshold_hit(&self) -> bool {
        let threshold = i64::from(self.config.int("freeMemoryPercentageThreshold").unwrap_or(0));
        threshold != 0 && self.free_memory_percent.is_some_and(|free| threshold < free())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(s: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_000_000 + s, 0).unwrap()
    }

    /// A provider over `i32` values, props given as strings like BoxLang's `createCache`.
    fn provider(props: &[(&str, &str)]) -> BoxCacheProvider<i32> {
        let props: Vec<(String, String)> = props.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        BoxCacheProvider::new("c", CacheConfig::process(&props).unwrap(), None, t(0)).unwrap()
    }

    fn set(p: &mut BoxCacheProvider<i32>, key: &str, v: i32, at: i64) {
        p.set(key, v, 0, None, None, t(at)).unwrap();
    }

    fn keys(p: &BoxCacheProvider<i32>) -> Vec<String> {
        let mut k = p.get_keys(None);
        k.sort();
        k
    }

    /// Oracle case 03: three hits and a miss give 75, then two more misses give 50.
    #[test]
    fn stats_match_oracle() {
        let mut p = provider(&[]);
        for k in ["a", "b", "c"] {
            set(&mut p, k, 1, 0);
        }
        for k in ["a", "a", "b", "x"] {
            p.get(k, t(1));
        }
        assert_eq!((p.stats().hits, p.stats().misses, p.stats().hit_rate(), p.object_count()), (3, 1, 75, 3));
        p.get("x", t(1));
        p.get("y", t(1));
        assert_eq!(p.stats().hit_rate(), 50);
        p.get_quiet("a");
        p.get_quiet("zzz");
        assert_eq!((p.stats().hits, p.stats().misses), (3, 3));
        p.clear_stats(t(2));
        assert_eq!((p.stats().hits, p.stats().misses), (0, 0));
    }

    /// Oracle case 04: timeouts, idle timeouts, eternal entries and reaping.
    #[test]
    fn timeouts_match_oracle() {
        let mut p = provider(&[]);
        p.set("short", 1, 0, Some(1), None, t(0)).unwrap();
        p.set("eternal", 1, 0, Some(0), None, t(0)).unwrap();
        p.set("idle", 1, 0, Some(100), Some(1), t(0)).unwrap();
        p.set("busy", 1, 0, Some(100), Some(2), t(0)).unwrap();
        assert!(p.get("short", t(0)).is_some());
        p.get("busy", t(1));
        assert!(p.get("short", t(3)).is_none());
        assert!(!p.lookup("short", t(3)));
        assert!(p.get("idle", t(3)).is_none());
        assert!(p.get("busy", t(3)).is_some());
        assert!(p.get("eternal", t(3)).is_some());
        assert_eq!(keys(&p), ["busy", "eternal"]);
        assert_eq!(p.stats().misses, 3);
        p.reap(t(3));
        assert_eq!((p.object_count(), p.stats().reap_count), (2, 1));
    }

    #[test]
    fn set_errors_and_defaults() {
        let mut p = provider(&[]);
        set(&mut p, "one", 1, 0);
        let e = p.cached_object_metadata("one", t(0)).unwrap();
        assert_eq!((e.timeout, e.last_access_timeout), (3600, 1800));
        assert_eq!(p.set("neg", 1, 0, Some(-5), None, t(0)), Err("Timeout cannot be negative".to_string()));
        assert_eq!(p.set("neg", 1, 0, None, Some(-1), t(0)), Err("Last access timeout cannot be negative".to_string()));
        assert_eq!(p.set("one", 2, 0, None, None, t(0)), Ok(SetOutcome::Updated));
        assert_eq!(p.set("two", 2, 0, None, None, t(0)), Ok(SetOutcome::Inserted));
    }

    /// Oracle case 08: the supplier runs once, a failing supplier stores nothing, hits are counted.
    #[test]
    fn get_or_set_matches_oracle() {
        let mut p = provider(&[]);
        let mut calls = 0;
        let mut make = |v: i32| { calls += 1; Ok::<i32, String>(v) };
        assert_eq!(p.get_or_set("k", || make(7), 0, None, None, t(0)), Ok(7));
        assert_eq!(p.get_or_set("k", || make(8), 0, None, None, t(0)), Ok(7));
        assert_eq!(calls, 1);
        assert_eq!(p.cached_object_metadata("k", t(0)).unwrap().hits, 1);
        assert_eq!(p.get_or_set("boom", || Err("supplier failed".to_string()), 0, None, None, t(0)), Err("supplier failed".to_string()));
        assert!(!p.lookup("boom", t(0)));
        // a miss reads the key twice
        assert_eq!(p.stats().misses, 2 + 2 + 1);
    }

    /// Oracle case 10 limits: eviction only happens in reap and only at size >= maxObjects.
    #[test]
    fn reap_evicts_at_max_objects() {
        let mut p = provider(&[("maxObjects", "3"), ("evictionPolicy", "FIFO")]);
        set(&mut p, "a", 1, 0);
        set(&mut p, "b", 1, 1);
        p.reap(t(2));
        assert_eq!(keys(&p), ["a", "b"]);
        set(&mut p, "c", 1, 2);
        set(&mut p, "d", 1, 3);
        assert_eq!(p.size(None), 4);
        p.reap(t(4));
        assert_eq!(keys(&p), ["b", "c", "d"]);
        assert_eq!(p.stats().eviction_count, 1);
    }

    #[test]
    fn reap_idle_entries_depend_on_use_last_access_timeouts() {
        for (flag, left) in [("true", 0), ("false", 1)] {
            let mut p = provider(&[("useLastAccessTimeouts", flag)]);
            p.set("idle", 1, 0, Some(100), Some(1), t(0)).unwrap();
            p.reap(t(5));
            assert_eq!(p.object_count(), left, "useLastAccessTimeouts={flag}");
        }
    }

    #[test]
    fn memory_threshold_triggers_eviction() {
        let props: Vec<(String, String)> = vec![("freeMemoryPercentageThreshold".into(), "10".into())];
        let mut p = BoxCacheProvider::<i32>::new("c", CacheConfig::process(&props).unwrap(), Some(|| 100), t(0)).unwrap();
        set(&mut p, "a", 1, 0);
        p.reap(t(1));
        assert_eq!(p.object_count(), 0);
    }

    #[test]
    fn reset_timeout_on_access_restarts_the_lifetime() {
        let mut p = provider(&[("resetTimeoutOnAccess", "true")]);
        p.set("k", 1, 0, Some(10), None, t(0)).unwrap();
        assert!(p.get("k", t(8)).is_some());
        assert!(p.get("k", t(16)).is_some());
        assert!(p.get("k", t(40)).is_none());
    }

    #[test]
    fn creation_errors() {
        let build = |props: &[(&str, &str)]| {
            let props: Vec<(String, String)> = props.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            BoxCacheProvider::<i32>::new("c", CacheConfig::process(&props).unwrap(), None, t(0)).map(|_| ())
        };
        assert_eq!(build(&[("objectStore", "Nope")]), Err("Unable to load the custom object store: Nope".to_string()));
        assert_eq!(build(&[("maxObjects", "-3")]), Err(String::new()));
        assert!(build(&[("objectStore", "concurrentsoftreferencestore")]).is_ok());
        assert!(build(&[("objectStore", "BlackHoleStore")]).is_ok());
    }

    #[test]
    fn shutdown_disables_and_empties() {
        let mut p = provider(&[]);
        set(&mut p, "a", 1, 0);
        p.shutdown();
        assert!(!p.is_enabled());
        assert_eq!(p.object_count(), 0);
    }
}
