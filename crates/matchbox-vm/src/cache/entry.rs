//! A cached value with its timeouts and counters.

use chrono::{DateTime, Duration, Utc};

/// One cached value and the bookkeeping BoxLang keeps next to it.
///
/// Timeouts are in seconds. A `timeout` of 0 makes the entry eternal.
#[derive(Debug, Clone)]
pub struct CacheEntry<V> {
    /// The key spelling of the latest write.
    pub key: String,
    /// The stored value.
    pub value: V,
    /// Seconds after `created` the entry expires, 0 means never.
    pub timeout: i64,
    /// Seconds of idleness after which the entry expires, 0 disables the idle check.
    pub last_access_timeout: i64,
    /// When the entry was written.
    pub created: DateTime<Utc>,
    /// When the entry was last read or written.
    pub last_accessed: DateTime<Utc>,
    /// Number of reads that counted as hits.
    pub hits: u64,
}

impl<V> CacheEntry<V> {
    /// Creates a fresh entry written at `now` with zero hits.
    pub fn new(key: impl Into<String>, value: V, timeout: i64, last_access_timeout: i64, now: DateTime<Utc>) -> Self {
        Self { key: key.into(), value, timeout, last_access_timeout, created: now, last_accessed: now, hits: 0 }
    }

    /// True when the entry never expires, which BoxLang decides from `timeout == 0` alone.
    pub fn is_eternal(&self) -> bool {
        self.timeout == 0
    }

    /// True when the entry is expired at `now`, mirroring `BoxCacheEntry.isExpired`.
    ///
    /// Eternal entries never expire. Otherwise the entry is expired when the idle limit passed
    /// or when `created + timeout` passed. Provider configuration is deliberately not consulted,
    /// so a cache with `useLastAccessTimeouts=false` still expires idle entries on reads.
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        if self.is_eternal() {
            return false;
        }
        if self.last_access_timeout > 0 && self.last_accessed + Duration::seconds(self.last_access_timeout) < now {
            return true;
        }
        self.created + Duration::seconds(self.timeout) < now
    }

    /// Records a read at `now`: bumps the hit counter and the last access time.
    pub fn touch(&mut self, now: DateTime<Utc>) {
        self.hits += 1;
        self.last_accessed = now;
    }

    /// Restarts the lifetime at `now`, used when `resetTimeoutOnAccess` is on.
    pub fn reset_created(&mut self, now: DateTime<Utc>) {
        self.created = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(s: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_000_000 + s, 0).unwrap()
    }

    #[test]
    fn eternal_never_expires() {
        let e = CacheEntry::new("k", 1, 0, 5, t(0));
        assert!(e.is_eternal() && !e.is_expired(t(10_000)));
    }

    #[test]
    fn expires_by_timeout() {
        let e = CacheEntry::new("k", 1, 10, 0, t(0));
        assert!(!e.is_expired(t(10)));
        assert!(e.is_expired(t(11)));
    }

    #[test]
    fn expires_by_idle_before_timeout() {
        let mut e = CacheEntry::new("k", 1, 100, 5, t(0));
        assert!(e.is_expired(t(6)));
        e.touch(t(4));
        assert!(!e.is_expired(t(6)));
        assert_eq!(e.hits, 1);
    }
}
