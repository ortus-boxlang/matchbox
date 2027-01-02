# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed
- **Compiled programs never contain source text**: `.bxb` files, module bundles, native binaries and web builds leave it out, and the documentation blocks of classes too unless you build with the new `--keep-documentation`. Annotations always stay. **Breaking:** `--strip-source` and `--keep-source` are removed, `getMetadata()` in a compiled program has no `documentation` by default, and programs and bundles must be rebuilt with this release. See [What a Compiled Program Contains](docs/getting-started/building.md#what-a-compiled-program-contains).
- **Annotations match BoxLang everywhere**: `@name( value )` works before properties and interfaces and is reported for functions, and arguments take annotations (`required string title hint="What to do" min=1`), as do function literals. `@title.hint( "What to do" )` before a function annotates its argument `title`, and `@title.since` in a documentation block describes it. Values keep their type (number, boolean, array, struct), several values are an array, names may have dots and dashes, and an expression reads as `<Runtime Expression>`. **Breaking:** `@name( value )` fails to compile for anything but a literal or a bare word, and with empty parentheses.
- **A closure keeps the object it was created in**: `this` and `variables` in a closure are those of the class instance (or the script) that created it, also when it is called as a member of a struct, of `arguments` or of another object. They were the caller's, so `arguments.callback()` lost the instance's `variables`. A method still belongs to the object it is called on, as in BoxLang.
- **`getMetadata()` of an object returns its class metadata**: the same struct as `$bx.meta`, as in BoxLang. It returned only the class name. **Breaking:** `functions` lists the methods written in the class, in source order, without the generated accessors.
- **Comparisons with boolean words match BoxLang**: `true`, `false`, `yes` and `no` (any case, surrounding space ignored) compare as booleans, so `false == "false"` and `"yes" == true` are now true. This covers `==`, `!=`, `eq`, `neq`, `<`, `<=`, `>`, `>=`, `switch`, `arrayFind()`, `arrayContains()`, `listFind()` and their `NoCase` forms. `arrayContains()` and `listFind()` also compare numbers by value. `===` is unchanged. **Breaking:** `==` on arrays and structs now compares elements as BoxLang does, with case and never across types, so `["a"] == ["A"]` and `[1] == ["1"]` are false.
- **`http()` is BoxLang's fluent HTTP client**: `http( url, [connectionTimeout], [redirect], [httpVersion], [proxyServer], [proxyPort], [proxyUser], [proxyPassword], [clientCert], [clientCertPassword] )` returns a request with every chained method of BoxLang's `BoxHttpRequest` (`post()`, `header()`, `jsonBody()`, `urlParam()`, `formField()`, `file()`, `withBasicAuth()`, `withNTLMAuth()`, `throwOnError()`, `asJSON()`, `outputDirectory()`, `withRetry()`, `onChunk()`, `onBinaryChunk()`, `sse()`, `onError()`, `onComplete()` and the rest), and `send()` returns BoxLang's result struct (`statusCode`, `statusText`, `fileContent`, `responseHeader`, `header`, `cookies` as a query, `errorDetail`, `executionTime`, `retryCount` and the other keys). `sendAsync()` returns a future. Requests share a pooled client per connection settings, with BoxLang's statistics, and announce `onHTTPRequest`, `onHTTPRawResponse`, `onHTTPResponse` and `onHTTPError`. `send()` waits without blocking other fibers. The browser build runs the same API on `fetch`, streaming included. `noProxy()`, `ipv4Only()`, `certInfo()` and `trustCertificate( sha256 )` stay as MatchBox-only methods. **Breaking:** the struct form `http( { url: ... } ).get()` is removed and fails with a message that points to the new calls, and a failed request returns a result with `statusCode` 408, 502 or 500 instead of throwing. See [HTTP Requests](docs/http.md) and [Differences from BoxLang](docs/differences-from-boxlang.md#http-client-api).
- **Queries are part of every build**: `queryNew()`, `queryAddRow()` and the other in-memory query functions, and the query type itself, no longer need the `bif-datasource` feature and work in the browser. Running SQL still does.
- **`hash( isFile = true )` hashes a file in chunks** (BL-2886, BoxLang BL-2885): `hash( input = path, algorithm = "SHA-256", isFile = true )` reads the file 64 KB at a time, so memory stays flat for a file of any size. `quick` and a missing path or folder are errors. **Breaking:** without `isFile`, a string is always hashed as text, as on the JVM. `hash()` used to hash the file when the string named one that existed, so the same script gave different hashes on the two runtimes.
- **`compress()` streams files**: zip, tar, gzip and bzip2 archives copy each file from disk in pieces instead of reading it whole, and tar archives are written straight to the destination instead of being built in memory. A 1 GB file now zips with about 37 MB of extra memory. The bytes are unchanged, `modified` archives included.
- **Regex patterns compile once**: `reFind`, `reReplace`, `reMatch` (and their `NoCase` forms) and every other BIF that builds a regex take it from one per-thread cache (`regex_cache`, 256 patterns). `reReplace` and `reMatch` compiled their pattern on every call. The fixed patterns the runtime needs (dates, `stringBind()`, `wrap()`, `slugify()`, `systemExecute()` arguments) are compiled once on first use. A script that runs many `reReplace` calls on a few patterns runs up to 28 times faster.
- **Data navigators follow BoxLang BL-2879**: `from()` returns a new navigator scoped from the current one (it changed the navigator and started at the root) and takes a path (`from( "a.b" )`); filters take `&&`, `||` and `!@.key`, and `!=` is the opposite of `==`; `get()` and `has()` with several keys stop at a value that is not a struct; `ifPresent()` passes the exact key's value; a JSON file that is not an object names the file in its error.
- **`dataNavigate( data, path )` is removed**: it was a MatchBox-only form. Use `dataNavigate( data ).get( path )`.
- **Faster startup and runs on desktop**: the VM's hot maps (BIF registry, variables scopes, struct layouts, JIT counters) hash with foldhash instead of SipHash, and the CLI and native runners use mimalloc as their allocator (the `mimalloc` feature, on by default; WASM and ESP32 keep their allocators). A class-heavy script runs about 10% fewer instructions and a hello world native binary starts in about 21 ms instead of 28. mimalloc commits its first arena up front, so peak memory is about 12 to 20 MB higher; `MIMALLOC_ARENA_EAGER_COMMIT=0` trades that back for page faults.
- **Faster native startup**: an instruction that reads a name finds its interned id in a per-program table after the first read, and a program's code and line table decode in one loop. A native bxtop binary starts in about 300 ms instead of 360. Module bundles use format version 3; rebuild them with `--build-module`.
- **The `server` scope has the keys of BoxLang's**: `boxlang` describes this MatchBox build and lists the loaded modules, `os` uses the JVM's spellings (`amd64`, `Mac OS X`) and adds `version`, `hostname` and `ipAddress`, and `separator`, `system` (`environment` and `properties`) and an empty `java` are new. `rust` describes the Rust build and the process. `os`, `separator`, `java`, `rust` and `system` cannot be reassigned. `getBoxVersionInfo()` reports the MatchBox version, build date and commit. See [Differences from BoxLang](docs/differences-from-boxlang.md#the-server-scope).
- **Faster calls, includes and key lookups**: a call skips the interceptor lookups while no listener is registered, `include` compiles a template once and again only when its text changes, and the string interner hashes with foldhash and remembers each spelling it has seen. A bxtop frame takes about 90 ms instead of 130.
- **`getTickCount( [unit] )` takes every BoxLang unit**: `nano` is a monotonic timer in nanoseconds (it returned milliseconds), `second` is epoch seconds, `milli` stays the default, and an unknown unit fails.
- **`--target` takes `native`, `wasi`, `wasm`, `js` or `esp32`**: a Rust target triple no longer selects an embedded runner (use `--target native --platform`; `--build-module` still takes a triple), and the `cross-compile` Cargo feature is gone. A macOS binary has no signature until it is signed (`matchbox` signs it ad hoc on a Mac).
- **`===` compares arrays and structs by value**, as in BoxLang: elements compare with case and never equal a value of another type, and struct keys ignore case and order. They compared by identity.
- **`arraySort()` is native**: sorting 2000 numbers or strings takes under a millisecond instead of about 250, and a comparator sort is four times faster. The default sort type is `textnocase` and an unknown sort type fails, as in BoxLang.
- **`runAsync()` is removed**: use `asyncRun()`.
- **A script ends when its main fiber ends**, dropping the threads and futures still running.
- **A busy loop no longer starves the other fibers**: the time slice check had its own counter, because sharing one with the instruction counter could skip it for some loop bodies.

### Added
- **Class metadata from the source**: `$bx.meta` has the documentation blocks, annotations, properties (with `inject` and any other annotation) and parameter types of a class and its parents. They were empty. See [Differences from BoxLang](docs/differences-from-boxlang.md).
- **The first word of a class file is an annotation**: `class singleton { }` in `Service.bx` is the class `Service` with the annotation `singleton`, as in BoxLang. It was a class named `singleton`.
- **`toString()` on numbers and booleans**: `( 5 ).toString()` and `true.toString()` work, as on strings.
- **Classes that create each other**: `new B()` in `A.bx` and `new A()` in `B.bx`, a class that creates itself, and a parent that creates its child compile and run. They failed with `Circular class reference`; a build script that expected this error now sees the build succeed.
- **Signing data with Ed25519** (BL-2884): `generateKeyPair( "Ed25519" )`, `signatureCreate( data, privateKey, [algorithm], [encoding] )` and `signatureVerify( data, signature, publicKey, [algorithm] )`, with the same names, arguments, key formats (PEM or Base64 DER) and error types as BoxLang's (BL-2883), so one script runs on both. Signatures match OpenSSL byte for byte. They are in the `bif-crypto` feature, on ed25519-dalek. MatchBox does not have Ed448 or the other `generateKeyPair()` algorithms (X25519, X448, RSA, EC) yet: they throw. See [Differences from BoxLang](docs/differences-from-boxlang.md#built-in-functions-bifs).
- **Data navigators**: `dataNavigate( data )` returns a navigator over a struct, a JSON string or a JSON file, as in BoxLang: `get()`, `has()`, `from()`, `getOrDefault()`, `getOrThrow()`, `getByKey()`, `hasByKey()`, `query()`, `isEmpty()`, `isPresent()`, `ifPresent()`, `ifPresentOrElse()` and the typed getters, with path expressions (`a.b[1]`, `[*]`, `[1:3]`, `..key`, `[?(@.key == value)]`). It follows BoxLang's code where the BoxLang docs differ. See [Differences from BoxLang](docs/differences-from-boxlang.md#data-navigators).
- **`extract()` honors `entryPaths`** for zip archives: one path or an array of paths, each an entry or a folder of entries. It was accepted and ignored.
- **Reproducible archives**: `compress()` adds entries in path order, and its new `modified` argument (a date, epoch milliseconds or an RFC 3339 string) gives every entry that time and fixed modes, with owner and group 0 in tar formats. The same files and the same `modified` give the same bytes for zip, tar, tgz and tbz2. A zip refuses a time before 1980. See [Differences from BoxLang](docs/differences-from-boxlang.md#built-in-functions-bifs).
- **Application settings default from the configuration**: `sessionManagement`, timeouts, `timezone`, `locale`, `defaultDatasource`, `queries` and `xml` of `boxlang.json` feed `getApplicationMetadata()` and the application, as in BoxLang. An unregistered default datasource no longer stops the application from starting. See [Application.bx](docs/application-bx.md).
- **Session scope**: `this.sessionManagement`, the `session` scope, `onSessionStart` and `onSessionEnd` for scripts, native binaries and the web server, with `sessionRotate()`, `sessionInvalidate()` and `sessionStartTime()`, as in BoxLang. A session has the keys `sessionId`, `jsessionID`, `timeCreated` and `lastVisit` everywhere, and the `cookie` scope of the first web request no longer holds the new session cookie. See [Application.bx](docs/application-bx.md).
- **`socketNew()`**: unix, TCP and UDP sockets behind one fluent object, with TLS for TCP (`verify`, `trust`, `clientCert`, `serverName`, `clientAuth`, `startTls()`), as in the BoxLang JVM (BL-2866). A call that waits lets the other fibers run. Sockets take handlers: `listen( fn )`, `onAccept()`, `onOpen()`, `onClose()`, `onError()`, `onLine()`, `onData()` and `onDatagram()`, logged to `socket.log`. The `bif-socket` feature is on by default. See [Sockets](docs/sockets.md).
- **Native builds for another platform**: `matchbox --target native --platform linux-aarch64` (also `linux-x86_64`, `macos-x86_64`, `macos-aarch64` and `windows-x86_64`), `--list-platforms`, and `--runner <file>` for a runner you downloaded. A `matchbox` embeds its own runner and downloads the others once, checked against the sha256 in the release's `version.json`. Releases publish the five runners. See [Native builds](docs/building-and-deploying/native-builds.md).
- **A payload that survives code signing**: a Windows program keeps its payload in the PE section `.mbpay` and a macOS program in the Mach-O segment `__MATCHBOX`, so `signtool` and `codesign` keep it. `matchbox --verify-payload <file>` checks it after signing.
- **`Application.bx` parity with BoxLang**: `this.mappings[ "/x" ] = path` (and any `this.a.b = 1` on a member that is not set yet), `this.classPaths` and `this.customComponentPaths`, `this.datasource` as the default datasource, `application.applicationName`, and `getApplicationMetadata()`. `onError` now runs after `onRequestEnd`, as on the JVM. `tests/application_oracle` holds BoxLang's recorded output. See [Application.bx](docs/application-bx.md).
- **Executable modules**: `matchbox module:<name> args` (or the bare name, `matchbox <name> args`) runs `ModuleConfig.main( args )` as `boxlang module:<name> args` does, and `matchbox --target native --module <dir> module:<name>` builds a binary that runs it. `ModuleConfig` is also instantiable like any module class.
- **Async parity with BoxLang**: the `thread` component (`run`, `join`, `terminate`, `sleep`, with the `attributes` and `thread` scopes), `asyncRun( fn, [executor] )`, `executorList()`, `executorShutdown()`, `executorStatus()`, `threadCurrent()` (with the Thread methods ColdBox uses), the timeouts of `orTimeout()` and `completeOnTimeout()` (they settled the future at once), the future methods `join()`, `thenAsync()`, `complete()`, `cancel()` and `get( timeout, [unit] )`, executor types, `threadNew()` attributes, `threadJoin()` timeouts and name lists, a working `threadTerminate()`, and `isThreadInterrupted()` without a name.
- **Interceptor parity with BoxLang**: `boxUnregisterInterceptor`, `boxRegisterInterceptionPoints`, `boxAnnounceAsync`, `boxRegisterRequestInterceptor` and `boxUnregisterRequestInterceptor`; the `global` and `request` pools; the `onBIFInvocation`, `postBIFInvocation`, `onBIFException`, `preTemplateInvoke`, `postTemplateInvoke`, `afterBoxClassCreation` and `afterBoxClassInit` events. `tests/interceptor_oracle` holds BoxLang's recorded output.
- **Scheduled tasks**: `bx:schedule`, the `scheduler*` functions and `ScheduledTask` objects, scheduler classes, cron and calendar helpers, graceful shutdown, and persisted tasks with encrypted credentials,, as in BoxLang.
- **Scheduler on every runtime**: native binaries and the web server start the scheduler, and `scheduler.log` records what it does.
- **Clustered tasks**: with `cluster.enabled`, a task runs on one node; `scheduler.clusterMode` is `eager` or `balanced`.
- **`matchbox schedule`** reports the scheduler configuration, the loaded schedulers and the persisted tasks.
- **Runtime services and lifecycle events**: BoxLang's service registry, an application service and a cluster service, and the `onConfigurationLoad`, `onRuntimeStart` and `onRuntimeShutdown` events.
- **BoxLang-compatible caches**: `cache()` and its providers, with `FileSystemStore` and `JDBCStore` (on every built-in driver and three more databases), BoxLang's built-in cache settings redefinable in `boxlang.json`, and `systemCacheClear()`.
- **Transactions**: `transaction { }`, `bx:transaction`, savepoints, `transactionCommit()` and friends, and `isInTransaction()`.
- **`bx:query`, `bx:queryParam` and `bx:dbInfo`** components.
- **`queryExecute()` takes `timeout`, `username` and `password`.**
- **Query, struct and array members of BoxLang's classes**, such as `swapRow()`, `insertQueryAt()`, `get()`, `put()` and `getKeys()`.
- **Ordered struct literals**: `[ "z": 1, a: 2 ]` keeps its key order, and `[:]` is an empty one.
- **`getFunctionList()`, `getMetadata()` of a function, `javaCast()`, `rustCast()` and `invoke( instance, name, [args] )`.**
- **`$bx` metadata and change listeners** on structs, arrays and class `variables` scopes, as on the JVM.
- **`boxRegisterInterceptor()`** registers a class instance, function or closure for named states.
- **Runtime home, `boxlang.json` and logging**: `~/.matchbox` (`--bx-home`), layered `boxlang.json` configuration, BoxLang-style loggers, `writeLog()` and `bx:log`.
- **`.env` loading**: `~/.matchbox.env` and `./.env` are read at startup and available through `getSystemSetting()`.
- **Module bundles**: `matchbox --build-module DIR --output greeter.bxb` compiles a module into one `.bxb` file to install after an app is built.
- **Module resources and run-time resources**: a `resources/` folder travels with the program or module and is read with `resourceRead()`, `resourceList()` and `resourceInfo()`.
- **Module-qualified class names**: `new models.Counter@mymodule()` and `import models.Counter@mymodule`.
- **Modules in WebAssembly**: the module runtime builds for `wasm32`, with `BoxLangVM.add_module()` in the browser.
- **Native builds pack their templates** (also Rust-fusion and WASI builds), so `include name;` works at run time; `box.json` can leave templates out.
- **Plugin SDK capabilities**: typed errors, struct options, dates, module settings, paths, whole numbers, types and collections.
- **Terminal UI**: a styled canvas with pictures, `imageDecode()`, raw terminal output, mouse motion with `tui.set_mouse_motion()`, native programs, and `bif-tui` in published builds. See `docs/tui.md`.
- **Release SBOM and checksums**: every release publishes a CycloneDX SBOM and a checksum for each file.
- Webroot static assets send an ETag and answer `If-None-Match` with 304.
- **`asyncAll()` and `asyncAny()`**, and futures keep the real exception for `onError()` and `exceptionally()`; `then()` and `onError()` return a new future, and `thenApply()` and `isCancelled()` exist.
- **`lock` takes real locks**: `name`, `scope`, `type`, `timeout` and `throwOnTimeout` work as in BoxLang, including `lock scope="application"` with an `Application.bx`.

### Changed
- **`getModuleList()` and `getModuleInfo()` records** have all 28 keys of BoxLang 1.20's, spelled as BoxLang spells them (`Id`, `webURL`).
- **`a.b = 1` creates `a` as a struct** when `a` is not set, as in BoxLang.
- **Queries follow BoxLang**: `q.col` reads the current row, an unknown column raises, a bare column name works inside `for ( row in query )`, and `queryExecute()` results, events and options (`this.queryOptions`, `this.queryTransformers`) have BoxLang's shape.
- **Query of queries** supports more SQL: `SELECT *`, `IN`, `BETWEEN`, `LIKE` sets, `||` and more functions.
- **Cached queries** are stored in the cache service, and a write no longer clears the query cache, as in BoxLang.
- **Decimal arithmetic** is exact for everyday values: `0.1 + 0.2` is `0.3`.
- **`createTimeSpan()`** returns a duration, as BoxLang's `java.time.Duration`.
- **Functions of a script are declared before it runs**, so a call can come before the `function`.
- **`include` and `expandPath()` resolve paths like BoxLang.**
- **Installed modules** are read from `MATCHBOX_HOME/modules/`, not `BOXLANG_HOME/modules/`.
- Each class is compiled and stored once, which shrinks native binaries. The bytecode format changed: rebuild `.bxb` files and native binaries.

### Fixed
- **A class that extends itself is always an error**: `class extends="Loop"` in `Loop.bx`, and classes that extend each other by a dotted name (`extends="lib.Other"`), fail with `Circular inheritance`. They were created without a parent.
- **`compress()` zips files of 4 GiB or more**: such a file is written as a ZIP64 entry. The zip writer stopped with "Large file option has not been set". Smaller files keep the plain entry.
- **An included template runs in the scopes of the code that includes it, whatever form its path has**, as in BoxLang. `include path;` with the path in a variable now reads the function's `arguments` and `local` variables, writes unscoped names to `local` and sees the class `variables`, like a literal `include "x.bxm";` (it failed with `The requested key [name] was not located in any scope`). This holds from source, in a native binary and in a `.bxb`.
- **A program `.bxb` built with modules packs its templates**, the views of its modules included, so a dynamic `include` finds them when the program runs from another folder (it failed with `Can only call functions`). See [Native builds](docs/building-and-deploying/native-builds.md#templates).
- **A module bundle carries its templates compiled**: `matchbox --build-module` compiles the module's `.bxm` files and its `.bxs` files that declare no class, keyed `/bxModules/<name>/<path>`, so an app that loads the bundle from its modules home includes them (it warned that they were not in the bundle, and the include failed with `Include file not found`). A template that does not compile fails the bundle build. Program and bundle formats change: rebuild `.bxb` files and bundles. See [Templates of modules](docs/building-and-deploying/native-builds.md#templates-of-modules).
- **A class static reached as `Class::name` takes assignment and `++`, `--`, `+=` and the other updates** (they failed with "Fused increment only supported on structs and instances" or "Member assignment only supported"), and the short name, the full name and `static` share one static scope, inside a module too.
- A failing program exits non-zero even while async or scheduled tasks are still running; it used to exit 0.
- Operator words (`and`, `eq`, ...), `static` and `include(` follow BoxLang's parsing, and `include`, `default`, `class` and the other soft keywords work as names.
- The `variables` scope answers the struct member functions and calls functions stored in it.
- Reading an undefined variable at the top of a script, a missing struct key, arithmetic on text, and `first()` or `last()` of an empty array raise errors, as in BoxLang.
- Runtime errors have BoxLang's types and wording (`Application`, `BoxCastException`).
- `queryAddRow()`, `queryAddColumn()`, the array functions and `structAppend()`, `structDelete()` and `structClear()` return what BoxLang's do.
- A struct lists its keys in BoxLang's order and keeps the casing of each key.
- `isDate()` and `parseDateTime()` read text like BoxLang, `int()` rounds down, and a null joins a string as nothing.
- Integers that outgrow 32 bits carry on instead of panicking or wrapping.
- `fileWrite( path, binary )` writes the bytes as they are.
- `break` and `continue` leave a `try` properly and run its `finally`.
- `break` out of a `for` loop and `var` inside a `switch` case no longer shift later locals; a counting `for` loop no longer leaves a value on the stack.
- `len()` counts characters, and `find()` returns character offsets.
- Unprefixed module mappings (`usePrefix: false`) resolve relative class names.
- The JIT no longer prints `[JIT]` diagnostics, and a panic prints `matchbox: internal error` instead of writing `panic_debug.txt`.

## [0.13.0] - 2026-11-10

### Added
- **Application.bx for scripts and classes**: an `Application.bx` in the same directory as the program now wraps the run, as in BoxLang on the JVM. `onApplicationStart()` runs once (only when `this.name` is set; `false` stops the run), then `onRequestStart( targetPage )` (`false` stops the run), the program (or the `main( args )` of a class), `onError( exception, "" )` for an uncaught error (`true` means handled, otherwise the error propagates), `onRequestEnd()` always, and `onApplicationEnd( application )` at the end. `onRequest` is not used for scripts and session hooks never fire. The Application class is created without calling `init()`. There is no `application` scope yet: the program gets a plain struct named `application`. Works in the interpreter and in native builds (the class is compiled in).
- **Mappings**: virtual paths such as `/models` that point to a directory, declared the way BoxLang on the JVM does: `this.mappings` in an `Application.bx` next to the program, or `mappings` in a `boxlang.json` in the working directory (`"shared": "${user-dir}/lib"`, or `{ "path": ..., "external": false }`). Application mappings override the global ones. Names get a leading and trailing slash. They resolve `new`, `import` and `extends` for class files, are read when the program is compiled, and the classes found through them are compiled in, so a native binary carries them. Not in this change: `createObject` through a mapping, `bx:application`, and mappings added at run time.
- `getCurrentTemplatePath()` returns the absolute path of the file whose code is running (it always returned an empty string).
- **Class as the program**: `matchbox Task.bx a b` (and a native build of `Task.bx`) instantiates the class and calls `main( args )`, like `boxlang Task.bx`. `args` is the array of the raw command line arguments after the file name (`["hola", "--many", "options=test"]`); `cliGetArgs()` works inside as usual. A class without `main` fails with `Class [X] does not have a main method to execute.`. A nameless `class { }` takes the file name.
### Fixed
- **Tree-shaking ignored class files**: a built-in (prelude) function used only inside a class or interface file loaded with `new`, `import` or `extends` was removed from the program (`Variable 'arraysort' not found` at run time), because tree-shaking looked at the entry file alone. The files a program loads are now part of the analysis.
- `break` and `continue` inside a `for ( x in list )` loop pop the loop's item (and index) slot like a normal iteration does. Before, a `break` in a for-in loop leaked that slot, and the next loop in the same function failed with `Internal VM error: iterator cursor is not a number`.
- Program output to a closed pipe (`matchbox script.bxs | head -1`, a native binary piped into `grep -q`) ends the process quietly with exit code 0 instead of panicking with `failed printing to stdout: Broken pipe`.
- The struct built-ins accept the `variables` scope. `structKeyExists( variables, key )`, `structGet`, `structKeyArray` and `structCount` returned false, null or an empty result (or raised) because `variables` is a scope object rather than a struct. In a class they now read the instance's variables; at script level `structKeyExists` and `structGet` read the script variables (`structKeyArray` and `structCount` of the script scope are not supported yet because its store is the VM globals, which also hold the built-ins).
- **Classes in other files**: `import models.Dog` and `new models.Dog()` looked for `models/Dog.bx[s]` relative to the working directory only, so a project built from any other directory failed with `Source file not found`. Dotted class and interface paths now also resolve against the directory of the entry script.
- **Cross-file inheritance**: a class whose `extends` parent lives in another file was bundled without its parent, so the VM could not find it (`Method init not found`, missing inherited methods). The parent chain is now loaded and defined before the child, at any depth.
- Native Fusion works with a prebuilt MatchBox. The generated build used to point `matchbox_vm` at `CARGO_MANIFEST_DIR/crates/matchbox-vm`, the source path of the machine that built MatchBox, so an `mvm`-installed release failed with `failed to read .../crates/matchbox-vm/Cargo.toml`. The `matchbox_vm` crate and the crates it depends on (and the workspace `Cargo.lock`) are now embedded in the `matchbox` binary at build time and written into the fusion build directory.
- Native Fusion programs get the same built-ins as a regular native build. The generated fusion project depended on `matchbox_vm` with no features, so a fusion binary had no `bif-io`, `bif-cli`, `bif-crypto` or `bif-http` (`CLIGetArgs()` was not callable, file I/O was missing). It now enables the features this MatchBox was built with, chosen the way `build.rs` chooses them for the matching runner stub (WASM targets leave out `bif-zip` and `jit`; ESP32 takes none). A fusion build without module programs also never recorded the command line, so `CLIGetArgs()` returned no arguments; it now does, like the other runner.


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
