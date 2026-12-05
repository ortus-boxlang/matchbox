//! Cache counters.

use chrono::{DateTime, Utc};

/// Counters a cache provider keeps, matching the fields of BoxLang's `getStats()`.
#[derive(Debug, Clone)]
pub struct CacheStats {
    /// Reads that found a live entry.
    pub hits: u64,
    /// Reads that found nothing or an expired entry.
    pub misses: u64,
    /// Entries removed by the eviction policy.
    pub eviction_count: u64,
    /// Reaper runs.
    pub reap_count: u64,
    /// JVM garbage collections BoxLang reports, always 0 here.
    pub garbage_collections: u64,
    /// When the last reap ran, the start time until the first reap.
    pub last_reap: DateTime<Utc>,
    /// When the cache was created or its stats last reset.
    pub started: DateTime<Utc>,
}

impl CacheStats {
    /// Creates zeroed stats that started at `now`.
    pub fn new(now: DateTime<Utc>) -> Self {
        Self { hits: 0, misses: 0, eviction_count: 0, reap_count: 0, garbage_collections: 0, last_reap: now, started: now }
    }

    /// Hit percentage truncated to an integer, `0` with no reads.
    ///
    /// BoxLang computes `hits / (hits + misses) * 100` in floating point and truncates, so 29
    /// hits and 71 misses give 28. The same `f64` arithmetic is used here to match.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::cache::CacheStats;
    /// let mut s = CacheStats::new(chrono::Utc::now());
    /// s.hits = 29;
    /// s.misses = 71;
    /// assert_eq!(s.hit_rate(), 28);
    /// ```
    pub fn hit_rate(&self) -> u64 {
        let total = self.hits + self.misses;
        if total == 0 {
            return 0;
        }
        ((self.hits as f64 / total as f64) * 100.0) as u64
    }

    /// Zeroes every counter and restarts the clock at `now`.
    pub fn reset(&mut self, now: DateTime<Utc>) {
        *self = Self::new(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pairs recorded from BoxLang in oracle case 19.
    #[test]
    fn hit_rate_matches_oracle() {
        let cases = [
            (0, 0, 0), (1, 0, 100), (0, 1, 0), (1, 1, 50), (1, 2, 33), (2, 1, 66), (1, 3, 25),
            (29, 71, 28), (57, 43, 56), (58, 42, 57), (7, 93, 7), (99, 1, 99), (100, 0, 100),
            (33, 67, 33), (14, 86, 14),
        ];
        for (hits, misses, want) in cases {
            let mut s = CacheStats::new(Utc::now());
            s.hits = hits;
            s.misses = misses;
            assert_eq!(s.hit_rate(), want, "{hits} hits {misses} misses");
        }
    }
}
