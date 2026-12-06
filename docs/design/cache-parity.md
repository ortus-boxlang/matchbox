# Cache parity with BoxLang: API and design sketch

Status: C0 to C10 are built. Target: BoxLang 1.20 (`ortus.boxlang.runtime.cache`, about 7,000 lines of Java).
Goal: a `.bx` file that uses `cache()` behaves the same on BoxLang and on MatchBox. BoxLang is the oracle.

## Decisions already made

1. `ConcurrentSoftReferenceStore` is accepted by name and behaves as `ConcurrentStore`. It never drops entries under memory pressure. This is documented.
2. `freeMemoryPercentageThreshold` is honored. On native it reads free system memory. On ESP32 it reads free heap.
3. No CFML compat BIFs (`cacheGet`, `cachePut`, and so on). Core API only.
4. Cluster support and the scheduler come after the cache.
5. The server shares one cache across all worker VMs (portable values, copy semantics). A value that cannot be copied is rejected on `set` with a clear error. All other runtimes keep exact BoxLang reference semantics.

## What the user sees (identical to BoxLang)

BIFs: `cache( name )`, `cacheNames()`, `cacheProviders()`, `cacheFilter( filter, useRegex )`, `cacheService()`.

The object returned by `cache()` (the provider) has:

| Group | Methods |
| --- | --- |
| Read | `get( key )` (returns an `Attempt`), `get( keys )`, `get( filter )`, `getQuiet`, `getAsync`, `lookup`, `lookupQuiet` |
| Write | `set( key, value, timeout, lastAccessTimeout, metadata )` and its shorter forms, `set( struct )`, `getOrSet( key, supplier, timeout, lastAccessTimeout, metadata )` |
| Remove | `clear( key )`, `clear( keys )`, `clearQuiet`, `clearAll()`, `clearAll( filter )`, `clearByPrefix` |
| Inspect | `getKeys()`, `getKeys( filter )`, `getSize()`, `getStats()`, `clearStats()`, `getStoreMetadataReport()`, `getStoreMetadataKeyMap()`, `getCachedObjectMetadata( key )`, `getName()`, `getType()`, `getConfig()`, `isEnabled()` |
| Lifecycle | `reap()`, `shutdown()` |

`cacheService()` has: `getCache`, `getDefaultCache`, `hasCache`, `registerCache`, `replaceCache`, `createCache`, `createCacheIfAbsent`, `createDefaultCache`, `getRegisteredCaches`, `getRegisteredProviders`, `hasProvider`, `registerProvider`, `removeProvider`, `removeAllCaches`, `clearAllCaches`, `reapAllCaches`, `shutdownCache`.

Config (`caches` in `boxlang.json`), same names and defaults:

```
"caches": { "default": { "provider": "BoxCacheProvider", "properties": {
  "evictCount": 1, "evictionPolicy": "LRU", "freeMemoryPercentageThreshold": 0,
  "maxObjects": 1000, "defaultLastAccessTimeout": 1800, "defaultTimeout": 3600,
  "objectStore": "ConcurrentStore", "reapFrequency": 120,
  "resetTimeoutOnAccess": false, "useLastAccessTimeouts": true } } }
```

Eviction policies: LRU, LFU, FIFO, LIFO, MRU, MFU, Random. Key filters: wildcard, regex, session-prefix.
Events: `afterCacheElementInsert`, `afterCacheElementUpdated`, `beforeCacheElementRemoved`, `afterCacheElementRemoved`, `afterCacheClearAll`, `afterCacheRegistration`, `beforeCacheRemoval`, `afterCacheRemoval`, `beforeCacheReplacement`, `beforeCacheShutdown`, `afterCacheShutdown`, `afterCacheServiceStartup`, `beforeCacheServiceShutdown`, `afterCacheServiceShutdown`.

## The central design problem: who owns a cached value

BoxLang threads share one heap, so `cache().get( "k" )` returns the same object that was stored. MatchBox is different:

- `threadNew` runs a cooperative fiber inside one VM.
- The server runs several worker VMs, each with its own heap, so a value cannot be shared by pointer.
- A VM garbage collector must see cached values as roots, or they are freed.

So a cached value has one of two forms, chosen by the runtime mode:

