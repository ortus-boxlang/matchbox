---
name: cache-oracle
description: Work on the MatchBox cache (cache(), cacheService(), providers, stores, policies, filters) so it behaves exactly like BoxLang. Use when changing crates/matchbox-vm/src/cache or bifs/cache.rs, adding a cache behavior, or checking a cache difference against BoxLang. Records BoxLang's real output and makes MatchBox match it.
---

# Cache parity with the BoxLang oracle

BoxLang defines how the cache behaves. Never guess: run a script on BoxLang, record what it prints, and make MatchBox print the same.

## Where things live

| Path | What |
| --- | --- |
| `crates/matchbox-vm/src/cache/` | Pure Rust cache: `key`, `entry`, `config`, `stats`, `filter`, `policy`, `store`, `provider`, `service`. No VM types. Time is passed in (`now`), so tests need no clock. |
| `crates/matchbox-vm/src/bifs/cache.rs` | VM glue: the five BIFs and the native objects (`cache()`, stats, filter, service, key, attempt). Values are rooted handles (`retain_value`). |
| `tests/cache_oracle/cases/*.bxs` | Scripts that print deterministic lines. They run unchanged on BoxLang and MatchBox. |
| `tests/cache_oracle/expected/*.out` | What BoxLang printed. |
| `tests/cache_oracle/pending.txt` | Cases MatchBox does not pass yet. A ratchet: it only shrinks. |
| `tests/cache_oracle/oracle.py` | `fetch`, `record`, `verify`, `check`. |
| `docs/design/cache-parity.md` | The design and the task list (C0 to C10). |

## Add or change a behavior

1. **Write a case** in `tests/cache_oracle/cases/NN_name.bxs`. Print one value per line with `p( "label", value )`. Keep it deterministic: sort keys, no timestamps, no hash order, no Java class names (`getClass()` does not exist in MatchBox; use `isObject`, `isStruct`, `isDate`, `jsonSerialize`). Use only BIFs both engines have (`nullValue()` not `javacast`, `arrayFindNoCase` not `.find`, `ts( array )` not `.toString()`).
2. **Record it on BoxLang**: `BOXLANG_JAR=/path/to/boxlang.jar python3 tests/cache_oracle/oracle.py record NN_`. It runs twice and rejects output that changes between runs. Read `expected/NN_name.out` and check it makes sense. If BoxLang looks wrong, it may be a BoxLang bug: fix it in BoxLang first (own PR and Jira ticket), rebuild the jar and record again. Do not copy a bug.
3. **Add the case to `pending.txt`**, then make a pure Rust unit test in `crates/matchbox-vm/src/cache/` that encodes the same facts (cite the case number in the test doc).
4. **Implement** in `cache/` first, then wire it in `bifs/cache.rs`.
5. **Check**: `cargo test -p matchbox_vm cache::`, then `python3 tests/cache_oracle/oracle.py check`, then remove the case from `pending.txt` and run `cargo test --test cache_oracle_tests`.
6. **Verify the recording is still current**: `BOXLANG_JAR=... python3 tests/cache_oracle/oracle.py verify` must match 19/19 (or all cases).

The jar: `oracle.py fetch` downloads the published snapshot. A jar built from the BoxLang repo (it lands in `build/libs/`) is needed when the fix you rely on is not published yet.

## Rules that are easy to get wrong

