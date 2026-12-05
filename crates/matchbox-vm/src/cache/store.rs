//! Object stores: where a cache keeps its entries.

use super::config::CacheConfig;
use super::entry::CacheEntry;
use super::filter::KeyFilter;
use super::key::CacheKey;
use super::policy::EvictionPolicy;
use chrono::{DateTime, Utc};
use std::collections::HashMap;

/// Storage behind a cache provider. Time is passed in so behavior is deterministic in tests.
pub trait ObjectStore<V> {
    /// The BoxLang class name of the store, such as `ConcurrentStore`.
    fn name(&self) -> &'static str;
    /// Reads an entry and counts the access: hit counter, last access, and the created time when `resetTimeoutOnAccess` is on.
    fn get(&mut self, key: &CacheKey, now: DateTime<Utc>) -> Option<&CacheEntry<V>>;
    /// Reads an entry without touching it.
    fn get_quiet(&self, key: &CacheKey) -> Option<&CacheEntry<V>>;
    /// Stores an entry. An existing key keeps its first spelling in [`ObjectStore::keys`].
    fn set(&mut self, key: CacheKey, entry: CacheEntry<V>);
    /// Removes a key, true when it was present.
    fn clear(&mut self, key: &CacheKey) -> bool;
    /// Removes every key, or every key matching the filter. True when anything was removed with a filter.
    fn clear_all(&mut self, filter: Option<&KeyFilter>) -> bool;
    /// Keys as first stored, in no particular order.
    fn keys(&self, filter: Option<&KeyFilter>) -> Vec<CacheKey>;
    /// True when the key is present, expired or not.
    fn lookup(&self, key: &CacheKey) -> bool;
    /// Number of stored entries, expired ones included.
    fn size(&self) -> usize;
    /// Every entry, for reapers and reports.
    fn entries(&self) -> Vec<&CacheEntry<V>>;
    /// Removes up to `evictCount` non-eternal entries in policy order and returns how many were removed.
    ///
    /// # Errors
    ///
    /// Fails when `evictionPolicy` is not a valid policy or `evictCount` is negative. BoxLang only
    /// notices both here, not when the cache is created.
    fn evict(&mut self) -> Result<usize, String>;
    /// Releases resources, clearing the store.
    fn shutdown(&mut self);
}

/// The settings a store reads from the cache config.
#[derive(Debug, Clone)]
pub struct StoreSettings {
    /// Entries removed per eviction, 0 disables eviction. A negative count fails at eviction time.
    pub evict_count: i32,
    /// Which entries go first, or why the configured name is invalid. It fails at eviction time.
    pub policy: Result<EvictionPolicy, String>,
    /// Whether a read restarts the entry's lifetime.
    pub reset_timeout_on_access: bool,
}

impl StoreSettings {
    /// Reads the settings from a processed config. Invalid values are kept and fail at eviction.
    pub fn from_config(config: &CacheConfig) -> Self {
        Self {
            evict_count: config.int("evictCount").unwrap_or(1),
            policy: EvictionPolicy::parse(config.str("evictionPolicy").unwrap_or("LRU")),
            reset_timeout_on_access: config.bool("resetTimeoutOnAccess").unwrap_or(false),
        }
    }
}

/// The in-memory store, BoxLang's `ConcurrentStore`. Callers provide any locking.
#[derive(Debug)]
pub struct ConcurrentStore<V> {
    /// Entries by case-insensitive key.
    pool: HashMap<CacheKey, CacheEntry<V>>,
    /// Eviction and read behavior.
    settings: StoreSettings,
}

impl<V> ConcurrentStore<V> {
    /// Creates an empty store.
    pub fn new(settings: StoreSettings) -> Self {
        Self { pool: HashMap::new(), settings }
    }
}

