//! Eviction policies.

use super::entry::CacheEntry;
use rand::seq::SliceRandom;
use std::cmp::Ordering;

/// Which entries a cache removes first when it is over its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvictionPolicy {
    /// Least recently used first.
    Lru,
    /// Least frequently used first.
    Lfu,
    /// Oldest created first.
    Fifo,
    /// Newest created first.
    Lifo,
    /// Most recently used first.
    Mru,
    /// Most frequently used first.
    Mfu,
    /// Any order.
    Random,
}

impl EvictionPolicy {
    /// Parses a policy name. The match is case sensitive, like BoxLang's `LRU|MRU|LFU|MFU|FIFO|LIFO|Random`.
    ///
    /// # Errors
    ///
    /// Returns an error when `name` is not one of the seven names.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::cache::EvictionPolicy;
    /// assert_eq!(EvictionPolicy::parse("LRU"), Ok(EvictionPolicy::Lru));
    /// assert!(EvictionPolicy::parse("lru").is_err());
    /// ```
    pub fn parse(name: &str) -> Result<Self, String> {
        Ok(match name {
            "LRU" => Self::Lru,
            "LFU" => Self::Lfu,
            "FIFO" => Self::Fifo,
            "LIFO" => Self::Lifo,
            "MRU" => Self::Mru,
            "MFU" => Self::Mfu,
            "Random" => Self::Random,
            _ => return Err("The eviction policy is not a valid policy.".to_string()),
        })
    }

    /// Orders two entries so the one that should be evicted first sorts first. `None` for
    /// [`EvictionPolicy::Random`], which shuffles instead.
    pub fn compare<V>(self, a: &CacheEntry<V>, b: &CacheEntry<V>) -> Option<Ordering> {
        Some(match self {
            Self::Lru => a.last_accessed.cmp(&b.last_accessed),
            Self::Lfu => a.hits.cmp(&b.hits),
            Self::Fifo => a.created.cmp(&b.created),
            Self::Lifo => b.created.cmp(&a.created),
            Self::Mru => b.last_accessed.cmp(&a.last_accessed),
            Self::Mfu => b.hits.cmp(&a.hits),
            Self::Random => return None,
        })
    }

    /// Sorts `candidates` so the first ones are the next to evict.
    pub fn order<'a, V>(self, candidates: &mut Vec<&'a CacheEntry<V>>) {
        match self {
            Self::Random => candidates.shuffle(&mut rand::rng()),
            _ => candidates.sort_by(|a, b| self.compare(a, b).unwrap_or(Ordering::Equal)),
        }
    }
}