- Keys fold with `to_lowercase()`; the first spelling stays in `getKeys()`, the entry keeps the latest spelling.
- Timeouts are seconds; `0` is eternal. `set` defaults: 3600 and 1800. Negative values fail with BoxLang's messages.
- `isExpired` ignores the provider config. `useLastAccessTimeouts` only changes what `reap()` removes.
- Eviction happens only inside `reap()`, when `size >= maxObjects`, up to `evictCount` entries, never eternal ones. `evictCount` 0 disables it. An invalid `evictionPolicy` fails at the first eviction, not at creation.
- Config values are cast by the default's type with BoxLang's error text (`Can't cast [7.5] to a int.`). Unknown properties stay strings.
- `getOrSet` reads the key twice on a miss (two misses are counted) and a stored null counts as a miss. Never hold a cache borrow while a callback runs: the supplier may use the same cache.
- Values are stored by reference (`Rc<RootedValue>`). The server calls `share_caches_between_vms()` and then one process-wide cache holds `PortableValue` copies (`cache/portable.rs`; conversion in `bifs/cache.rs`). Both modes run the same code through the `CacheValue` trait. `MATCHBOX_CACHE_SHARED=1` turns the shared mode on for a script, which is how `cache_oracle_tests` runs every case a second time. Cases that depend on sharing objects (`14`, `15`) are listed in `NOT_SHARED`, and `tests/cache_oracle/shared/` holds what the shared mode prints instead (recorded from MatchBox, not BoxLang). Never hold a cache lock while a callback runs.

## The bx:cache component

