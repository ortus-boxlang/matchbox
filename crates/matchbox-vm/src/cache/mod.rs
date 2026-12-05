//! BoxLang compatible cache core.
//!
//! This module holds the value types every cache provider shares: [`CacheKey`] (case-insensitive
//! keys), [`CacheEntry`] (value plus timeouts and counters), [`CacheConfig`] (BoxLang property
//! coercion) and [`CacheStats`] (counters and the truncated hit rate). Everything here takes the
//! current time as a parameter so the behavior can be tested without a clock. Behavior is pinned
//! to BoxLang by the cases in `tests/cache_oracle`.

pub mod config;
pub mod entry;
pub mod key;
pub mod stats;

pub use config::{CacheConfig, ConfigError, ConfigValue};
pub use entry::CacheEntry;
pub use key::CacheKey;
pub use stats::CacheStats;