impl<V> ObjectStore<V> for ConcurrentStore<V> {
    fn name(&self) -> &'static str {
        "ConcurrentStore"
    }

    fn get(&mut self, key: &CacheKey, now: DateTime<Utc>) -> Option<&CacheEntry<V>> {
        let reset = self.settings.reset_timeout_on_access;
        let entry = self.pool.get_mut(key)?;
        entry.touch(now);
        if reset {
            entry.reset_created(now);
        }
        Some(entry)
    }

    fn get_quiet(&self, key: &CacheKey) -> Option<&CacheEntry<V>> {
        self.pool.get(key)
    }

    fn set(&mut self, key: CacheKey, entry: CacheEntry<V>) {
        // HashMap::insert keeps the first key spelling when the key already exists.
        self.pool.insert(key, entry);
    }

    fn clear(&mut self, key: &CacheKey) -> bool {
        self.pool.remove(key).is_some()
    }

    fn clear_all(&mut self, filter: Option<&KeyFilter>) -> bool {
        match filter {
            None => {
                self.pool.clear();
                true
            }
            Some(f) => {
                let before = self.pool.len();
                self.pool.retain(|k, _| !f.test(k));
                self.pool.len() != before
            }
        }
    }

    fn keys(&self, filter: Option<&KeyFilter>) -> Vec<CacheKey> {
        self.pool.keys().filter(|k| filter.is_none_or(|f| f.test(k))).cloned().collect()
    }

    fn lookup(&self, key: &CacheKey) -> bool {
        self.pool.contains_key(key)
    }

    fn size(&self) -> usize {
        self.pool.len()
    }

    fn entries(&self) -> Vec<&CacheEntry<V>> {
        self.pool.values().collect()
    }

    fn evict(&mut self) -> Result<usize, String> {
        if self.settings.evict_count == 0 {
            return Ok(0);
        }
        let policy = self.settings.policy.clone()?;
        let count = usize::try_from(self.settings.evict_count).map_err(|_| self.settings.evict_count.to_string())?;
        let mut candidates: Vec<&CacheEntry<V>> = self.pool.values().filter(|e| !e.is_eternal()).collect();
        policy.order(&mut candidates);
        let victims: Vec<CacheKey> = candidates.iter().take(count).map(|e| CacheKey::new(e.key.clone())).collect();
        for key in &victims {
            self.pool.remove(key);
        }
        Ok(victims.len())
    }

    fn shutdown(&mut self) {
        self.pool.clear();
    }
}

/// A store that keeps nothing, BoxLang's `BlackHoleStore`.
#[derive(Debug, Default)]
pub struct BlackHoleStore;

impl<V> ObjectStore<V> for BlackHoleStore {
    fn name(&self) -> &'static str {
        "BlackHoleStore"
    }
    fn get(&mut self, _: &CacheKey, _: DateTime<Utc>) -> Option<&CacheEntry<V>> {
        None
    }
    fn get_quiet(&self, _: &CacheKey) -> Option<&CacheEntry<V>> {
        None
    }
    fn set(&mut self, _: CacheKey, _: CacheEntry<V>) {}
    fn clear(&mut self, _: &CacheKey) -> bool {
        true
    }
    fn clear_all(&mut self, filter: Option<&KeyFilter>) -> bool {
        filter.is_none()
    }
    fn keys(&self, _: Option<&KeyFilter>) -> Vec<CacheKey> {
        Vec::new()
    }
    fn lookup(&self, _: &CacheKey) -> bool {
        false
    }
    fn size(&self) -> usize {
        0
    }
    fn entries(&self) -> Vec<&CacheEntry<V>> {
        Vec::new()
    }
    fn evict(&mut self) -> Result<usize, String> {
        Ok(0)
    }
    fn shutdown(&mut self) {}
}

/// Any of the stores a cache can use. An enum, not a trait object, so a cache over values that can
/// cross threads can itself be shared between threads.
#[derive(Debug)]
pub enum AnyStore<V> {
    /// In-memory, [`ConcurrentStore`].
    Concurrent(ConcurrentStore<V>),
    /// Keeps nothing, [`BlackHoleStore`].
    BlackHole(BlackHoleStore),
}

/// Calls the same method on whichever store the enum holds.
macro_rules! on_store {
    ($self:ident, $s:ident => $call:expr) => {
        match $self {
            AnyStore::Concurrent($s) => $call,
            AnyStore::BlackHole($s) => $call,
        }
    };
}