| Mode | Where | Stored as | Semantics |
| --- | --- | --- | --- |
| **Rooted** | native runner, WASM, ESP32, Lambda (one VM) | a rooted heap handle (`retain_value`) | Exact parity: `get` returns the same reference. |
| **Portable** | server (several worker VMs) | an owned deep copy (`PortableValue`) | One cache shared by all workers. `get` returns a fresh copy, so a change made after `get` does not write back. |

In portable mode a value that cannot be copied (closure, class instance, native handle) is rejected on `set` with a clear error. It fails loudly and does not give a per-worker miss.

### The question in plain terms (decision pending)

A cache holds values such as structs, arrays and objects. In BoxLang:

```
cache().set( "user", user )
user.name = "Ana"            // changes the object the cache holds, too
cache().get( "user" )        // returns the very same object, name is "Ana"
```

MatchBox keeps each value in the memory of one VM. The command line tool, the browser, ESP32 and Lambda each run one VM, so there is no question there: the cache behaves exactly like BoxLang.

The server is different. It runs several workers, and each worker is its own VM with its own memory. One worker cannot touch another worker's values. There are two ways to give the server a cache:

| | A. One shared cache (recommended) | B. One cache per worker |
| --- | --- | --- |
| A request on worker 1 stores a value | Worker 2 sees it | Worker 2 does not see it |
| `clearAll()` | Clears it for everyone | Clears it on one worker only |
| What `get` returns | A copy. Changing the copy does not change the cache unless you `set` it again | The same object, as in BoxLang |
| Values that cannot be copied (closures, class instances) | `set` fails with a clear error | Works |
| Risk | Code that relies on changing a cached object in place breaks | The same request gives a hit or a miss depending on which worker answers it |

Recommendation: A. A cache that answers differently depending on which worker handled the request is worse than a cache that returns copies, and most cached values are plain data (strings, structs, query results). Status: decided, option A (one shared cache).

## Module layout

New module `crates/matchbox-vm/src/cache/` (no OS or JVM assumptions, so it builds for WASM and ESP32). The BIFs stay in `bifs/cache.rs`.

```
cache/mod.rs        public re-exports
cache/key.rs        CacheKey (case-insensitive, like BoxLang Key)
cache/entry.rs      CacheEntry, EntryValue
cache/config.rs     CacheConfig, defaults, typed processing
cache/stats.rs      CacheStats
cache/value.rs      EntryValue::{Rooted, Portable}
cache/filter.rs     KeyFilter::{Wildcard, Regex, SessionPrefix}
cache/policy.rs     EvictionPolicy::{Lru, Lfu, Fifo, Lifo, Mru, Mfu, Random}
cache/store/        ObjectStore trait, concurrent.rs, blackhole.rs, fs.rs (native), jdbc.rs (native)
cache/provider.rs   CacheProvider trait, BoxCacheProvider
cache/service.rs    CacheService
cache/events.rs     event names and announce hook
```

## Rust API sketch (signatures only)

