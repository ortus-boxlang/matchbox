# Cache parity oracle (C0)

BoxLang 1.21 is the reference (`1.21.0-snapshot` until 1.21.0 is released, because it carries the cache fixes BL-2843 to BL-2846; `verify` passes against any build from BoxLang `development` commit `3e0af00` or later). Every file in `cases/` is a `.bxs` script that prints deterministic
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

Status: every case passes on MatchBox (`python3 tests/cache_oracle/oracle.py check`), in the normal and in the shared mode (`cargo test --test cache_oracle_tests`).

## Writing a case

- Print with a label: `p( "label", value )`. Never print timestamps, durations or Java hash order.
- Sort keys (`getKeys().sort( "text" )`) and print structs with sorted keys.
- Avoid non ASCII characters in output. The JVM prints them as `?`.
- Avoid ties in eviction tests. Ties depend on Java hash order, which MatchBox cannot match.
- `record` runs every case twice on BoxLang and rejects a case whose two runs differ.

## What BoxLang does that the docs do not say

These are recorded in `expected/` and MatchBox must match them.

- `getStats().size()` (bytes) always stays at 0.
- A wildcard filter is case insensitive and takes no comma list. `[abc]` and `[!abc]` are character sets and a backslash escapes the next character.
- Eviction runs inside `reap()`, never inside `set()`. The cache can grow past `maxObjects` until the next reap. The test is `size >= maxObjects`, `evictCount` entries go per reap, and eternal entries are never evicted.
- `cacheNames()` also lists internal caches: `bxSessions`, `bxHttpClients`, `bxCodeSnippets`, `bxRegex`.
- `createCache` on an existing name throws `Cache [x] already exists.`
- A decimal timeout (`12.7`) throws `Can't cast [12.7] to a long.` A negative timeout throws `Timeout cannot be negative`.
- A null value is stored, but `get` returns an empty attempt for it.
- `getOrSet` counts a hit on the second call, and a supplier that throws stores nothing.
- A cached value is the same object that was stored, so changes show through in both directions.

## Fixed in BoxLang while building this

Found by this oracle and fixed upstream in BL-2843 (`clearAllCaches`), BL-2844 (core provider registry), BL-2845 (`objectCount` and `expiredCount`) and BL-2846 (`WildcardFilter`). The expected output holds the fixed behavior.

## Not covered yet

Interception events (C8), the reaper's timing and `reapFrequency` (C7), JDBCStore, memory threshold eviction.

## In `cargo test`

`cargo test --test cache_oracle_tests` runs every case on MatchBox and compares it with `expected/`. Cases in `pending.txt` are known failures. The test fails when a pending case starts passing (remove it from the list) or when any other case fails, so progress only goes forward. The Rust unit tests for the cache core are in `crates/matchbox-vm/src/cache/` (`cargo test -p matchbox_vm cache`).

`20_memory_threshold` was recorded with the BoxLang fix for `freeMemoryPercentageThreshold` (BL-2847, ortus-boxlang/BoxLang#746). `verify` against the published snapshot jar fails on that case until the fix is merged and published. It only uses thresholds `0` and `100`, because any other value depends on how much memory the machine has free.
