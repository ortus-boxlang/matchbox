//! What happens inside a cache that a listener may want to hear about.

use super::entry::CacheEntry;
use super::filter::KeyFilter;

/// An event a cache records while it works. The provider cannot announce events, because that
/// needs the VM, so it keeps them in order and the caller takes and announces them.
#[derive(Debug, Clone)]
pub enum CacheEvent<V> {
    /// `afterCacheElementInsert`: a new key was stored.
    Inserted {
        /// The key as stored.
        key: String,
        /// The new entry.
        entry: CacheEntry<V>,
    },
    /// `afterCacheElementUpdated`: an existing key was replaced.
    Updated {
        /// The key as stored.
        key: String,
        /// The value the key held before, `None` when it could not be read.
        old_value: Option<V>,
        /// The new entry.
        entry: CacheEntry<V>,
    },
    /// `beforeCacheElementRemoved`: a key is about to be removed.
    BeforeRemoved {
        /// The key as asked for.
        key: String,
    },
    /// `afterCacheElementRemoved`: a key was removed, or was not there.
    AfterRemoved {
        /// The key as asked for.
        key: String,
        /// Whether an entry was removed.
        cleared: bool,
    },
    /// `afterCacheClearAll`: the cache was emptied, or the keys of a filter were removed.
    ClearedAll {
        /// The filter, when only some keys were removed.
        filter: Option<KeyFilter>,
    },
}

impl<V> CacheEvent<V> {
    /// The name of the event as listeners register for it.
    pub fn name(&self) -> &'static str {
        match self {
            CacheEvent::Inserted { .. } => "afterCacheElementInsert",
            CacheEvent::Updated { .. } => "afterCacheElementUpdated",
            CacheEvent::BeforeRemoved { .. } => "beforeCacheElementRemoved",
            CacheEvent::AfterRemoved { .. } => "afterCacheElementRemoved",
            CacheEvent::ClearedAll { .. } => "afterCacheClearAll",
        }
    }
}