```rust
/// Case-insensitive key.
pub struct CacheKey(Arc<str> /* original */, Arc<str> /* lowercase */);

pub enum EntryValue { Rooted(Rc<RootedValue>), Portable(PortableValue) }

pub struct CacheEntry {
    pub cache_name: CacheKey, pub key: CacheKey, pub value: EntryValue,
    pub hits: u64,
    pub timeout: u64,              // seconds, 0 = eternal
    pub last_access_timeout: u64,  // seconds, 0 = none
    pub created: Instant, pub last_accessed: Instant,
    pub metadata: BTreeMap<String, PortableValue>,
}
impl CacheEntry { pub fn is_eternal(&self) -> bool; pub fn touch(&mut self); pub fn to_struct(&self) -> ... }

pub struct CacheConfig { pub name: CacheKey, pub provider: String, pub properties: Properties }
impl CacheConfig { pub const DEFAULTS: ...; pub fn process(&mut self, raw: &Json) -> Vec<Warning>; }

pub struct CacheStats { /* hits, misses, evictionCount, reapCount, lastReapDatetime, started, garbageCollections */ }
impl CacheStats { pub fn hit_rate(&self) -> u8; pub fn object_count(&self) -> usize; pub fn to_struct(&self) -> ...; }

pub trait ObjectStore<V> {  // built: implemented by `ConcurrentStore` and `BlackHoleStore`; the provider holds an `AnyStore` enum so a shared cache is `Send`
    fn name(&self) -> &str;
    fn get(&mut self, k: &CacheKey) -> Option<&mut CacheEntry>;      // counts as a hit
    fn get_quiet(&self, k: &CacheKey) -> Option<&CacheEntry>;
    fn set(&mut self, k: CacheKey, e: CacheEntry);
    fn clear(&mut self, k: &CacheKey) -> bool;
    fn clear_all(&mut self, f: Option<&KeyFilter>) -> bool;
    fn keys(&self, f: Option<&KeyFilter>) -> Vec<CacheKey>;
    fn lookup(&self, k: &CacheKey) -> bool;
    fn size(&self) -> usize;
    fn evict(&mut self, policy: &EvictionPolicy, count: usize) -> Vec<CacheKey>;
    fn flush(&mut self) -> usize; fn shutdown(&mut self); fn is_distributed(&self) -> bool;
}

pub trait CacheProvider {
    fn configure(&mut self, svc: &CacheService, cfg: CacheConfig);
    fn get(&mut self, key: &str) -> Attempt<EntryValue>;
    fn get_many(&mut self, keys: &[&str]) -> Map;      fn get_by_filter(&mut self, f: &KeyFilter) -> Map;
    fn set(&mut self, key: &str, v: EntryValue, timeout: Option<Duration>, last_access: Option<Duration>, meta: Option<Map>);
    fn get_or_set(&mut self, key: &str, supplier: impl FnOnce() -> EntryValue, /* timeouts, meta */) -> EntryValue;
    fn clear(&mut self, key: &str) -> bool; fn clear_all(&mut self, f: Option<&KeyFilter>) -> bool;
    fn lookup(&self, key: &str) -> bool;  fn get_keys(&self, f: Option<&KeyFilter>) -> Vec<String>;
    fn reap(&mut self);  fn stats(&self) -> &CacheStats;  fn shutdown(&mut self);
}
```

`CacheService` is the registry: `register_provider( name, factory )`, `create_cache( name, provider, props )`, `get_cache( name )`, `default_cache()`, and the rest of the list above. Providers and stores are looked up by name, so `registerProvider` and `objectStore: "FileSystemStore"` work as in BoxLang.

## Threading and sharing

- Rooted mode: single VM, `Rc<RefCell<..>>`, no locks.
- Portable mode: one process-wide `Arc<Mutex<CacheService>>`. Locks are held for short operations only, never while user code (a `getOrSet` supplier) runs.
- Reaper: a periodic task per cache, every `reapFrequency` seconds. On native it is an OS thread. On WASM and ESP32 it is a fiber with `wait_until`, driven by the host pump. This is the first user of the platform driver the scheduler will reuse.

## Platform matrix

| Feature | Native | Server | WASM | ESP32 | Lambda |
| --- | --- | --- | --- | --- | --- |
| ConcurrentStore, BlackHoleStore | yes | yes | yes | yes | yes |
| FileSystemStore | yes | yes | no | no | yes |
| JDBCStore | yes (datasource) | yes | no | no | yes |
| Value mode | rooted | portable | rooted | rooted | rooted |

An unavailable store gives a clear error that names the platform.

## Test plan

1. **Oracle corpus** (`tests/cache/*.bx`): scripts that print values, metadata and stats. Run on the BoxLang 1.20 jar and on MatchBox, and diff.
2. **Behaviors the oracle must pin down before coding** (I will not guess these): key case-insensitivity; timeout units and `0` meaning; whether `get` on an expired entry counts as a miss; `getOrSet` on a supplier returning null; eviction order for each policy; `evictCount` batching; stats after `clearAll`; `hitRate` rounding; the metadata struct fields; event argument shapes.
3. **Unit tests** in Rust for stores, policies and filters.
4. **Platform tests**: WASM under Node, ESP32 build check, server multi-worker shared-cache test.

## Tasks

