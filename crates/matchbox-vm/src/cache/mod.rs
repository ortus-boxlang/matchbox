//! BoxLang compatible cache core.
//!
//! This module holds the value types every cache provider shares: [`CacheKey`] (case-insensitive
//! keys), [`CacheEntry`] (value plus timeouts and counters), [`CacheConfig`] (BoxLang property
//! coercion) and [`CacheStats`] (counters and the truncated hit rate). Everything here takes the
//! current time as a parameter so the behavior can be tested without a clock. Behavior is pinned
//! to BoxLang by the cases in `tests/cache_oracle`.

pub mod config;
pub mod entry;
pub mod events;
#[cfg(not(any(target_arch = "wasm32", target_os = "espidf")))]
pub mod fs_store;
#[cfg(all(feature = "bif-datasource", not(any(target_arch = "wasm32", target_os = "espidf"))))]
pub mod jdbc_store;
pub mod filter;
pub mod key;
pub mod persist;
pub mod policy;
pub mod portable;
pub mod provider;
pub mod service;
pub mod stats;
pub mod store;

pub use config::{CacheConfig, ConfigError, ConfigValue};
pub use entry::CacheEntry;
pub use events::CacheEvent;
pub use filter::{FilterKind, KeyFilter};
pub use key::CacheKey;
pub use persist::Persist;
pub use policy::EvictionPolicy;
pub use portable::PortableValue;
pub use stats::CacheStats;
pub use provider::{BoxCacheProvider, SetOutcome};
pub use service::{CacheHandle, CacheService, DEFAULT_CACHE, Locked, is_builtin_cache};
pub use store::{AnyStore, BlackHoleStore, ConcurrentStore, ObjectStore, StoreSettings, build_store};
