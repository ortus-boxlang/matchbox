//! Object stores: where a cache keeps its entries.

use super::config::CacheConfig;
use super::entry::CacheEntry;
use super::filter::KeyFilter;
use super::key::CacheKey;
use super::persist::Persist;
use super::policy::EvictionPolicy;
#[cfg(not(any(target_arch = "wasm32", target_os = "espidf")))]
use super::fs_store::FileSystemStore;
#[cfg(all(feature = "bif-datasource", not(any(target_arch = "wasm32", target_os = "espidf"))))]
use super::jdbc_store::{DEFAULT_TABLE as JDBC_DEFAULT_TABLE, JdbcStore};
use chrono::{DateTime, Utc};
use std::collections::HashMap;

/// Storage behind a cache provider. Time is passed in so behavior is deterministic in tests.
pub trait ObjectStore<V: Clone> {
    /// The BoxLang class name of the store, such as `ConcurrentStore`.
    fn name(&self) -> &'static str;
    /// True when the store keeps copies outside memory, so values must be plain data a store can write down.
    fn keeps_copies(&self) -> bool;
    /// Reads an entry and counts the access: hit counter, last access, and the created time when `resetTimeoutOnAccess` is on.
    ///
    /// An in-memory store counts on the entry it holds, so the count is kept. A store that writes
    /// entries down counts on the copy it just read and does not write it back, which is what
    /// BoxLang does: its provider reads through `getQuiet` and counts on that copy, so the hits,
    /// the last access time and a restarted lifetime of a file or row entry are never saved.
    fn get(&mut self, key: &CacheKey, now: DateTime<Utc>) -> Option<CacheEntry<V>>;
    /// Reads an entry without touching it.
    fn get_quiet(&self, key: &CacheKey) -> Option<CacheEntry<V>>;
    /// Stores an entry. An existing key keeps its first spelling in [`ObjectStore::keys`].
    ///
    /// The store may add to the entry's metadata, as BoxLang's `FileSystemStore` adds the file
    /// `path`, so the entry is given by mutable reference and the caller keeps what it became.
    ///
    /// # Errors
    ///
    /// Fails when a store that writes entries down cannot write.
    fn set(&mut self, key: CacheKey, entry: &mut CacheEntry<V>) -> Result<(), String>;
    /// Removes a key, true when it was present.
    ///
    /// # Errors
    ///
    /// Fails when a store that writes entries down cannot remove one.
    fn clear(&mut self, key: &CacheKey) -> Result<bool, String>;
    /// Removes every key, or every key matching the filter. True when anything was removed with a filter.
    ///
    /// # Errors
    ///
    /// Fails when a store that writes entries down cannot remove them.
    fn clear_all(&mut self, filter: Option<&KeyFilter>) -> Result<bool, String>;
    /// Keys as first stored, in no particular order.
    fn keys(&self, filter: Option<&KeyFilter>) -> Vec<CacheKey>;
    /// True when the key is present, expired or not.
    fn lookup(&self, key: &CacheKey) -> bool;
    /// Number of stored entries, expired ones included.
    fn size(&self) -> usize;
    /// Every entry, for reapers and reports.
    fn entries(&self) -> Vec<CacheEntry<V>>;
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
    /// Picks the entries to evict: up to `evictCount` of the non-eternal ones, in policy order.
    /// Returns their keys as the entries spell them.
    ///
    /// # Errors
    ///
    /// Fails when `evictionPolicy` is not a valid policy or `evictCount` is negative. BoxLang only
    /// notices that when it evicts, and `evictCount` 0 skips the check.
    pub fn victims<V>(&self, entries: &[CacheEntry<V>]) -> Result<Vec<String>, String> {
        if self.evict_count == 0 {
            return Ok(Vec::new());
        }
        let policy = self.policy.clone()?;
        let count = usize::try_from(self.evict_count).map_err(|_| self.evict_count.to_string())?;
        let mut candidates: Vec<&CacheEntry<V>> = entries.iter().filter(|e| !e.is_eternal()).collect();
        policy.order(&mut candidates);
        Ok(candidates.iter().take(count).map(|e| e.key.clone()).collect())
    }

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

impl<V: Clone> ObjectStore<V> for ConcurrentStore<V> {
    fn name(&self) -> &'static str {
        "ConcurrentStore"
    }

