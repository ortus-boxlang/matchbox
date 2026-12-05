# Cache parity oracle (C0)

BoxLang 1.20 is the reference. Every file in `cases/` is a `.bxs` script that prints deterministic
lines. `expected/` holds what JVM BoxLang printed. MatchBox passes a case when it prints exactly the same.
Design: `docs/design/cache-parity.md`.

```bash
python3 tests/cache_oracle/oracle.py fetch              # download the pinned BoxLang jar once
python3 tests/cache_oracle/oracle.py record             # rewrite expected/ from BoxLang (runs each case twice)
python3 tests/cache_oracle/oracle.py verify             # is expected/ still what BoxLang prints?
python3 tests/cache_oracle/oracle.py check              # does MatchBox match expected/?
python3 tests/cache_oracle/oracle.py check eviction     # only cases whose name contains "eviction"
```

`BOXLANG_JAR` and `MATCHBOX_BIN` override the jar and the binary. Python standard library only.

Status: **0 of 16** cases pass on MatchBox. That is the baseline: the MatchBox cache is a stub.

## Writing a case

- Print with a label: `p( "label", value )`. Never print timestamps, durations or Java hash order.
- Sort keys (`getKeys().sort( "text" )`) and print structs with sorted keys.
- Avoid non ASCII characters in output. The JVM prints them as `?`.
- Avoid ties in eviction tests. Ties depend on Java hash order, which MatchBox cannot match.
- `record` runs every case twice on BoxLang and rejects a case whose two runs differ.

## What BoxLang does that the docs do not say

These are recorded in `expected/` and MatchBox must match them. Items marked (bug?) look like BoxLang defects.

- Eviction runs inside `reap()`, never inside `set()`. The cache can grow past `maxObjects` until the next reap. The test is `size >= maxObjects`, `evictCount` entries go per reap, and eternal entries are never evicted.
- `getStats().objectCount` and `size` stay at 0 whatever the cache holds. `expiredCount` stays at 0 (bug?).
- A wildcard filter is case insensitive, takes no comma list, and a literal `.` in the pattern never matches, because the escaping runs twice (bug?).
- `cacheNames()` also lists internal caches: `bxSessions`, `bxHttpClients`, `bxCodeSnippets`, `bxRegex`.
- `cacheService().getRegisteredProviders()` is empty and `hasProvider( "BoxCacheProvider" )` is false, yet `createCache( ..., "BoxCacheProvider", ... )` works (bug?).
- `clearAllCaches()` did not empty a cache created with `createCache` (bug?).
- `createCache` on an existing name throws `Cache [x] already exists.`
- A decimal timeout (`12.7`) throws `Can't cast [12.7] to a long.` A negative timeout throws `Timeout cannot be negative`.
- A null value is stored, but `get` returns an empty attempt for it.
- `getOrSet` counts a hit on the second call, and a supplier that throws stores nothing.
- A cached value is the same object that was stored, so changes show through in both directions.

## Not covered yet

Interception events (C8), the reaper's timing and `reapFrequency` (C7), JDBCStore, memory threshold eviction.
