# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- **BoxLang-compatible cache.** `cache()`, `cacheNames()`, `cacheProviders()`, `cacheFilter()` and `cacheService()` now work like BoxLang's instead of being stubs. `cache( name )` returns a provider with `get` (an `Attempt`), `getQuiet`, `getAsync`, `lookup`, `set` in all its forms (key, value, timeout, last access timeout, metadata, or a struct of values), `getOrSet`, `clear`, `clearAll`, `clearByPrefix`, `getKeys`, `getSize`, `getStats`, `clearStats`, `getConfig`, `getCachedObjectMetadata`, `getStoreMetadataReport`, `reap` and `shutdown`. Keys are case-insensitive, values are stored by reference, timeouts are in seconds (`0` is eternal), the defaults are 3600 and 1800, and eviction happens in `reap()` when the cache holds `maxObjects` entries. `cacheService()` creates, finds and shuts down named caches (`createCache`, `createCacheIfAbsent`, `createDefaultCache`, `getCache`, `hasCache`, `shutdownCache`, `clearAllCaches`, `reapAllCaches`, and more); `default`, `bxSessions`, `bxHttpClients`, `bxCodeSnippets` and `bxRegex` exist at startup. Eviction policies `LRU`, `LFU`, `FIFO`, `LIFO`, `MRU`, `MFU` and `Random`; key filters for wildcards, regular expressions and session prefixes; `ConcurrentStore` (also `ConcurrentSoftReferenceStore`, which behaves the same, with no soft references), `BlackHoleStore` and `FileSystemStore` (`objectStore: "FileSystemStore", directory: "..."`): one `<key>.cache` file per entry, keys written lower case with illegal file name characters as `%XX`, every read gives a fresh copy, hit counts and access times are written back, a damaged file reads as a miss, and `clearAll()` empties the whole directory. A file store holds plain data only (strings, numbers, booleans, dates, binary, arrays and structs of those); the file format is MatchBox's own, not BoxLang's, so the two cannot read each other's directories, and the entry metadata does not gain a `path` key. Not available in WebAssembly or on ESP32. The behavior is pinned to BoxLang by 19 scripts in `tests/cache_oracle` whose output was recorded from BoxLang; `cargo test --test cache_oracle_tests` runs them. `freeMemoryPercentageThreshold` reads the system's available memory on native builds (the `sysinfo` crate; WebAssembly and ESP32 have no reading yet, so it does nothing there). **The server shares one cache between all its applications and worker VMs.** There a cache holds copies of plain data (strings, numbers, booleans, dates, binary, and arrays and structs of those): `get` returns a fresh copy, a change made after `set` is not stored, and a function, an object or a native handle is rejected by `set` with a clear error. Everywhere else (the CLI, native binaries, WebAssembly, Lambda, ESP32) the cache keeps the very object, as BoxLang does. A cache reaps itself every `reapFrequency` seconds (default 120): the next use of the cache runs the reap, so an expired entry is gone before it can be read and eviction runs, and `shutdown()` stops it. A cache nobody uses keeps its expired entries until it is used again. The cache announces BoxLang's events to `boxRegisterInterceptor()` listeners and class interceptors: `afterCacheElementInsert`, `afterCacheElementUpdated`, `beforeCacheElementRemoved`, `afterCacheElementRemoved`, `afterCacheClearAll`, `afterCacheRegistration`, `beforeCacheShutdown`, `afterCacheShutdown`, `beforeCacheRemoval` and `afterCacheRemoval`, with the same data (`cache`, `key`, `entry`, `oldEntry`, `newEntry`, `cleared`, `filter`, `cacheService`, `cacheName`). A listener hears the events of one call once the call is done, in order. **Application caches**: an `Application.bx` with a `this.name` can declare `this.caches = { name: { provider: "BoxCache", properties: { ... } } }`. They are created with the application as `<name>:<cache>`, `cache( name )` looks there before the global caches (so `cache()` is `<name>:default`), and they are shut down when the application ends. Works for programs with an `Application.bx` next to them, for the web server, and for the Lambda runner (the caches are shared between invocations and hold copies of plain data, like the server's) and the ESP32 runner (one VM, the very objects). **`bx:cache`**: the component caches the output of its body (`bx:cache timespan="1" { ... }`, one entry per tag, `key` adds to it) or values, with `action` `cache`, `optimal`, `content`, `put`, `get`, `delete` and `flush`, and the attributes `key`, `id`, `value`, `name`, `cacheName`, `directory`, `timespan` and `idleTime` (days), `throwOnError`, `useCache` and `stripWhitespace`. `clientcache` and `servercache` fail as in BoxLang without a handler. Errors are `Application` exceptions and an unknown `action` a `BoxValidationException`, like BoxLang's. The component runtime is now set up in every VM, so components compile and run in plain scripts too. **The service surface**: `cacheService()` also has `registerCache( cache )`, `replaceCache( name, cache )`, `registerProvider( name, class )`, `removeProvider( name )` and `getProvider( name )`, with BoxLang's errors and events. `replaceCache` announces `beforeCacheReplacement` (`cacheService`, `oldCache`, `newCache`), shuts the old cache down with its usual events, and registers the new one under the new cache's own name, as BoxLang does. `createDefaultCache` now announces `afterCacheRegistration` too, and a cache object has `setName()`. BoxLang takes a JVM class in `registerProvider`; MatchBox has none, so the class is the name of a core provider (`BoxCacheProvider`) and the new name is another way to ask for it. Only providers added this way can be removed. The CLI announces `beforeCacheServiceShutdown` and `afterCacheServiceShutdown` after the last line of a script, shutting every cache down in between. `afterCacheServiceStartup` is not announced: BoxLang announces it before any script runs, so only module or configuration interceptors can hear it, and MatchBox has neither. Documented in matchbox-docs under Reference > Language > Caching. Design: `docs/design/cache-parity.md`.
- **`JDBCStore` and three more databases.** A cache can keep its entries in a datasource table (`objectStore: "JDBCStore", datasource, table` (default `boxlang_cache`), `autoCreate` (default true)), so processes and machines share one cache that survives restarts. It works on every built-in driver: SQLite, PostgreSQL and the new **MySQL** (`driver: "mysql"`), **MariaDB** (`"mariadb"`) and **SQL Server** (`"mssql"`) drivers, which read the settings, defaults and error messages of the Ortus modules `bx-mysql`, `bx-mariadb` and `bx-mssql`. Ports now default per driver (5432, 3306, 1433) and a missing `database` fails with the module's message; SQLite reads `memory:name` as a shared in-memory database and normalizes backslashes; `protocol` (client side load balancing and failover) is refused with a clear error; SQL Server takes `instanceName` and `trustServerCertificate`. A driver is picked by `datasource::drivers::create`, used by `datasourceRegister()` and `matchbox.toml`. `this.datasources` in an `Application.bx` registers datasources for the application, in the CLI wrapper and the server. SQLite BLOB columns are read as bytes instead of failing. The row format of `JDBCStore` is MatchBox's own, with BoxLang's columns. BoxLang's own `JDBCStore` does not create its table on SQLite and reports 0 hits from `getCachedObjectMetadata()`, so oracle case 26 pre-creates the table and leaves those out. The oracle now runs every case in `tests/cache_oracle/config`, where `matchbox.toml` and `boxlang.json` declare the `jdbcoracle` datasource (each runtime its own SQLite file). The SQL Server driver is covered by unit tests only; the MySQL and MariaDB driver and store have live tests (`MATCHBOX_TEST_MYSQL=host,port,database,user,password`). Design: `docs/design/jdbc-modules.md`.
- **`boxRegisterInterceptor( interceptor, states )`**: registers a class instance, or a function or closure for the named `states` (a closure needs at least one), as in BoxLang. Interceptors may now be functions; `boxAnnounce` calls them with the event data.
- Native objects can define how they print (`BxNativeObject::display_string`), and a method called on a native object runs inside the VM's exception scope, so an error thrown by a callback keeps its own message and type, as for a BIF.
- **Module bundles: install modules after an app is built.** `matchbox --build-module DIR --output greeter.bxb` compiles a module, the modules nested in its `modules/` folder (any depth) and, for a Rust-backed module, the prebuilt native library of `--target` into one sourceless `.bxb` file. A native app built with `--modules-home <path>` loads every `*.bxb` in that folder at startup, with the small runner and no compiler in the app. A relative path is taken from the user config folder (`XDG_CONFIG_HOME` or `~/.config`, `~/Library/Application Support`, `%APPDATA%`); `MATCHBOX_MODULES_HOME` replaces it at run time. A built-in module wins over an installed bundle of the same name; two installed bundles with the same module name, a damaged file, a bundle from another MatchBox version or one built for another target fail with a message that names the file; a source module folder in the home is skipped with a notice. A bundle is stripped of source text and build-machine paths (`--keep-source` keeps the source) and only loads in the MatchBox version that built it. A `.bxb` bundle inside another module's `modules/` folder is merged into that module's bundle. The internal names a module compiles to now come from its name, not its position, so separately built bundles never collide. `matchbox-server` also loads bundles from `MATCHBOX_HOME/modules/`. Documented in the matchbox-docs module pages.
- **Module resources**: a module's `resources/` folder travels with it (into an app build and into a bundle; `--no-resources` leaves it out) and is read with the module name, like a class: `resourceRead( "templates/hello.html@greeter" )`, also `resourceReadBinary`, `resourceExists` and `resourceList( "@greeter" )`. The program's own resources keep their plain paths. `--build-module` warns about files outside `resources/` that a bundle leaves out.
- **Modules in WebAssembly**: the module runtime (descriptors, BIFs, classes, components, lifecycle) now builds for `wasm32`. In the browser, `BoxLangVM.add_module( bytes )` adds a `.bxb` bundle before `load_bytecode`, and `unload_modules()` runs the shutdown hooks. The WASI runner loads the bundles in the folder named by `MATCHBOX_MODULES_HOME`. Native libraries cannot load in WebAssembly; a bundle that carries one is refused. `crates/matchbox-vm/tests/wasm/` holds scripts that run both under Node.
- **TUI**: `tui.set_mouse_motion( true )` makes `poll_event` report mouse motion as `{ type: "move", x, y }` (with or without a button held). Off by default, so existing loops see no change. Documented in `docs/tui.md`.
- **Resources**: files a program reads at run time travel with it. A `resources/` folder next to the program and each `--resources DIR` are read with `resourceRead( path )` (text), `resourceReadBinary( path )`, `resourceExists( path )` and `resourceList( [dir] )`. Run from source they come from disk; a native build packs them (raw, once) into the binary, which serves them from memory from any directory. The module bundle magic is now `MBMODS\0\x0E` (it holds the resources and the modules home); a native build without resources, modules or a modules home keeps the plain layout. Documented in `docs/building-and-deploying/native-builds.md` (Resources), `docs/getting-started/features-overview.md`, `building.md` (`--resources`) and `differences-from-boxlang.md`.
- `fileWrite( path, binary )` writes the bytes as they are, as BoxLang does (it wrote the binary's string form).

### Changed
- **Query of queries covers what BoxLang's does.** `SELECT *`, `alias.*` and `*` mixed with columns (also over a join), `IN ( list )`, `NOT IN`, `IN ( SELECT ... )`, `BETWEEN` and `NOT BETWEEN`, `LIKE` and `NOT LIKE` (`%`, `_` and `[a-c]` sets, case-insensitive; it matched any text that contained the pattern), `||` for concatenation, and list parameters in `IN ( ? )` now run. Added the functions `abs`, `ceiling`, `floor`, `sqrt`, `exp`, `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `mod`, `power`, `ltrim`, `rtrim`, `lcase`, `ucase`, `length`, `left`, `right`, `concat`, `coalesce`, `isnull`, and the aggregates `group_concat` and `string_agg` next to the existing `lower`, `upper`, `trim`, `count`, `sum`, `min`, `max` and `avg`. `ORDER BY` a column the select list does not have sorts by it (it was ignored), and a query that matches no row keeps its columns. `array.toList()` writes a null element as an empty entry, as BoxLang does. Cases 11 and 12 in `tests/query_oracle`. Closes #229.
- **More of `queryExecute` matches BoxLang.** A query of queries (`dbtype: "query"`) honours `returnType` (`array`, `struct` with `columnKey`), `transformer`, `result`, `maxRows` and the cache options like a datasource query does (it ignored them). `maxRows: 0` means no limit. `returnType: "struct"` with an unknown `columnKey` fails with BoxLang's message, and an unknown transformer name says `... not found in this.queryTransformers.`. The interceptor events `onQueryBuild` (a listener may rewrite `sql`), `preQueryExecute`, `postQueryExecute` and `onQueryExecuteError` are announced with BoxLang's data keys and order. A failed statement is an `Application` exception and a parameter that cannot be bound a `database` exception. `q.columnList`, `q.columnArray`, `q.columnNames` and `q.toArray()` work. A query read after `for ( row in q )` is back on its first row after `break`, `return` or an exception too, and nested loops over one query give the outer loop its row back (`INDEX_COLUMN` and `ITER_END` opcodes). `q.col[ 9 ]` on a row the query lacks, and `q.col` on an empty query, read as an empty string, as in BoxLang. `arrayLen( q["col"] )` and the other `array*` functions and `jsonSerialize` take the whole column when the first argument is bracket access, as BoxLang does. Five cases in `tests/query_oracle` pin this to BoxLang (`cargo test --features qoq --test query_oracle_tests`). Not yet: `SELECT *` and `IN ( ... )` in a query of queries, and the JVM-only keys of `result`; see `tests/query_oracle/README.md`.
- **`q.col` on a query reads the current row, like BoxLang.** It returned the whole column as an array, so `queryExecute( ... ).c` was an array where BoxLang gives the value. Now `q.a`, `q["a"]` and `q.a & ""` are the cell of the current row (the first row at rest, the loop row inside `for ( row in q )`), `isArray( q.a )` is false and `q.a.ucase()` calls the method on the cell. `q.a[ n ]` and `q["a"][ n ]` read row `n`, `q.a = v` writes the current row and `q.a[ n ] = v` writes row `n`. Get the array with `queryColumnData( q, "a" )` or `q.columnData( "a" )`. `q.currentRow` is 1 at rest (it was 0) and follows the loop row; New opcodes `MEMBER_REF` and `INDEX_REF` carry the column to the index; on anything but a query they act as `MEMBER` and `INDEX`, and the JIT compiles them the same. Bytecode with these opcodes needs this version. Design: `docs/design/query-column-reference.md`.
- **Installed modules now come from `MATCHBOX_HOME/modules/`, not `BOXLANG_HOME/modules/`.** CLI module discovery reads `MATCHBOX_HOME`; the webroot runtime and app server use the same variable and fall back to `~/.matchbox`. An unrelated BoxLang install on the same machine no longer injects modules into MatchBox.
- **Each class is compiled and stored once.** A class file was compiled again, and embedded in full, at every `new`, `extends` and "does it have `init`" check that named it, and again inside every class that used it. A program of about 200 classes that use each other (BxRig) produced a 220 MB native binary from 2.4 MB of source, needed 13.5 GB of memory to compile, and took 2.5 s to start. The compiler now keeps the classes and interfaces it compiled for the length of a compile (both tree-shaking passes share them), and bytecode writes a class in full the first time and as an index after that (`types::shared`: `Shared<T>`, `encode`, `decode`). The same program is now a 12 MB binary, compiles in 2 s with 0.4 GB, and starts in 45 ms. `--strip-source` keeps the sharing.
- The bytecode format changed: the native footer is `BOXLANG\x02` and the module bundle magic `MBMODS\0\x0C`. Rebuild `.bxb` files and native binaries with this version.
- A class file that instantiates itself while it is being compiled (`new lib.A()` inside `lib/A.bx`) now fails with `Circular class reference: ...` instead of overflowing the compiler's stack.

### Fixed
- A null joins a string as nothing, as in BoxLang: `"a" & nullValue()` is `"a"`, `"[#x#]"` with a null `x` is `"[]"`, and `toString( nullValue() )` is an empty string. They gave `"null"`.
- The JIT printed `[JIT] compiled hot fn name=... fn_id=...`, `[JIT] compiled ... loop ...`, `[JIT] calling compiled loop ...` and deopt lines to stderr on every run of a program with hot code, which corrupted TUIs (BxRig) and polluted output. All `[JIT]` diagnostics, including the compile-failure messages and the Cranelift IR dump, are now printed only when `MATCHBOX_JIT_TRACE` is set, and only to stderr. Documented in `docs/building-and-deploying/jit.md`.
- A counting `for` loop whose condition is `name < number` (for example `for ( i = 0; i < 2; i++ )` at script level, or `for ( var i = 0; i < n; i += 1 )` in a function) removed one extra value from the VM stack when it finished. Nested in a `for ( x in collection )` loop this crashed the VM with `index out of bounds` on the outer loop's next iteration; in a function it could shift the slot of a later local. The compiler now jumps over the guard's `POP` after every fused compare-and-jump loop exit, not only after `FOR_LOOP_STEP`.

### Added
- **Runtime home, `boxlang.json` and logs**, following the BoxLang CLI. MatchBox creates `~/.matchbox` (`--bx-home`, `MATCHBOX_HOME`) with `bin`, `classes`, `config`, `global`, `logs`, `lib` and `modules`, and seeds `config/boxlang.json`. Config layers merge, lowest first: the home file, `./boxlang.json` in the working directory, then `--bx-config` or `MATCHBOX_CONFIG`. `${matchbox-home}` (also `${boxlang-home}`) and `${user-dir}` expand in string values.
- **Logging**, modeled on BoxLang's `LoggingService`. The `logging` block (`logsDirectory`, `maxLogDays`, `maxFileSize`, `totalCapSize`, `rootLevel`, `defaultEncoder`, `loggers`) and `debugMode` are honored. Each logger has its own level, appender (`file` or `console`) and encoder, and writes `<logsDirectory>/<name>.log` with size rotation and age and total-size pruning. The runtime logs to `runtime.log`.
- **`writeLog()` and `bx:log`**: `writeLog( text, type="information", application=true, log="", file="" )` and `<bx:log text="" type="" log="" application="" />` write `[application] text` to the `application` log, a named log, or an absolute path. Types are `information`, `warning`, `error`, `fatal`, `debug` and `trace`. The level filter is the target log's level, as in BoxLang, so with the default `application` level of `WARN` an `information` entry is dropped. `writeLog()` used to do nothing.
- **`.env` loading**: `~/.matchbox.env` then `./.env` (project wins, file values win over the OS environment) are loaded at startup and read with `getSystemSetting()`. `--serve` also loads `<webroot>/.env`. Applies to the interpreter, the REPL, the server and native binaries.
- Webroot static assets now send a content-derived ETag and answer matching If-None-Match requests with 304 Not Modified.
- **Module-qualified class names**: `new models.Counter@mymodule()` and `import models.Counter@mymodule [as Alias]` find a class that lives in a module, as in BoxLang. The name resolves through the module's invocation path at run time, so it works from source, `.bxb` files and native binaries; an unknown module fails with `Module not loaded: <name>`. Documented in `docs/native-plugins.md`.
- **Plugin SDK: typed errors**: the additive `matchbox.errors.v1` capability. `Call::error_typed( api, type, message, detail )` makes a plugin function fail with an exception of the plugin's own type and detail (`catch ( TomlParseException e )`) instead of a generic `ExpressionException`, so a native backend raises the same exceptions as its JVM module. The VM gains `BxVM::raise_typed_exception`. Documented in `docs/native-plugins.md`.
- **Plugin SDK: struct options**: the additive `matchbox.structs.v1` capability. `Call::struct_new_with( ordered, case_sensitive )` creates a struct that keeps insertion order and/or key spelling, and `Call::struct_flags()` reads both flags, so a parser such as TOML or YAML returns structs that keep a file's key order and case as its JVM module does. Documented in `docs/native-plugins.md`.
- **Plugin SDK: dates and times**: the additive `matchbox.datetime.v1` capability. `Call::is_datetime()`, `Call::datetime_new( seconds, nanos, zone )` and `Call::datetime_get()` let a native plugin read and create datetime values (a UTC instant with an optional zone name), so a parser such as TOML or YAML returns real dates instead of strings. Documented in `docs/native-plugins.md`. The VM gains `BxVM::datetime_instant`.
- **Plugin SDK: module settings**: the additive `matchbox.settings.v1` capability. `Call::module_settings()` returns the live settings struct of the module that supplied the plugin, with `boxlang.json` overrides merged, so a native backend honors the same configuration as its JVM module. `plugins::load_module` loads a plugin on behalf of a module (`plugins::load` has none). Documented in `docs/native-plugins.md`.
- **Plugin SDK: paths**: the additive `matchbox.paths.v1` capability. `Call::expand_path()` resolves a path as `expandPath` does for the calling script (relative to its folder, through mappings, `/` as the application root), so a plugin's file functions find the same files as BoxLang code. Documented in `docs/native-plugins.md`.
- **Plugin SDK: whole numbers**: the additive `matchbox.integers.v1` capability. `Call::int_new()` returns a whole number that BoxLang shows as `5` (a number made with `number_new` is a decimal and shows as `5.0`), and `Call::integer()` reads one, accepting `5` and `5.0` and rejecting `2.5` or a string. Negotiated with `require_integers()`; ABI major 1 and the existing tables are unchanged.
- **Plugin SDK: types and collections**: two additive capabilities for native plugins, `matchbox.types.v1` (a value's kind, strict booleans) and `matchbox.collections.v1` (create, append to and read arrays, 0-based and bounds checked; read struct values by key and list the keys). Plugins can now take options structs and lists as arguments and return arrays, including nested ones such as pixel rows. New SDK helpers: `Call::kind`, `boolean`, `bool_new`, `array_new`, `array_push`, `array_len`, `array_get`, `struct_get` and `struct_keys`, with `require_types()` and `require_collections()`. ABI major 1 and the existing tables are unchanged. The SDK docs explain how to depend on it from this repository until it is published.
- **Terminal UI canvas** (`bif-tui`): `fill`, `text`, `gradient` and `border` draw styled text, gradients and bordered boxes in call order, with true-colour support (`#RRGGBB`, `#RGB`, `rgb(r,g,b)`) and an automatic 256-colour fallback when the terminal has no true colour; `render_to_string( width, height )` draws the frame into memory so a UI can be tested without a terminal. `poll_event` now reports key modifiers (`ctrl`, `alt`, `shift`), scroll and resize events; `Ctrl+c` and `Alt+x` arrive under those names (before, the modifier was dropped for characters). Widgets accept the same colours. The API is specified in `docs/tui.md`.
- **Pictures on the terminal UI canvas**: `image( x, y, width, height, path [, options] )` draws a PNG, JPEG, GIF or WebP file inside a rectangle of cells with `fit` (`contain` or `cover`) and `protocol` (`auto`, `kitty`, `halfblocks`) options, and returns `false` instead of failing for a missing or unreadable file. Half blocks (`▀`, two pixels per cell, true colour) work in every terminal and are what `render_to_string` returns; the Kitty graphics protocol (Kitty, Ghostty) draws at full resolution, sends each picture once and only re-places it when it changes. `image_support()` says which one `auto` uses, from the environment only (`MATCHBOX_TUI_IMAGES` overrides; tmux and screen use half blocks). Adds the `image` and `base64` crates to `matchbox_tui`. A bad picture returns `false` instead of failing: files larger than 20 MB or with more than 12 megapixels (read from the header) are refused before decoding (`MATCHBOX_TUI_IMAGE_MAX_BYTES`, `MATCHBOX_TUI_IMAGE_MAX_PIXELS`), failures are remembered per path, size and modification time, the caches are bounded, and decoding and drawing run under `catch_unwind` (effective only in builds that unwind; the release profile aborts on a panic). Documented in `docs/tui.md`.
- **Native programs can use the terminal UI**: the native runner stub includes the TUI classes when MatchBox is built with `bif-tui`. Native Fusion builds are unchanged.

### Changed
- **Each class is compiled and stored once.** A class file was compiled again, and embedded in full, at every `new`, `extends` and "does it have `init`" check that named it, and again inside every class that used it. A program of about 200 classes that use each other (BxRig) produced a 220 MB native binary from 2.4 MB of source, needed 13.5 GB of memory to compile, and took 2.5 s to start. The compiler now keeps the classes and interfaces it compiled for the length of a compile (both tree-shaking passes share them), and bytecode writes a class in full the first time and as an index after that (`types::shared`: `Shared<T>`, `encode`, `decode`). The same program is now a 12 MB binary, compiles in 2 s with 0.4 GB, and starts in 45 ms. `--strip-source` keeps the sharing.
- The bytecode format changed: the native footer is `BOXLANG\x02` and the module bundle magic `MBMODS\0\x0C`. Rebuild `.bxb` files and native binaries with this version.
- A class file that instantiates itself while it is being compiled (`new lib.A()` inside `lib/A.bx`) now fails with `Circular class reference: ...` instead of overflowing the compiler's stack.
- **Published stable and snapshot builds now include `bif-tui`.** The release workflow builds the CLI with `--features cross-compile,bif-tui` and the desktop native runner stubs with `bif-tui` (WASM/WASI stubs stay unchanged), and a CI probe asserts that `tui.TUI` is available. Snapshots can now compile programs that use the terminal UI.
- **Installed modules now come from `MATCHBOX_HOME/modules/`, not `BOXLANG_HOME/modules/`.** CLI module discovery reads `MATCHBOX_HOME`; the webroot runtime and app server use the same variable and fall back to `~/.matchbox`. An unrelated BoxLang install on the same machine no longer injects modules into MatchBox.
- **`expandPath` resolves like BoxLang.** A relative path starts in the folder of the file that calls it (it started in the working directory), `/` is the root mapping (the working directory unless a `/` mapping says otherwise), and the longest matching mapping from `boxlang.json` or `Application.bx` (`/mytest` matches `/mytest/x` but not `/mytestfoo`, case-insensitively) or a module (`/bxModules/<name>/`) resolves into its folder. An absolute path that exists, or sits under an existing top-level folder, is kept; an `onMissingMapping` interceptor may answer; anything else comes from the root. Symlinks are no longer resolved. The rules live in `matchbox_vm::paths` and the VM carries its mappings (`VM::set_path_mappings`, `BxVM::path_mappings`). A module bundle or native binary now stores the application's mappings, so rebuild them. Scripts that relied on `expandPath( "." )` being the working directory should use `expandPath( "/" )`.
- `--bx-config` and `--bx-home` are now implemented. A missing `--bx-config` file is an error.

### Added
- **Application.bx for scripts and classes**: an `Application.bx` in the same directory as the program now wraps the run, as in BoxLang on the JVM. `onApplicationStart()` runs once (only when `this.name` is set; `false` stops the run), then `onRequestStart( targetPage )` (`false` stops the run), the program (or the `main( args )` of a class), `onError( exception, "" )` for an uncaught error (`true` means handled, otherwise the error propagates), `onRequestEnd()` always, and `onApplicationEnd( application )` at the end. `onRequest` is not used for scripts and session hooks never fire. The Application class is created without calling `init()`. There is no `application` scope yet: the program gets a plain struct named `application`. Works in the interpreter and in native builds (the class is compiled in).
- **Mappings**: virtual paths such as `/models` that point to a directory, declared the way BoxLang on the JVM does: `this.mappings` in an `Application.bx` next to the program, or `mappings` in a `boxlang.json` in the working directory (`"shared": "${user-dir}/lib"`, or `{ "path": ..., "external": false }`). Application mappings override the global ones. Names get a leading and trailing slash. They resolve `new`, `import` and `extends` for class files, are read when the program is compiled, and the classes found through them are compiled in, so a native binary carries them. Not in this change: `createObject` through a mapping, `bx:application`, and mappings added at run time.
- `getCurrentTemplatePath()` returns the absolute path of the file whose code is running (it always returned an empty string).
- **Class as the program**: `matchbox Task.bx a b` (and a native build of `Task.bx`) instantiates the class and calls `main( args )`, like `boxlang Task.bx`. `args` is the array of the raw command line arguments after the file name (`["hola", "--many", "options=test"]`); `cliGetArgs()` works inside as usual. A class without `main` fails with `Class [X] does not have a main method to execute.`. A nameless `class { }` takes the file name.

### Fixed
- Native Fusion works with a prebuilt MatchBox. The generated build used to point `matchbox_vm` at `CARGO_MANIFEST_DIR/crates/matchbox-vm`, the source path of the machine that built MatchBox, so an `mvm`-installed release failed with `failed to read .../crates/matchbox-vm/Cargo.toml`. The `matchbox_vm` crate and the crates it depends on (and the workspace `Cargo.lock`) are now embedded in the `matchbox` binary at build time and written into the fusion build directory.
- The struct built-ins accept the `variables` scope. `structKeyExists( variables, key )`, `structGet`, `structKeyArray` and `structCount` returned false, null or an empty result (or raised) because `variables` is a scope object rather than a struct. In a class they now read the instance's variables; at script level `structKeyExists` and `structGet` read the script variables (`structKeyArray` and `structCount` of the script scope are not supported yet because its store is the VM globals, which also hold the built-ins).
- Native Fusion programs get the same built-ins as a regular native build. The generated fusion project depended on `matchbox_vm` with no features, so a fusion binary had no `bif-io`, `bif-cli`, `bif-crypto` or `bif-http` (`CLIGetArgs()` was not callable, file I/O was missing). It now enables the features this MatchBox was built with, chosen the way `build.rs` chooses them for the matching runner stub (WASM targets leave out `bif-zip` and `jit`; ESP32 takes none). A fusion build without module programs also never recorded the command line, so `CLIGetArgs()` returned no arguments; it now does, like the other runner.
- **Classes in other files**: `import models.Dog` and `new models.Dog()` looked for `models/Dog.bx[s]` relative to the working directory only, so a project built from any other directory failed with `Source file not found`. Dotted class and interface paths now also resolve against the directory of the entry script.
- **Cross-file inheritance**: a class whose `extends` parent lives in another file was bundled without its parent, so the VM could not find it (`Method init not found`, missing inherited methods). The parent chain is now loaded and defined before the child, at any depth.
### Added
- **Class as the program**: `matchbox Task.bx a b` (and a native build of `Task.bx`) instantiates the class and calls `main( args )`, like `boxlang Task.bx`. `args` is the array of the raw command line arguments after the file name (`["hola", "--many", "options=test"]`); `cliGetArgs()` works inside as usual. A class without `main` fails with `Class [X] does not have a main method to execute.`. A nameless `class { }` takes the file name.
### Fixed
- **Tree-shaking ignored class files**: a built-in (prelude) function used only inside a class or interface file loaded with `new`, `import` or `extends` was removed from the program (`Variable 'arraysort' not found` at run time), because tree-shaking looked at the entry file alone. The files a program loads are now part of the analysis.
- `break` and `continue` inside a `for ( x in list )` loop pop the loop's item (and index) slot like a normal iteration does. Before, a `break` in a for-in loop leaked that slot, and the next loop in the same function failed with `Internal VM error: iterator cursor is not a number`.
- Program output to a closed pipe (`matchbox script.bxs | head -1`, a native binary piped into `grep -q`) ends the process quietly with exit code 0 instead of panicking with `failed printing to stdout: Broken pipe`.
- `variables.name( args )` calls a function stored in the `variables` scope (script level or inside a class) instead of failing with `Method name not found on variables scope`.
- `var` declarations inside a `switch` case no longer shift the stack slots of the cases after them. Entering a later case used to read slots that did not exist: wrong values, or a Rust panic (`index out of bounds` in `bind_local`) that ended the process with exit code 101. A `switch` that ran its `default` body, or matched no case, left the switch value on the stack; that is fixed too.
- A panic prints `matchbox: internal error: <message>` and its location to stderr (and a backtrace with `RUST_BACKTRACE=1`). It used to write the details to `panic_debug.txt` in the current directory and print nothing, so a crash looked like a silent exit with code 101.
- **Struct keys keep their own casing.** The first spelling of a key name was shared by the whole program, so `{ mean: 2 }` printed as `{"Mean":2}` once anything (another struct, a function such as a `Mean` BIF) had used `Mean`. Each struct now keeps its keys spelled as written, as on the JVM, in literals, member and index assignment, JSON, spread and native plugins. Lookups are still case-insensitive, and updating an existing key keeps its first spelling.
- **Unprefixed module mappings**: with `this.mapping = { name: "plain", usePrefix: false }`, module classes resolved only as `plain.*`, while the module's invocation path stayed `bxModules.plain`, so relative interceptor and component class names (`interceptors.Probe`) failed to load. Classes now also resolve under the invocation path, as on the JVM.
- `break` out of a C-style `for ( var i = 1; ...; i++ )` loop left the loop variable on the stack, so every local declared after the loop in the same function was shifted: `var x = { a: 1 }; x.a` after such a loop failed with "Member access only supported on structs". The break now lands before the loop scope is closed, as it does for `for ... in` loops.
- A panic prints `matchbox: internal error: <message>` and its location to stderr (and a backtrace with `RUST_BACKTRACE=1`). It used to write the details to `panic_debug.txt` in the current directory and print nothing, so a crash looked like a silent exit with code 101.
- `var` declarations inside a `switch` case no longer shift the stack slots of the cases after them. Entering a later case used to read slots that did not exist: wrong values, or a Rust panic (`index out of bounds` in `bind_local`) that ended the process with exit code 101. A `switch` that ran its `default` body, or matched no case, left the switch value on the stack; that is fixed too.
- `variables.name( args )` calls a function stored in the `variables` scope (script level or inside a class) instead of failing with `Method name not found on variables scope`.
- `len()` (and `.len()`) of a string counted UTF-8 bytes, and `find()` / `findNoCase()` returned byte offsets; both now count characters, so `len("é")` is 1 and `find` agrees with `left`, `right` and `mid`. Layout code that pads text with box-drawing or accented characters no longer miscounts (or loops forever).
- **Tree-shaking ignored class files**: a built-in (prelude) function used only inside a class or interface file loaded with `new`, `import` or `extends` was removed from the program (`Variable 'arraysort' not found` at run time), because tree-shaking looked at the entry file alone. The files a program loads are now part of the analysis.
- `break` and `continue` inside a `for ( x in list )` loop pop the loop's item (and index) slot like a normal iteration does. Before, a `break` in a for-in loop leaked that slot, and the next loop in the same function failed with `Internal VM error: iterator cursor is not a number`.
- Program output to a closed pipe (`matchbox script.bxs | head -1`, a native binary piped into `grep -q`) ends the process quietly with exit code 0 instead of panicking with `failed printing to stdout: Broken pipe`.
- The struct built-ins accept the `variables` scope. `structKeyExists( variables, key )`, `structGet`, `structKeyArray` and `structCount` returned false, null or an empty result (or raised) because `variables` is a scope object rather than a struct. In a class they now read the instance's variables; at script level `structKeyExists` and `structGet` read the script variables (`structKeyArray` and `structCount` of the script scope are not supported yet because its store is the VM globals, which also hold the built-ins).
- **Classes in other files**: `import models.Dog` and `new models.Dog()` looked for `models/Dog.bx[s]` relative to the working directory only, so a project built from any other directory failed with `Source file not found`. Dotted class and interface paths now also resolve against the directory of the entry script.
- **Cross-file inheritance**: a class whose `extends` parent lives in another file was bundled without its parent, so the VM could not find it (`Method init not found`, missing inherited methods). The parent chain is now loaded and defined before the child, at any depth.
- Native Fusion works with a prebuilt MatchBox. The generated build used to point `matchbox_vm` at `CARGO_MANIFEST_DIR/crates/matchbox-vm`, the source path of the machine that built MatchBox, so an `mvm`-installed release failed with `failed to read .../crates/matchbox-vm/Cargo.toml`. The `matchbox_vm` crate and the crates it depends on (and the workspace `Cargo.lock`) are now embedded in the `matchbox` binary at build time and written into the fusion build directory.
- Native Fusion programs get the same built-ins as a regular native build. The generated fusion project depended on `matchbox_vm` with no features, so a fusion binary had no `bif-io`, `bif-cli`, `bif-crypto` or `bif-http` (`CLIGetArgs()` was not callable, file I/O was missing). It now enables the features this MatchBox was built with, chosen the way `build.rs` chooses them for the matching runner stub (WASM targets leave out `bif-zip` and `jit`; ESP32 takes none). A fusion build without module programs also never recorded the command line, so `CLIGetArgs()` returned no arguments; it now does, like the other runner.

## [0.13.0] - 2026-11-10

## [0.12.0] - 2026-10-22

### Added
- **Routed host helpers**: `app.every()` schedules bounded, coalesced callbacks; strict `getHTTPContent(true,true)` preserves JSON key casing and rejects duplicate/trailing documents; `getHTTPHeaderCount()` exposes repeated fields; `web.secureEquals()` provides timing-safe token comparison.
- **Native routed application lifetime**: Installed modules and HTTP/WebSocket state persist in one thread-owned runtime. `app.worker(script[, onComplete])` runs bounded, single-flight BoxLang jobs in a separate module-aware VM and publishes JSON results without blocking HTTP. Routed middleware authorizes WebSocket requests before upgrade; body, connection, frame and outbound queues are bounded.
- **HTML Encoding**: Added `encodeForHTML()` and its `htmlEditFormat()` alias, matching BoxLang JVM output.
- **SQLite Datasources**: Register SQLite databases programmatically or through minimal `matchbox.toml` datasource configuration.
- **Inline CLI Execution**: Execute source with `--eval` or `-e`, including prelude functions and source-located diagnostics.

### Changed
- `dateFormat`, `timeFormat` and `dateTimeFormat` now mirror BoxLang's `DateTimeFormat` BIF: masks are Java `DateTimeFormatter` patterns (case sensitive, `mm` is minutes, `MM` is month, invalid letters and repeat counts raise Java's errors), with Java's default masks, named masks (`short`, `medium`, `long`, `full`, `iso`, `iso8601`, `odbc`, `javascript`, `epoch`, `epochms`), `timezone` and `locale` arguments and English, German, Spanish, French, Italian, Portuguese, Dutch, Russian, Japanese and Chinese locale text. Locales without bundled data fall back to `en_US`; named regions other than UTC/GMT use MatchBox's fixed-offset zone table (no tz database).
- `createDateTime` and `createDate` accept every argument as optional, like BoxLang (`createDateTime( 2024, 3, 5, 14, 7, 9 )` works, no arguments returns now).

### Fixed
- Persistent routed/module callbacks load the standard library, class variables proxies retain their GC owner and mark writes dirty, synchronous worker callbacks honor sleep deadlines, and response header names are normalized before replacement. Native server VM threads use 8 MiB stacks for installed-module startup.
- **WASM time traps**: The VM scheduler and `getTickCount()` now use `web_time` clocks; synchronous scheduler waits poll instead of calling unsupported `std::thread::sleep` in WASM builds.
- `<bx:switch>` evaluates its `expression`, runs only the matching `<bx:case>` (no fall-through, `value` with `delimiters` matches any listed item) and `<bx:defaultcase>` only when nothing matches; text after the switch is kept (`#93`).
- `super.method( args )` works in class methods: it calls the parent class implementation with `this` bound to the current instance, across any depth of inheritance and inside closures. Named arguments are not supported with `super`.
- `new Child()` calls `init()` inherited from a parent class when `Child` defines none (the compiler only looked at the class itself).
- `--target wasi` works again: the WASI runner stub lost its embed region in an earlier refactor, so packaging always failed with "WASI stub is missing the BOXLANG_EMBED sentinel". `--target wasm` produced an invalid module (a custom section written without its header) that no runtime could load; it is now the same as `--target wasi`. The docs said `--target wasm` was browser oriented; use `--target js` for the browser.
- Native Fusion reads `native/Cargo.toml`: its `[dependencies]` are added to the generated build (relative `path` dependencies are resolved against `native/`), as the Native Fusion guide already described. Redeclaring a crate the build provides (`matchbox_vm`, `postcard`, `bincode`, `anyhow`) is an error.
- Java interop (`bif-jni`): methods and constructors are chosen by their parameter types, not just argument count (`sb.append( 2 )`, `String.valueOf( 5 )`), static methods work on `createObject( "java", ... )` references (`Math.max( 1, 2 )`, `Integer.parseInt( "42" )`), and Java exceptions report their class and message.
- `for ( row in query )` iterates the rows of a query (it failed with "Iteration only supported for arrays and structs"). A BIF that is compiled out now says which build feature provides it, and the QoQ error names the `qoq` feature.
- Member functions that map to existing BIFs now resolve: struct `keyArray`, `keyList`, `valueArray`, `filter`, `map`, `reduce`, `some`, `every`, `none`, `delete`, `insert`, `update`, `clear`, `copy`, `sort`, `findValue`, `hash`; string `listToArray`, `listPrepend`, `listInsertAt`, `listSetAt`, `listReduce`, `jsonDeserialize`, `toBase64`, `toBinary`, `yesNoFormat` and other list/string members; array `join`, `findNoCase`, `isDefined`; number `max`, `min`, `formatBaseN`; date `hash`; future `isDone`.
- Script `lock name="x" timeout=n { ... }` blocks parse and run their body (a lock never contends in the single-threaded VM). Script `thread { ... }` now parses and reports "The thread component is not supported yet in MatchBox" instead of a struct-literal parse error.
- Labeled loops: `outer: for ( ... )` with `continue outer` / `break outer` (also `while` and `do`) now work like BoxLang. Labels were parsed and silently ignored, so `continue outer` only continued the inner loop.
- The `mod` operator (`7 mod 3`) and unary `not` (`not x`) now parse, like BoxLang. `mod` stays usable as an identifier.
- `private` class methods are enforced: calling one from outside the class (or an unrelated class) throws, while calls from the class, its subclasses and its closures keep working.
- Class properties generate `getX()`/`setX()` by default (`accessors=false` opts out), generated setters return the instance so calls chain, and `obj.name` / `obj.name = v` use the accessors when there is no such field, as in BoxLang.
- `<bx:include template="...">` includes the named template instead of an empty path (`#93`).
- `class extends=Base implements=Speaker` (and `extends:Base`) accept an unquoted class name like BoxLang; only the quoted form parsed before.
- Script-level `variables` is now the same store as bare variables (`variables.k = 1; k` and `j = 2; variables.j` work), and CLI scripts and class methods have a `request` scope.
- CLI argument handling now follows BoxLang's `BoxRunner` and `CLIGetArgs`: options only count before the script file, everything after it goes to the script (`matchbox app.bxs -v` runs the script with `-v`), `-h`/`--help`/`-v`/`--version` are global only as the sole argument, unknown options fall through like BoxLang, and `cliGetArgs()` parses `--opt=value`, `--!opt`/`--no-opt`, `-o=value`, `-abc` and quoted values exactly like BoxLang (a value is never taken from the next token) and keeps the first script argument. **Breaking:** put MatchBox options before the file (`matchbox --target esp32 --chip esp32s3 --flash app.bxs`); the documentation is updated, and the old `--` separator is no longer special. Adds BoxLang's runtime flags: `--bx-debug`, `--bx-code <code>`, `--bx-printAST` (file, `--bx-code` or stdin) are implemented, `--bx-config`/`--bx-home` are accepted (never reach the script) with a warning that MatchBox ignores them, `--bx-transpile` is rejected clearly; and the `server.cli` scope (`args`, `parsed`, `executionPath`, `command`) with `server.boxlang.cliMode`.
- `<bx:loop>` works: `from`/`to`/`step`/`index` counting loops, `array`, `list`, `collection` and `condition` loops no longer run forever or print `null` (`#93`).
- Security: ESP32 firmware no longer ships default Wi-Fi credentials. Without `MATCHBOX_ESP32_WIFI_SSID` / `MATCHBOX_ESP32_WIFI_PASSWORD` at build time Wi-Fi stays off and the boot log says so (the credentials that were in the source should be considered public).
- Destructuring rest elements (`[ a, ...rest ] = arr`, `{ a, ...others } = struct`) are now assigned instead of silently dropped.
- `arraySlice` now follows BoxLang: `start` defaults to 1, `length` is a count (0 or omitted means to the end, negative trims from the end) and a negative `start` counts from the end.
- Calling a function without a `required` argument now throws `Required argument [a] is missing for function [f]` (type `Application`) like BoxLang, instead of silently passing null.
- Tree-shaking no longer drops prelude functions that are only reached through member calls (`[3,1,2].sort()`, `.first()`, `.reverse()`, `.sum()`, ... failed with "BIF arraysort not found" outside `--no-shaking`).
- Removed prelude copies of `abs`, `min`, `max`, `arrayIsEmpty`, `arrayPrepend`, `arrayContains` and `arrayContainsNoCase` that shadowed the native BIFs depending on tree-shaking; `arrayPrepend` now returns the array and `arrayContains` is case-sensitive for arrays and case-aware for sets.
- Closures at script level can now see the `for ( n in ... )` loop variable (and index) instead of failing with "Variable 'n' not found"; assignments to the loop variable in the body are shared with closures.
- `future.get()` inside a native callback (`map`, `filter`, ...) no longer hangs: the nested callback now lets other fibers run while it waits.
- Array members `map`, `each`, `filter`, `reduce`, `some`, `every` and `none` no longer use the Set helpers: `map` kept only unique results, and callbacks now receive `(value, index, array)` (`(accumulator, value, index, array)` for `reduce`) like BoxLang.
- `variables.n++` / `++variables.n` inside classes and scripts no longer fail with "Fused increment only supported on structs and instances", and prefix `++`/`--` now accept member targets such as `++s.n`.
- `new C()` now evaluates to the instance when `init()` returns nothing or `null`, and to the returned value otherwise, matching BoxLang.
- Tree-shaking no longer drops prelude functions that are only reached through member calls (`[3,1,2].sort()`, `.first()`, `.reverse()`, `.sum()`, ... failed with "BIF arraysort not found" outside `--no-shaking`).
- Removed prelude copies of `abs`, `min`, `max`, `arrayIsEmpty`, `arrayPrepend`, `arrayContains` and `arrayContainsNoCase` that shadowed the native BIFs depending on tree-shaking; `arrayPrepend` now returns the array and `arrayContains` is case-sensitive for arrays and case-aware for sets.
- Corrected the native fusion documentation example that used the nonexistent `BxValue::new_string`; strings are returned with `BxValue::new_ptr( vm.string_new( text ) )`.

### Documentation
- Documented which BIF groups exist in WASM builds: `hash()` needs the `bif-crypto` feature, `http()` is not usable in the browser.

## [0.11.0] - 2026-10-02

### Added
- **Expanded BoxLang Compatibility**: Added hundreds of BIFs across arrays, structs, strings, lists, queries, sets, binary operations, encryption, conversion, decision, formatting, i18n, filesystem, JDBC, cache, system, temporal, XML, ZIP, and stream APIs.
- **Compatibility Transfer Suite**: Added more than 500 black-box tests transferred from the BoxLang JVM implementation, including operators, scopes, casters, runtime types, and global BIFs.
- **Async Runtime APIs**: Added futures, executors, thread lifecycle functions, and async collection helpers.
- **Watcher Lifecycle**: Added watcher registration, lookup, start, stop, restart, shutdown, and filesystem event dispatch.
- **System Integration**: Added native process execution, YAML deserialization, system metadata helpers, SOAP client compatibility, and raw CLI key input.
- **ESP32 HID and Web Control**: Added USB keyboard and mouse BIFs, browser-based HID controls, application configuration, diagnostics, and ESP32 examples.

### Changed
- Publish one full CLI per platform and Linux amd64/arm64 Docker images built from the same binaries.
- Follow a minor-release/development-snapshot cycle with versioned S3 downloads, evergreen channels, build metadata, and SHA-256 checksums.
- **Non-blocking HTTP**: HTTP requests now use native futures so other fibers can continue running while requests are in flight; HTTP support is enabled by default.
- **Prelude Performance**: Replaced quadratic sorting and deduplication paths with O(n log n) sorting and O(n) uniqueness checks.
- **ESP32 Memory Use**: Shared compiled route data and reduced route and HTTP caches to lower embedded memory pressure.
- **Runtime Isolation**: Watcher registries are now scoped to each VM instead of process-global state.
- **Runtime Reliability**: System output streams now flush after writes and garbage collection thresholds are configurable.

### Fixed
- Included MatchBox's default IO, HTTP, crypto, and CLI BIFs in standalone runner stubs.
- Corrected `getTempDirectory()` to preserve either path separator on every host, including Windows paths returned with `/`.
- Corrected BoxLang string parsing so backslashes remain literal and doubled quote delimiters produce one quote.
- Isolated seeded random number generators and locale settings per VM so parallel scripts cannot interfere with one another.
- Corrected BoxLang operator, tokenizer, temporal, filesystem, and cross-target compatibility behavior.
- Normalized rooted and contracted paths across platforms, validated file access modes consistently, and made watcher event path tests platform-independent.
- Added a tracked SOAP WSDL fixture so tests no longer depend on an external BoxLang checkout.
- Improved compiler and runtime error messages with more accurate source locations and context.
- Fixed ESP32 USB HID behavior and reduced route execution memory overhead.

## [0.5.0] - 2026-03-18

### Added
- **Built-in Web Server**: Integrated a high-performance native web server based on Axum and Tokio directly into the CLI.
- **BoxLang Markup (BXM)**: New `.bxm` template support with a pluggable transpiler that converts markup into high-speed VM bytecode.
- **Web Scopes**: Automatic injection of `url`, `form`, `cookie`, `session`, and `cgi` scopes for web requests.
- **Integrated Web CLI**: New CLI flags: `--serve`, `--port`, `--host`, and `--webroot` for instant web hosting.
- **Output Buffering**: Added request-level output buffering to the VM and a new `writeOutput()` BIF.
- **Easy Install Scripts**: One-liner installation scripts for Linux, macOS (bash), and Windows (PowerShell).
- **Multiple Release Variants**: CI now produces "Fat" (all-in-one), "Slim" (no stubs), and "Server" (headless runtime) binaries.
- **Module System**: Dynamic module discovery from `matchbox.toml` and `--module` CLI flags; new `ModuleInfo` struct encapsulating module metadata.
- **Native Module Support**: Load native Rust `.so` modules and auto-register exported BIFs without boilerplate.
- **Module Settings**: Settings support in module lifecycle hooks for configurable modules.
- **Cranelift JIT Compilation (Tier-1 & Tier-2)**: Initial JIT backend using Cranelift. Tier-1 eliminates dead-code in empty loops; Tier-2 translates numeric loop bodies to Cranelift SSA IR.
- **JIT Type Guards and Deoptimization**: Type-checked JIT paths that fall back to the interpreter on type mismatch.
- **JIT Tier-3 — Array Iteration**: `ArrayIterJitFn` for JIT-compiled numeric array iteration.
- **JIT Tier-3 — Struct Inline Caching**: Per-site polymorphic shape-based caching for struct property access within JIT-compiled code, with deoptimization support.
- **JIT Hot Function Compilation and OSR**: Persistent profiling counters across quanta, fast-path execution for hot functions, and On-Stack Replacement (OSR) for long-running loops.
- **JIT Tier-4 — Leaf Function Calls**: JIT compilation for call sites targeting leaf functions.
- **JIT Shape ID and Property Loading**: Struct property access via JIT using shape IDs and inline caches.
- **JIT String Concatenation**: JIT-compiled string concatenation via `jit_concat`.
- **JIT Enabled by Default**: JIT compilation is now active by default; no extra flag required.
- **File System BIFs**: `directoryExists`, `directoryCreate`, `directoryDelete`, `directoryList`, `fileExists`, `fileDelete`, `fileMove`, `fileCopy`, `fileInfo`, `fileCreateSymlink`, `fileSetExecutable`, `fileRead`, `fileWrite`.
- **HTTP BIF**: `httpRequest` supporting GET, POST, PUT, and DELETE methods.
- **JSON BIFs**: `jsonSerialize` and `jsonDeserialize` for encoding and decoding JSON data.
- **Cryptography BIF**: `hash` for SHA-256 hashing.
- **String BIFs**: `trim`, `listToArray`, `indexOf`, and `chr`.
- **ESP32 Firmware Support**: New `matchbox-esp32-runner` crate; CLI flags `--flash`, `--full-flash`, and `--chip` for building and flashing bytecode to ESP32 devices; watch mode for live updates during development.
- **Web WASM Target**: Stub management extended to support browser/web WASM targets alongside the existing WASM container target.
- **Elvis Operator (`?:`)**: Null-coalescing Elvis operator for concise null checks.
- **Safe Member Access (`?.`)**: Null-safe chained member access operator.
- **`while` Loop**: Full `while` loop support in the parser and compiler.
- **`switch` Statement**: `switch`/`case` statement with `break` support.

### Changed
- **Weakly Typed Math**: The `ADD` opcode now automatically converts strings to numbers if possible, matching BoxLang behavior.
- **Escaped Quote Support**: Strings now support BoxLang-style escaping using double-quotes (`""` and `''`).
- **Flat Function Representation**: Refactored `Chunk` and VM to use a flat, string-keyed function model instead of nested chunks; `CallFrame` now carries a direct chunk reference for improved dispatch.
- **Watch Mode**: Platform-specific process handling for more reliable live-reload behavior on Linux, macOS, and Windows.

### Fixed
- Fixed literal hash (`#`) parsing issues in `bxm` templates by implementing `##` escaping.
- ESP32 binary production logic and serial port handling in watch mode.
- ESP32 Docker image tagging and `Reflect.set` index usage.
- Set `RUSTUP_HOME` and `CARGO_HOME` correctly in ESP32 build environment.
- Regression in `LOCAL_JUMP_IF_NE_CONST` optimization and return propagation.

## [0.3.0] - 2026-03-09

### Added
- **System BIFs**: Added `createUUID()`, `createGUID()`, and `getSystemSetting()`.
- **CLI BIFs**: Added `cliGetArgs()` (structured parsing), `cliRead()`, `cliConfirm()`, `cliClear()`, and `cliExit()`.
- **Expanded Array Library**: 20+ new BIFs including `arraySort`, `arrayFindNoCase`, `arrayAvg`, `arraySum`, `arrayUnique`, etc.
- **Expanded Struct Library**: 15+ new BIFs including `structAppend`, `structMap`, `structFilter`, `structSort`, `structKeyExists`, etc.
- **Math BIFs**: `abs`, `min`, and `max`.
- **`rust:` Imports**: Support for importing native Rust modules and classes using `import rust:path.to.Module`.
- **MatchBox Macros**: New `matchbox-macros` crate for zero-boilerplate Rust-to-BoxLang interop (automatic BIF and Class registration).
- **Polymorphic Inline Caches (PIC)**: Enhanced member access performance with support for multiple shapes per call site.
- **Generational Garbage Collection**: Improved GC performance with young/old generation separation and optimized allocation strategies.
- **String Interning**: Added a global string interner for deduplicating identifiers and property names, reducing memory overhead.
- **Fiber Scheduling**: Implemented timeslice-based quantum management and priority handling for concurrent tasks.
- **Logical Operators**: `||`, `&&`, and unary `!` (with short-circuit evaluation).
- **Ternary Operator**: `condition ? trueValue : falseValue` expressions, nestable.
- **`continue` Statement**: Skip to the next iteration in both `for` and `for-in` loops.
- **Sparse Array Assignment**: Assigning to an out-of-bounds array index auto-grows the array, filling gaps with `null`. Reading beyond the end also returns `null` instead of throwing.
- **`--output <path>` CLI flag**: Override the output file path when compiling a script.
- **`--strip-source` CLI flag**: Strip embedded source text from compiled `.bxb` output for smaller binaries (~35% reduction).
- **JS Interop (WASM target)**: `JsHandle`-based host function bridge (`matchbox_js_host`) for DOM and JS API access from scripts.

### Changed
- **Flat u32 Bytecode**: Refactored the entire VM to use a high-performance flat u32 opcode encoding.
- **Optimized Loop Handling**: Added specialized `FOR_LOOP_STEP` opcodes for faster iteration.
- **Generic `len()`**: The `len()` BIF now natively supports Arrays, Structs, and Strings.

### Fixed
- Fixed critical stack management bug in `CALL` where passing too many arguments caused a subtraction overflow.
- Enabled string comparison support in `GREATER` and `LESS` opcodes to allow sorting strings in prelude functions.
- Fixed deserialized function chunks causing an index-out-of-bounds panic in the VM.
- Fixed source text being duplicated into every function/method sub-chunk at compile time.
- `continue` now works correctly inside `for-in` loops.

## [0.2.0] - 2026-03-07

### Added
- **BoxLang-Authored Prelude**: Standard BIFs (e.g., `arrayMap`, `structEach`, `arrayFilter`, `isEmpty`) are now implemented in BoxLang, reducing core VM size.
- **Tree-Shaking Compiler**: Automated dependency analysis to exclude unused prelude functions from standalone binaries.
- **Cross-Compilation Support**: Embedded runner stubs for Linux, macOS, and Windows into "fat" CLI binaries via the `cross-compile` Cargo feature.
- **Multi-Stage CI**: Refactored GitHub Actions to natively build stubs on each OS and aggregate them into single distribution binaries.
- **Namespaced Function Attributes**: Support for `@matchbox-keep` to explicitly preserve symbols from tree-shaking.
- **New CLI Flags**:
  - `--keep <symbols>`: Manually preserve BIFs in the final binary.
  - `--no-shaking`: Disable tree-shaking to include the full prelude.
  - `--no-std-lib`: Completely exclude the standard library.
- **Java Interop**: Implemented dynamic JNI reflection bridge for automatic Java method discovery and invocation.
- **Asynchronous Execution**: Implemented `runAsync` BIF and VM-level fiber spawning.
- **Documentation**: Added comprehensive documentation structure in `/docs`.

### Changed
- Migrated multiple BIFs (Math, Array, Struct) from Rust implementations to the BoxLang prelude.
- Refactored `build.rs` to support pre-existing stub injection and multi-target compilation.
- Unified bytecode serialization to `u32` for better cross-platform compatibility.

### Fixed
- Fixed specialized integer math opcodes (`OpAddInt`, `OpSubInt`, `OpMulInt`) to correctly handle float-backed constants.
- Resolved grammar conflict between classic for-loop initialization and optional semicolons.
- Fixed case-insensitivity in member method resolution (e.g., `.toUpperCase()` correctly maps to `ucase`).

## [0.1.0] - 2026-03-07

### Added
- Portable runner stubs architecture for ultra-lean standalone native binaries.
- Cargo Workspace refactoring: separated `matchbox-vm`, `matchbox-compiler`, and `matchbox-runner`.
- Class inheritance support via `extends` attribute.
- Implicit accessors support (`accessors="true"`) for class properties.
- Optional type hints and access modifiers for functions and parameters.
- Default arguments support for function parameters.
- Interfaces with support for abstract methods, default implementations, and multiple implementation.
- `onMissingMethod` magic method for dynamic method interception in classes.
- Semantic `.onError()` member method for asynchronous Futures.
- Multi-target Native Fusion (Hybrid builds for Native, WASM, and JS).
- Persistent `BoxLangVM` for WASM with dynamic `call()` support.
- Automated JavaScript module generation via `--target js`.
- Member method delegation to BIFs (e.g., `"foo".ucase()`).
- High-performance integration testing macro.
- GitHub Actions for automated multi-platform builds.
- Tracing Mark-and-Sweep Garbage Collector.
- Hidden Classes (Shapes) and Monomorphic Inline Caches for performance.

### Changed
- Renamed project from `bx-rust` to `MatchBox`.
- Refactored binary into a library/binary hybrid.
- Updated GitHub workflows to support workspace building.

### Fixed
- Fixed critical stack management bug in `OpInvoke`.
- Fixed parser panic on empty anonymous function parameters.
- Fixed case-insensitive function lookup in WASM/JS bridge.
- Fixed greedy parsing issue in function declarations.
- Fixed various WASM runtime errors.
- Object lifetime issues in JNI bridge for release builds.