impl<V> ObjectStore<V> for AnyStore<V> {
    fn name(&self) -> &'static str {
        on_store!(self, s => ObjectStore::<V>::name(s))
    }
    fn get(&mut self, key: &CacheKey, now: DateTime<Utc>) -> Option<&CacheEntry<V>> {
        on_store!(self, s => s.get(key, now))
    }
    fn get_quiet(&self, key: &CacheKey) -> Option<&CacheEntry<V>> {
        on_store!(self, s => s.get_quiet(key))
    }
    fn set(&mut self, key: CacheKey, entry: CacheEntry<V>) {
        on_store!(self, s => s.set(key, entry))
    }
    fn clear(&mut self, key: &CacheKey) -> bool {
        on_store!(self, s => ObjectStore::<V>::clear(s, key))
    }
    fn clear_all(&mut self, filter: Option<&KeyFilter>) -> bool {
        on_store!(self, s => ObjectStore::<V>::clear_all(s, filter))
    }
    fn keys(&self, filter: Option<&KeyFilter>) -> Vec<CacheKey> {
        on_store!(self, s => ObjectStore::<V>::keys(s, filter))
    }
    fn lookup(&self, key: &CacheKey) -> bool {
        on_store!(self, s => ObjectStore::<V>::lookup(s, key))
    }
    fn size(&self) -> usize {
        on_store!(self, s => ObjectStore::<V>::size(s))
    }
    fn entries(&self) -> Vec<&CacheEntry<V>> {
        on_store!(self, s => s.entries())
    }
    fn evict(&mut self) -> Result<usize, String> {
        on_store!(self, s => ObjectStore::<V>::evict(s))
    }
    fn shutdown(&mut self) {
        on_store!(self, s => ObjectStore::<V>::shutdown(s))
    }
}