| # | Task | Done when |
| --- | --- | --- |
| C0 | Oracle harness and the corpus | The diff script runs and BoxLang output is recorded (done) |
| C1 | Key, entry, config, stats | Unit tests match the oracle for defaults and metadata (done) |
| C2 | ObjectStore trait, ConcurrentStore, BlackHoleStore, policies, filters | Eviction order and filter matches equal the oracle (done) |
| C3 | BoxCacheProvider | Full provider corpus passes (done) |
| C4 | CacheService, config loading, the 5 BIFs, the `cache` object methods | `cache()` scripts run unchanged (done) |
| C5 | Rooted and portable value modes | Server shares one cache across workers (done) |
| C6 | FileSystemStore, JDBCStore, platform errors | Store corpus passes on native (FileSystemStore done; JDBCStore later, see below) |
| C7 | Reaper and `getAsync` | Expiry and reap timing match within tolerance (done: reaps on use, decision 7) |
| C8 | Events and `bx:cache` | Event corpus passes (done, with application caches) |

## Decisions made while building

6. **JDBCStore comes after C7 and C8.** It will support every BoxLang vendor (Oracle, MySQL, MariaDB, PostgreSQL, SQL Server, Derby, HSQLDB, SQLite), because the Ortus database modules are in the `ortus-boxlang` organization. MatchBox needs an equivalent of each module (a pull request to each module repository) before the store can talk to that database. The oracle test runs the same script on each engine against its own database, so it compares behavior and not the table file.
7. **The reaper runs on the VM's own thread, when the cache is used.** A rooted value is not safe to drop from another thread, so a timer thread cannot reap a cache that holds VM objects. Instead a cache whose `reapFrequency` has passed reaps itself on its next use (any `cache()` call or method call on it). The visible result is the same: expired entries are gone before anyone can see them, `reapCount` rises, and eviction runs. A cache nobody touches keeps its expired entries in memory until it is used again.

## Service surface and runner caches (C9, C10)

Reviewed against `CacheService.java` on BoxLang `development`. What was missing:

| BoxLang | Shape in MatchBox |
| --- | --- |
| `registerCache( cache )` | Returns the cache. Fails with `Cache [x] already exists.` Announces `afterCacheRegistration` (`cacheService`, `cache`). |
| `replaceCache( name, cache )` | Returns the service. When `name` exists: announces `beforeCacheReplacement` (`cacheService`, `oldCache`, `newCache`), then does the full `shutdownCache( name )`. Then `registerCache( cache )`. BoxLang registers under the new cache's own name, not under `name`, and so do we. |
| `registerProvider( name, class )` | Returns the service. Fails with `Custom Provider [x] already exists.` BoxLang takes a Java class. MatchBox has no JVM, so the class is the name of a built-in provider (`BoxCacheProvider`), which makes `name` an alias. A MatchBox class as a provider is not supported and fails with a clear error. |
| `removeProvider( name )` | Returns true when a provider was removed. |
| `getProvider( name )` | Fails with `Cache Provider [x] does not exist. Valid providers are: [..]` for an unknown name. |
| `afterCacheServiceStartup` | Not announced. BoxLang announces it before any script runs, so only module or configuration interceptors can hear it, and MatchBox has none. |
| `beforeCacheServiceShutdown`, `afterCacheServiceShutdown` | Announced when the host shuts down. The CLI does it after the last line of the script, with every cache shut down in between (`service_shutdown`). The server does not call it yet. Data: `cacheService`. |
| `afterCacheRegistration` for `createDefaultCache` | Announced like every other registration. |

Application caches (`this.caches`) in the Lambda and ESP32 runners call `application_start` and `application_end` as the CLI wrapper and the server do.

| # | Task | Done when |
| --- | --- | --- |
| C9 | Service methods and service events | Oracle cases 27 and 28 pass on both modes (done) |
| C10 | Application caches in the Lambda and ESP32 runners | The runners call `application_start` (done; the Lambda runner compiles, the ESP32 runner cannot be built without the ESP toolchain) |

Findings from the BoxLang source worth knowing:

- `registerProvider`, `removeProvider` and `getProvider` work on a map of custom providers. The core provider is not in it, so `removeProvider( "BoxCacheProvider" )` is false and `registerProvider( "BoxCacheProvider", .. )` is the duplicate error.
- `replaceCache( name, cache )` uses `name` only to find the cache to remove. The new cache is registered under its own name. The oracle pins this (case 27); it looks odd but matches the Javadoc's "a new one of the same name", so MatchBox does the same.
- In the Lambda runner every invocation builds a fresh VM, so the application caches are shared between VMs. In the ESP32 runner there is one VM and they keep the objects.