`bifs/cache_component.rs`. The compiler turns a component tag into a call of `__mb_component`; that callback (`vm/component_runtime.rs`) runs the built-in `cache` component unless a module registers one of that name. Its cache keys are per tag (the body function's name) and are not BoxLang's (which contain the file path and a page id), so a case must never print them: print counts and `endsWith` checks. Component output goes to BoxLang's buffer, which is flushed after `println`, so a case that mixes both uses `writeOutput` for everything.

## Application caches

`this.caches` of an `Application.bx` creates `<app>:<cache>` caches (`application_start` in `bifs/cache.rs`, called by the CLI wrapper in `src/app_descriptor.rs` and by the server's `application.rs`). `cache()` reads the VM global `__mb_application_name` and prefers `<app>:<name>`. Cases that need an application live in `tests/cache_oracle/app/` next to their `Application.bx`.

## Events

The provider cannot announce events (that needs the VM), so it records `CacheEvent`s in order and the glue announces them once the call is done (`announce_cache_events`). Listeners in a case are closures registered with `boxRegisterInterceptor( fn, state )`. Print the sorted data keys of each event: BoxLang's struct order is a hash order. `clearQuiet` and `setQuiet`-style calls record nothing.

## The timed reap

BoxLang reaps from a timer thread. MatchBox reaps on use: `reap_if_due` runs at the start of every cache BIF and every method of a cache, stats or service object, on the VM's own thread, because a rooted value cannot be dropped from another thread. Oracle cases that sleep (`22_timed_reap`) pass because any later call sees the reap. Never print a `reapCount` that depends on how many ticks fit in a sleep.

## Stores that write entries down

`FileSystemStore` (`cache/fs_store.rs`) keeps one file per entry and needs a value that can be written down. The glue holds `Held::Copy(PortableValue)` for such a cache (`holds_copies()`), `Held::Ref` for the others, and `Persist` turns a value into bytes (postcard). Store methods that touch the disk return `Result`, and a damaged file reads as a miss. BoxLang's own recorded behavior includes its quirks: BoxLang's provider reads through the store's `getQuiet` and counts the hit on the copy it got, so a file or row entry never saves its hits, its last access time or a restarted lifetime (case `21` and `33`, recorded from BoxLang 1.20, where a store that keeps entries in memory keeps the count because it hands out the entry it holds). A read must not write: the cluster code reads a directory other processes are clearing (`tests/cache_file_store_race.rs`). `FileSystemStore.set` adds the file as `path` to the entry's metadata, so a store's `set` takes the entry by mutable reference.

`JDBCStore` (`cache/jdbc_store.rs`) is the same idea over any `DbDriver`: one row per entry (`objectKey` lower case, `objectValue` bytes, `hits`, `created`, `lastAccessed`, `timeout`, `lastAccessTimeout`, times in milliseconds), `get` does not write the counters back (BoxLang's `JDBCStore.get` does, but nothing in BoxLang calls it), `Dialect` picks the bytes column type per driver. It is only compiled with `bif-datasource`.

## Datasources in the oracle

Every case runs with the working directory `tests/cache_oracle/config`. Its `matchbox.toml` and `boxlang.json` both declare `jdbcoracle` (SQLite, each runtime its own file), so one script runs on both. BoxLang's `JDBCStore` only sees global datasources, not `this.datasources`. The recorded BoxLang is run with the `bx-sqlite` module installed in `~/.boxlang/modules/bx-sqlite` (download the zip from `downloads.ortussolutions.com/ortussolutions/boxlang-modules/bx-sqlite/<version>/`). Case 26 leaves out what BoxLang's JDBCStore does wrong on SQLite: it does not create the table (so the case does, with BoxLang's columns and `autoCreate: false`), it does not read `hits` back from the row, and eviction (`FETCH FIRST`) fails there. Live tests against PostgreSQL, MySQL, MariaDB and SQL Server are outside the oracle: set `MATCHBOX_TEST_<ENGINE>` (POSTGRESQL, MYSQL, MARIADB, MSSQL) to `host,port,database,user,password` and run `cargo test -p matchbox_vm --features bif-datasource --lib live_`.

## The service surface

`cacheService()` mirrors `ortus.boxlang.runtime.services.CacheService`. Read that class first when a method or event is missing: the methods and the events they announce are in the same file. `cache/service.rs` holds the registry (caches, and the custom providers `registerProvider` adds); the glue in `bifs/cache.rs` (`ServiceObject::dispatch`) announces the events. BoxLang takes a JVM class in `registerProvider`; MatchBox takes the name of a core provider, so that path has no oracle case and is covered by Rust unit tests. `replaceCache( name, cache )` registers the new cache under its own name. A script gets a cache it can register again by calling `shutdownCache` and then `setName()` on the object it kept. `service_shutdown` (called by the CLI after the script) announces `beforeCacheServiceShutdown` and `afterCacheServiceShutdown`; `afterCacheServiceStartup` is not announced because no script can hear it on BoxLang either. A shutdown prints in an order BoxLang does not fix (a parallel stream), so a case only listens to the two service events.

## systemCacheClear and BoxLang bugs found

`systemCacheClear()` is in `bifs/cache.rs` (`SYSTEM_CACHES`, `system_cache_clear_of`). BoxLang validates the name with a set, so its error lists the values in hash order: a case strips the list. When BoxLang looks wrong, report it and do not copy it. Known: `queryExecute` with a plain number as `cacheTimeout` throws a `ClassCastException` (the option is cast straight to `Duration`, while the BIF's doc says "timespan|seconds"). Cases use `createTimeSpan()`.

## Query caching

`queryExecute` stores cached results through `query_cache_*` in `bifs/cache.rs` (called from `bifs/datasource.rs`), so a cached query is an entry of the default cache or of the cache `cacheProvider` names. The default key is BoxLang's `BL_QUERY_` plus decimal hashes with no separator (`default_cache_key`); decode a key from BoxLang's output before changing it. A query is `PortableValue::Query` when the cache holds copies. Cases read the result details with `result: "r"`, because `getMetadata( query )` is not supported. Never pass a plain number as `cacheTimeout` to BoxLang: use `createTimeSpan()`.

## Shutting the services down

`CacheService::on_shutdown` removes every cache, so whatever calls `services::shutdown` must be the end of the process. The server's scheduler thread calls it only after `SchedulerHost::stop`: calling it earlier removed every shared cache (case `tests/server_cache.rs`). Test a change to a host by starting the real binary, not only in-process.

## Application caches in the runners

The CLI wrapper and the server call `application_start`. The Lambda runner calls it per invocation after `share_caches_between_vms()` (each invocation is a new VM), the ESP32 runner once in `run_application_start`. A runner needs `this.name` for the caches to exist.

## Recording without the SQLite module

`oracle.py` drops BoxLang's own log lines (`[WARN ]` and the like) from the output, so a missing `bx-sqlite` does not break `record`. Only case 26 needs the module; `verify` reports it as a difference when the module is missing.