/// Builds the store named by the `objectStore` property, matching names ignoring case.
///
/// `ConcurrentSoftReferenceStore` is accepted and behaves as [`ConcurrentStore`]: MatchBox has no
/// soft references, so it never drops entries under memory pressure.
///
/// # Errors
///
/// Returns BoxLang's `Unable to load the custom object store: <name>` for names it does not know,
/// which includes `FileSystemStore` and `JDBCStore` until they exist.
pub fn build_store<V>(name: &str, config: &CacheConfig) -> Result<AnyStore<V>, String> {
    match name.to_ascii_lowercase().as_str() {
        "concurrentstore" | "concurrentsoftreferencestore" => {
            Ok(AnyStore::Concurrent(ConcurrentStore::new(StoreSettings::from_config(config))))
        }
        "blackholestore" => Ok(AnyStore::BlackHole(BlackHoleStore)),
        _ => Err(format!("Unable to load the custom object store: {name}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(s: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_000_000 + s, 0).unwrap()
    }

    fn settings(policy: EvictionPolicy, evict_count: i32) -> StoreSettings {
        StoreSettings { evict_count, policy: Ok(policy), reset_timeout_on_access: false }
    }

    fn put(store: &mut ConcurrentStore<i32>, key: &str, at: i64, timeout: i64) {
        store.set(CacheKey::new(key), CacheEntry::new("c", key, 0, 0, timeout, 0, t(at)).unwrap());
    }

    fn names(store: &ConcurrentStore<i32>) -> Vec<String> {
        let mut k: Vec<String> = store.keys(None).iter().map(|k| k.name().to_string()).collect();
        k.sort();
        k
    }

    /// The scenario from oracle case 10: a, b, c created in order, a read twice, b once, then d added and read three times.
    fn scenario(policy: EvictionPolicy) -> ConcurrentStore<i32> {
        let mut s = ConcurrentStore::new(settings(policy, 1));
        for (i, k) in ["a", "b", "c"].iter().enumerate() {
            put(&mut s, k, i as i64 * 10, 3600);
        }
        let (a, b, d) = (CacheKey::new("a"), CacheKey::new("b"), CacheKey::new("d"));
        s.get(&a, t(30));
        s.get(&a, t(31));
        s.get(&b, t(40));
        put(&mut s, "d", 50, 3600);
        for n in 0..3 {
            s.get(&d, t(60 + n));
        }
        s
    }

    /// Survivors after one eviction, from `expected/10_eviction_policies.out`.
    #[test]
    fn eviction_order_matches_oracle() {
        for (policy, left) in [
            (EvictionPolicy::Lru, "abd"),
            (EvictionPolicy::Lfu, "abd"),
            (EvictionPolicy::Fifo, "bcd"),
            (EvictionPolicy::Lifo, "abc"),
            (EvictionPolicy::Mru, "abc"),
            (EvictionPolicy::Mfu, "abc"),
        ] {
            let mut s = scenario(policy);
            assert_eq!(s.evict().unwrap(), 1);
            assert_eq!(names(&s).concat(), left, "{policy:?}");
        }
    }

    #[test]
    fn evict_count_eternal_and_zero() {
        let mut s = ConcurrentStore::new(settings(EvictionPolicy::Fifo, 2));
        for (i, k) in ["a", "b", "c", "d", "e"].iter().enumerate() {
            put(&mut s, k, i as i64, 3600);
        }
        assert_eq!(s.evict().unwrap(), 2);
        assert_eq!(names(&s), ["c", "d", "e"]);

        let mut s = ConcurrentStore::new(settings(EvictionPolicy::Fifo, 2));
        put(&mut s, "keep1", 0, 0);
        put(&mut s, "keep2", 1, 0);
        put(&mut s, "gone", 2, 3600);
        assert_eq!(s.evict().unwrap(), 1);
        assert_eq!(names(&s), ["keep1", "keep2"]);

        let mut s = ConcurrentStore::new(settings(EvictionPolicy::Fifo, 0));
        put(&mut s, "a", 0, 3600);
        assert_eq!(s.evict().unwrap(), 0);
        assert_eq!(s.size(), 1);
    }

    #[test]
    fn random_evicts_the_requested_count() {
        let mut s = ConcurrentStore::new(settings(EvictionPolicy::Random, 1));
        for k in ["a", "b", "c", "d", "e", "f"] {
            put(&mut s, k, 0, 3600);
        }
        assert_eq!(s.evict().unwrap(), 1);
        assert_eq!(s.size(), 5);
    }

    #[test]
    fn keys_are_case_insensitive_and_keep_first_spelling() {
        let mut s = ConcurrentStore::new(settings(EvictionPolicy::Lru, 1));
        put(&mut s, "alpha", 0, 3600);
        put(&mut s, "ALPHA", 1, 3600);
        assert_eq!(names(&s), ["alpha"]);
        assert_eq!(s.get_quiet(&CacheKey::new("Alpha")).unwrap().key, "ALPHA");
    }

    #[test]
    fn get_counts_and_quiet_does_not() {
        let mut s = ConcurrentStore::new(StoreSettings { evict_count: 1, policy: Ok(EvictionPolicy::Lru), reset_timeout_on_access: true });
        put(&mut s, "k", 0, 3600);
        let k = CacheKey::new("k");
        assert_eq!(s.get_quiet(&k).unwrap().hits, 0);
        let e = s.get(&k, t(100)).unwrap();
        assert_eq!((e.hits, e.last_accessed, e.created), (1, t(100), t(100)));
    }

    #[test]
    fn clear_and_filters() {
        let mut s = ConcurrentStore::new(settings(EvictionPolicy::Lru, 1));
        for k in ["user_1", "user_2", "order_1"] {
            put(&mut s, k, 0, 3600);
        }
        let f = KeyFilter::wildcard("user_*", true).unwrap();
        assert_eq!(s.keys(Some(&f)).len(), 2);
        assert!(s.clear_all(Some(&f)));
        assert!(!s.clear_all(Some(&f)));
        assert!(s.clear(&CacheKey::new("ORDER_1")));
        assert!(!s.clear(&CacheKey::new("order_1")));
        assert_eq!(s.size(), 0);
    }

    #[test]
    fn black_hole_keeps_nothing() {
        let mut s = BlackHoleStore;
        ObjectStore::<i32>::set(&mut s, CacheKey::new("a"), CacheEntry::new("c", "a", 1, 0, 10, 0, t(0)).unwrap());
        assert_eq!(ObjectStore::<i32>::size(&s), 0);
        assert!(!ObjectStore::<i32>::lookup(&s, &CacheKey::new("a")));
        assert!(ObjectStore::<i32>::clear(&mut s, &CacheKey::new("a")));
    }

    #[test]
    fn invalid_policy_and_negative_count_fail_at_eviction() {
        let evict = |props: &[(&str, &str)]| {
            let props: Vec<(String, String)> = props.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            let mut s = ConcurrentStore::<i32>::new(StoreSettings::from_config(&CacheConfig::process(&props).unwrap()));
            put(&mut s, "a", 0, 3600);
            s.evict()
        };
        assert_eq!(evict(&[("evictionPolicy", "lru")]), Err("The eviction policy is not a valid policy.".to_string()));
        assert_eq!(evict(&[("evictCount", "-1")]), Err("-1".to_string()));
        assert_eq!(evict(&[]), Ok(1));
        assert_eq!(evict(&[("evictionPolicy", "lru"), ("evictCount", "0")]), Ok(0));
    }
}