    fn keeps_copies(&self) -> bool {
        false
    }

    fn get(&mut self, key: &CacheKey, now: DateTime<Utc>) -> Option<CacheEntry<V>> {
        let reset = self.settings.reset_timeout_on_access;
        let entry = self.pool.get_mut(key)?;
        entry.touch(now);
        if reset {
            entry.reset_created(now);
        }
        Some(entry.clone())
    }

    fn get_quiet(&self, key: &CacheKey) -> Option<CacheEntry<V>> {
        self.pool.get(key).cloned()
    }

    fn set(&mut self, key: CacheKey, entry: &mut CacheEntry<V>) -> Result<(), String> {
        // HashMap::insert keeps the first key spelling when the key already exists.
        self.pool.insert(key, entry.clone());
        Ok(())
    }

    fn clear(&mut self, key: &CacheKey) -> Result<bool, String> {
        Ok(self.pool.remove(key).is_some())
    }

    fn clear_all(&mut self, filter: Option<&KeyFilter>) -> Result<bool, String> {
        Ok(match filter {
            None => {
                self.pool.clear();
                true
            }
            Some(f) => {
                let before = self.pool.len();
                self.pool.retain(|k, _| !f.test(k));
                self.pool.len() != before
            }
        })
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

    fn entries(&self) -> Vec<CacheEntry<V>> {
        self.pool.values().cloned().collect()
    }

    fn evict(&mut self) -> Result<usize, String> {
        let entries = self.entries();
        let victims = self.settings.victims(&entries)?;
        for key in &victims {
            self.pool.remove(&CacheKey::new(key.as_str()));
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

impl<V: Clone> ObjectStore<V> for BlackHoleStore {
    fn name(&self) -> &'static str {
        "BlackHoleStore"
    }
    fn keeps_copies(&self) -> bool {
        false
    }
    fn get(&mut self, _: &CacheKey, _: DateTime<Utc>) -> Option<CacheEntry<V>> {
        None
    }
    fn get_quiet(&self, _: &CacheKey) -> Option<CacheEntry<V>> {
        None
    }
    fn set(&mut self, _: CacheKey, _: &mut CacheEntry<V>) -> Result<(), String> {
        Ok(())
    }
    fn clear(&mut self, _: &CacheKey) -> Result<bool, String> {
        Ok(true)
    }
    fn clear_all(&mut self, filter: Option<&KeyFilter>) -> Result<bool, String> {
        Ok(filter.is_none())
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
    fn entries(&self) -> Vec<CacheEntry<V>> {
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
    /// One file per entry, [`FileSystemStore`].
    #[cfg(not(any(target_arch = "wasm32", target_os = "espidf")))]
    FileSystem(FileSystemStore<V>),
    /// One row per entry in a datasource, [`JdbcStore`].
    #[cfg(all(feature = "bif-datasource", not(any(target_arch = "wasm32", target_os = "espidf"))))]
    Jdbc(JdbcStore<V>),
}

/// Calls the same method on whichever store the enum holds.
macro_rules! on_store {
    ($self:ident, $s:ident => $call:expr) => {
        match $self {
            AnyStore::Concurrent($s) => $call,
            AnyStore::BlackHole($s) => $call,
            #[cfg(not(any(target_arch = "wasm32", target_os = "espidf")))]
            AnyStore::FileSystem($s) => $call,
            #[cfg(all(feature = "bif-datasource", not(any(target_arch = "wasm32", target_os = "espidf"))))]
            AnyStore::Jdbc($s) => $call,
        }
    };
}

impl<V: Clone + Persist> ObjectStore<V> for AnyStore<V> {
    fn name(&self) -> &'static str {
        on_store!(self, s => ObjectStore::<V>::name(s))
    }
    fn keeps_copies(&self) -> bool {
        on_store!(self, s => ObjectStore::<V>::keeps_copies(s))
    }
    fn get(&mut self, key: &CacheKey, now: DateTime<Utc>) -> Option<CacheEntry<V>> {
        on_store!(self, s => s.get(key, now))
    }
    fn get_quiet(&self, key: &CacheKey) -> Option<CacheEntry<V>> {
        on_store!(self, s => s.get_quiet(key))
    }
    fn set(&mut self, key: CacheKey, entry: &mut CacheEntry<V>) -> Result<(), String> {
        on_store!(self, s => s.set(key, entry))
    }
    fn clear(&mut self, key: &CacheKey) -> Result<bool, String> {
        on_store!(self, s => ObjectStore::<V>::clear(s, key))
    }
    fn clear_all(&mut self, filter: Option<&KeyFilter>) -> Result<bool, String> {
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
    fn entries(&self) -> Vec<CacheEntry<V>> {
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
/// `FileSystemStore` fails when `directory` is missing
/// or cannot be created, and is not available in WebAssembly or on ESP32.
pub fn build_store<V: Clone + Persist>(name: &str, config: &CacheConfig) -> Result<AnyStore<V>, String> {
    match name.to_ascii_lowercase().as_str() {
        "concurrentstore" | "concurrentsoftreferencestore" => {
            Ok(AnyStore::Concurrent(ConcurrentStore::new(StoreSettings::from_config(config))))
        }
        "blackholestore" => Ok(AnyStore::BlackHole(BlackHoleStore)),
        #[cfg(not(any(target_arch = "wasm32", target_os = "espidf")))]
        "filesystemstore" => Ok(AnyStore::FileSystem(FileSystemStore::new(StoreSettings::from_config(config), config.str("directory"))?)),
        #[cfg(all(feature = "bif-datasource", not(any(target_arch = "wasm32", target_os = "espidf"))))]
        "jdbcstore" => build_jdbc_store(config),
        #[cfg(not(all(feature = "bif-datasource", not(any(target_arch = "wasm32", target_os = "espidf")))))]
        "jdbcstore" => Err("JDBCStore needs a datasource, which this build of MatchBox does not have (WebAssembly, ESP32 and builds without bif-datasource).".to_string()),
        #[cfg(any(target_arch = "wasm32", target_os = "espidf"))]
        "filesystemstore" => Err("FileSystemStore is not available in WebAssembly or on ESP32, which have no file system to keep a cache in.".to_string()),
        _ => Err(format!("Unable to load the custom object store: {name}")),
    }
}

/// Builds the `JDBCStore` from the `datasource`, `table` and `autoCreate` properties.
///
/// # Errors
///
/// Fails with BoxLang's messages when `datasource` is missing or not registered, and when the
/// table cannot be used or created.
#[cfg(all(feature = "bif-datasource", not(any(target_arch = "wasm32", target_os = "espidf"))))]
fn build_jdbc_store<V: Clone + Persist>(config: &CacheConfig) -> Result<AnyStore<V>, String> {
    let name = config.str("datasource").filter(|n| !n.is_empty()).ok_or("JDBCStore requires a 'datasource' configuration property")?;
    let driver = crate::datasource::registry::get(name).ok_or_else(|| format!("JDBCStore datasource '{name}' not found."))?;
    let table = config.str("table").unwrap_or(JDBC_DEFAULT_TABLE);
    let auto_create = config.str("autoCreate").is_none_or(|s| !matches!(s.trim().to_ascii_lowercase().as_str(), "false" | "no" | "0"));
    Ok(AnyStore::Jdbc(JdbcStore::new(StoreSettings::from_config(config), driver, table, auto_create)?))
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
        store.set(CacheKey::new(key), &mut CacheEntry::new("c", key, 0, 0, timeout, 0, t(at)).unwrap()).unwrap();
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
        assert!(s.clear_all(Some(&f)).unwrap());
        assert!(!s.clear_all(Some(&f)).unwrap());
        assert!(s.clear(&CacheKey::new("ORDER_1")).unwrap());
        assert!(!s.clear(&CacheKey::new("order_1")).unwrap());
        assert_eq!(s.size(), 0);
    }

    #[test]
    fn black_hole_keeps_nothing() {
        let mut s = BlackHoleStore;
        ObjectStore::<i32>::set(&mut s, CacheKey::new("a"), &mut CacheEntry::new("c", "a", 1, 0, 10, 0, t(0)).unwrap()).unwrap();
        assert_eq!(ObjectStore::<i32>::size(&s), 0);
        assert!(!ObjectStore::<i32>::lookup(&s, &CacheKey::new("a")));
        assert!(ObjectStore::<i32>::clear(&mut s, &CacheKey::new("a")).unwrap());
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
