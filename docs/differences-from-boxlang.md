# Differences from BoxLang (JVM)

MatchBox implements a **strict subset** of the BoxLang language. Code written for MatchBox will generally run unmodified on the main BoxLang JVM runtime. The reverse is not always true — JVM BoxLang has a much larger standard library, full Java interop, and additional language constructs that are not yet implemented in MatchBox.

This page documents the known differences so you can write portable code or understand why something that works on the JVM does not work in MatchBox.

---

## What Works the Same

The core language is fully compatible. These features behave identically in both runtimes:

- Variables, types, and operators
- String interpolation (`#variable#`)
- Control flow: `if`, `else if`, `else`, `for` loop, `for...in` loop
- Functions, closures, arrow functions, default arguments, type hints
- Arrays (1-indexed) and Structs (case-insensitive keys)
- Classes, inheritance (`extends`), implicit accessors (`accessors="true"`)
- Interfaces (including default implementations)
- `onMissingMethod` magic method
- Exception handling (`try`, `catch`, `finally`, `throw`)
- Async operations (`asyncRun`, `sleep`, `Future.get()`)
- Member method delegation to BIFs (e.g., `"hello".ucase()`)

---

## Executable Modules

[MatchBox](https://matchbox.boxlang.io) (RUST) runs a module's `main( args )` like `boxlang module:<name>` does on the JVM:

```bash
matchbox --module mods/sampleapp module:sampleapp a b --x
matchbox --module mods/sampleapp sampleapp a b --x   # the bare name works too
```

- The name is `box.json` `boxlang.moduleName`, else the folder name. `this.mapping` only sets the class path (`bxModules.<mapping>`).
- `configure()` and `onLoad()` run first. `main` gets an array with only the words after the module name. `-h`, `--help`, `-v` and `--version` reach `main` unchanged.
- A bare name that matches a loaded module wins over a file or folder of the same name. Words that are paths or script files are never taken for a module.
- The integer `main` returns is the exit code. Any other result exits 0. A throw, a module without `main` and an unknown module exit 1.
- `new bxModules.<name>.ModuleConfig()` works like any module class.
- Options such as `--module` and `--target` go before the module name; everything after it belongs to `main`.

**Different from the JVM:** `box.json` `boxlang.executable` is not read yet, so no launcher is generated. A native binary comes from `--target native` (see [Native Builds](building-and-deploying/native-builds.md#executable-modules)).

---

## Runtime & Environment

### No JVM Required

MatchBox is 100% JVM-independent. It does not use the JRE, load JARs, or run on the JVM in any form.

**Implication:** Any BoxLang feature that depends on the JVM — dynamic class loading, Java reflection, JMX, GroovyScript interop — is not available.

### No CFML / CFScript Compatibility Layer

The JVM BoxLang runtime includes extensive compatibility utilities for CFML. MatchBox does not include any CFML compatibility layer.

---

## Built-In Functions (BIFs)

The JVM BoxLang runtime ships with a very large standard library of BIFs covering strings, dates, arrays, structs, XML, JSON, database access, and more. MatchBox includes only a minimal prelude:

| BIF | MatchBox | BoxLang JVM |
| :--- | :--- | :--- |
| `println()` | ✅ | ✅ |
| `arrayLen()` | ✅ | ✅ |
| `arrayAppend()` | ✅ | ✅ |
| `arrayMap()` | ✅ | ✅ |
| `arrayToList()` | ✅ | ✅ |
| `abs()`, `min()`, `max()` | ✅ | ✅ |
| `asyncRun()`, `sleep()` | ✅ | ✅ |
| `http()` | ✅ Same fluent API; see [HTTP Client API](#http-client-api) | ✅ |
| Date / time functions | ❌ | ✅ |
| JSON encode / decode | ❌ | ✅ |
| File I/O BIFs | ❌ | ✅ |
| Database / query functions | ❌ | ✅ |
| Regular expressions | ❌ | ✅ |
| `createObject()` (Java) | ❌ | ✅ |
| `fileWrite()` of binary content | ✅ Writes the bytes | ✅ |
| `compress( ..., modified = date )` | ✅ MatchBox only: a reproducible archive. Entries are always in path order; `modified` gives every entry that time, fixed modes (0644, or 0755 for folders and executables) and, in tar formats, owner and group 0 | ❌ |
| `resourceRead()`, `resourceReadBinary()`, `resourceExists()`, `resourceInfo()`, `resourceList()` | ✅ MatchBox only: files packed with the program ([Resources](building-and-deploying/native-builds.md#resources)) | ❌ |
| `dataNavigate()` | ✅ Follows BoxLang's code, with the gaps in [Data navigators](#data-navigators) | ✅ |
| `generateKeyPair()`, `signatureCreate()`, `signatureVerify()` | ✅ Ed25519 only (`bif-crypto`); Ed448, and X25519, X448, RSA and EC key pairs, throw | ✅ |

> **Workaround:** Missing BIFs can often be implemented in pure BoxLang and placed in the `prelude.bxs` or a shared include file, or implemented as [Native Fusion](building-and-deploying/native-builds.md#native-fusion-rust-interop) Rust BIFs.

### Data navigators

`dataNavigate()` copies what BoxLang's `DataNavigator` code does (BoxLang `development` with BL-2879): `get( key, default )` reads two nested keys (use `getOrDefault()`), `from()` returns a new navigator scoped from the current one and takes a path, `get()` returns null for wildcards, slices and filters, and filters join conditions with `&&` and `||`. `tests/language_oracle/folders/data_navigator` holds BoxLang's recorded output. MatchBox differs here:

- Struct wildcards, recursive descent and the key list in the `getOrThrow()` message follow insertion order. BoxLang follows Java hash order for parsed JSON.
- Error messages name a struct `Struct` and an array `Array`. For values parsed from JSON, BoxLang names the Java classes (`StructMapWrapper`, `java.util.ArrayList`).
- `getAsKey()` returns a string, as MatchBox has no key type.
- Java `Map` and `Path` inputs do not exist in MatchBox.
- A malformed filter such as `[?]` is an error with a message. BoxLang throws a Java `StringIndexOutOfBoundsException`.

---

## HTTP Client API

`http()` has BoxLang's fluent API: the same arguments, every chained method of `BoxHttpRequest`, `send()` and `sendAsync()`, the same result struct, retries, streaming, callbacks, NTLM and the `onHTTPRequest`, `onHTTPRawResponse`, `onHTTPResponse` and `onHTTPError` events. See [HTTP Requests](http.md). Where MatchBox differs:

- **Java objects.** Callbacks and interceptor data get MatchBox objects where BoxLang passes Java ones. `httpClient` answers the statistics methods of `BoxHttpClient` and `newRequest()`. `httpRequest` answers `uri()`, `method()`, `headers()`, `version()` and `timeout()` of `java.net.http.HttpRequest`. `response` and `rawResponse` answer `statusCode()`, `headers()`, `version()`, `uri()`, `request()` and `body()` of `java.net.http.HttpResponse`. Other Java methods do not exist.
- **Exceptions.** `onError`, `ifFailed()` and `getException()` get a MatchBox exception whose `type` is the Java class BoxLang would throw (`java.net.http.HttpTimeoutException`, `java.net.ConnectException`, `javax.net.ssl.SSLHandshakeException`, `java.io.IOException`). Its message comes from the Rust TLS and HTTP stack, so the text after the class name in `errorDetail` differs from Java's.
- **`context()`** is not supported: it takes a Java `IBoxContext`, and MatchBox runs every callback in the calling code's context. It fails with a message.
- **Header names** in `responseHeader` and `header` are lowercase. The HTTP stack MatchBox uses does not keep the spelling a server sends over HTTP/1.1; struct keys are case-insensitive, so reads work the same.
- **HTTP/2 over plain HTTP.** Java tries an `h2c` upgrade on `http://` URLs with `HTTP/2`; MatchBox negotiates HTTP/2 over TLS only and uses HTTP/1.1 on `http://`, so `HTTP_Version` can be `HTTP/1.1` where BoxLang reports `HTTP/2`.
- **Two bodies.** Sending two bodies fails with `Cannot use a body httpparam with an existing http body`, without the Java body publisher BoxLang appends to the message.
- **Saved file names.** A file name taken from `Content-Disposition` or the URL keeps only its last path segment, so a response cannot write outside `outputDirectory()`. BoxLang uses the header's name as it is.
- **`certInfo()` refuses credentials** (`withBasicAuth()`, `withNTLMAuth()` or a user in the URL), because the server is not verified.
- **MatchBox-only options**: `noProxy()`, `ipv4Only()`, `certInfo()` and `trustCertificate( sha256 )`. BoxLang has no equivalent.
- **The struct form is gone**: `http( { url: ... } )` was MatchBox-only and now fails with a message that points to the chained calls.
- **In the browser**, `http()` runs on `fetch` and fails clearly for what `fetch` cannot do, such as `redirect = false`, proxies, client certificates, HTTP/1.1, NTLM and file uploads. `Set-Cookie` is never visible there and `HTTP_Version` is empty. See [HTTP Requests](http.md#in-the-browser).

---

## Java Interop

| Capability | MatchBox (Native) | MatchBox (WASM) | BoxLang JVM |
| :--- | :--- | :--- | :--- |
| `createObject("java", ...)` | ⚠️ Experimental JNI | ❌ | ✅ |
| Calling Java methods | ⚠️ Experimental JNI | ❌ | ✅ |
| Loading JARs at runtime | ❌ | ❌ | ✅ |
| Java generics / reflection | ❌ | ❌ | ✅ |

The experimental JNI bridge in native builds requires a compatible JDK installed on the target machine at runtime. It supports basic method invocation but does not handle generics, annotations, or dynamic class loading.

---

## Language Features Not Yet Implemented

These BoxLang language features exist in the JVM runtime but are not yet available in MatchBox:

| Feature | Status | Notes |
| :--- | :--- | :--- |
| `include` / `import` multi-file | ⚠️ Partial | `import` works for classes; `include` not fully supported |
| Switch / match statements | ❌ | Use `if/else if` chains |
| `cfhttp` / HTTP component syntax | ❌ | Use the [`http()` BIF](http.md) instead |
| Template / tag syntax (`.bxm`) | ⚠️ Partial | `bx:set`, `bx:output`, `bx:if`, `bx:loop`, `bx:switch`, `bx:try`, `bx:function` and `bx:include` work, and `matchbox-server` hosts `.bxm` apps. `bx:savecontent` and custom `<bx:_name />` components are not available yet |
| Query of Queries | ❌ | No database layer |
| Component (`cfc`) files | ❌ | Use `.bxs` class files |
| ORM / Hibernate | ❌ | No persistence layer |
| `writeDump()` / debugging | ❌ | Use `println()` |
| Full regex support | ❌ | Not yet implemented |

---

## Change Listeners and `$bx`

Every struct, array, class instance and class `variables` scope has a `$bx` metadata object, as on the JVM:
`value.$bx.meta`, `value.$bx.$class.getName()`, `value.$bx.getTarget()`,
`value.$bx.registerChangeListener( [key], listener )` and `value.$bx.removeChangeListener( key )`. The same
script runs on both runtimes. There is no `value.registerChangeListener()` shortcut, because BoxLang does not have one.

```javascript
data = {};
data.$bx.registerChangeListener( ( key, newValue, oldValue, target ) => newValue );
```

- Listeners work on **structs**, **arrays** and a class's **`variables` scope** (`variables.$bx.registerChangeListener( ... )`). `this`, class instances and queries are not supported (BoxLang does not support them either).
- One listener per key: registering again for the same key replaces it. A listener for the exact key wins over the catch-all listener, which is only the fallback.
- The listener receives the key as a plain string (a 1-based index for arrays), not a `Key` object, and its return value is stored. Class `variables` keys are lower case.
- Array listeners fire for `arrayAppend()`, `arrayPrepend()`, `arrayInsertAt()`, index assignment and `arrayDeleteAt()`, as on the JVM. `arrayClear()`, `arrayPop()` and other removals do not notify. `arrayDeleteAt()` notifies after the removal, with the element that moved into that index as the old value.
- A listener on a value does not see changes made inside a nested struct or array. Register listeners on the nested value too.
- A bare `x = 1` inside a class function is a local variable, as in BoxLang, so it does not fire the class listener. Use `variables.x = 1`.
- A value with a listener is kept alive for the lifetime of the VM.
- `$bx.$class` returns an object with `getName()`, `getSimpleName()` and `toString()` instead of a Java class.
- `$bx.meta` of a class instance, which `getMetadata( object )` returns too, has the BoxLang field names and values: `documentation` and `annotations` of the class, its `properties` and its `functions` with their parameters, and the parent class under `extends`. A compiled program has the documentation only when it was built with `--keep-documentation`. Annotations of classes, properties, functions and arguments have BoxLang's forms and values, including `@title.hint( "What to do" )` before a function for its argument `title`, with one addition: a bare value may have dots (`class target=app.models.User`). MatchBox reads the annotations of an interface but has no metadata for interfaces. It does not keep the source path, so `path` is an empty string.
- Other `$bx` types (functions, queries, ranges, sets, dates) are not implemented yet.

## Scoping Differences

The JVM BoxLang runtime supports the full scope chain: `application`, `session`, `request`, `cgi`, `url`, `form`, and `cookie` scopes. MatchBox is a standalone runtime with no web server and therefore does not provide these web-specific scopes.

Supported scopes in MatchBox:

| Scope | Description |
| :--- | :--- |
| `this` | Current component / class instance |
| `variables` | Component-private variable scope |
| `local` / `var` | Function-local variable scope |
| arguments | Function argument scope |

The `variables` scope is a struct, as in BoxLang: `variables.keyExists( "a" )`, `variables.count()`, `variables.each( fn )`, `variables[ "a" ]` and every other struct member function work on it, in a class and in a script. `this` is not a struct, in BoxLang or here, so `this.keyExists()` is an error. Difference: the script-level `variables` scope is backed by the VM's globals, so listing it (`keyArray()`, `count()`) also shows the prelude functions (built-ins written in BoxLang) that the program uses; the native built-ins and the `server` and `request` scopes are left out.

### The `server` scope

`server` has the keys of BoxLang's, filled in by MatchBox:

| Key | On MatchBox |
| :--- | :--- |
| `boxlang` | This MatchBox build: `version`, `buildDate`, `boxlangId` (the git commit), `codename` (empty), `compiler` (`matchbox`), `runtimeHome` (the MatchBox home), `cliMode`, `debugMode`, `jarMode` and `webMode`, and `modules`: each loaded module with the fields BoxLang lists. `getBoxVersionInfo()` reports the same build. |
| `cli` | `args`, `parsed`, `command` and `executionPath`, as in BoxLang. |
| `os` | `name`, `arch`, `archModel`, `version`, `hostname`, `ipAddress`, `macAddress` and `additionalinformation`, spelled as the JVM spells them (`amd64`, `Mac OS X`), so code that compares them works on both runtimes. |
| `separator` | The `file`, `path` and `line` separators. |
| `java` | Empty: there is no JVM. |
| `rust` | MatchBox's counterpart of `java`: `version` (of the Rust compiler), `target` (the Rust target triple), `archModel` (the Rust name of the CPU), `executionPath` and `pid`. Not in BoxLang. |
| `system` | `environment`, the environment variables, and `properties`: the JVM properties that mean something here (`file.separator`, `line.separator`, `os.arch`, `os.name`, `os.version`, `path.separator`, `user.dir`, `user.home`, `user.name`). Both are empty when `security.populateServerSystemScope` is false. |

`os`, `separator`, `java`, `rust` and `system` cannot be reassigned, with BoxLang's error. Differences in the values: `os.ipAddress` is the address of the interface that reaches the network (MatchBox does not wait on DNS for it), `os.macAddress` is empty, and on Windows `os.name` is `Windows` and `os.version` is empty.

---

## Type System

Both runtimes use dynamic typing, but the JVM runtime uses Java types under the hood and can interact with strongly-typed Java APIs. MatchBox uses its own value type system (`BxValue`) which covers:

- `null`
- `boolean`
- `number` (f64)
- `string`
- `array`
- `struct`
- `closure` / `function`
- `future`
- `class instance`

There is no `byte`, `int`, `long`, `Date`, `BigDecimal`, or other JVM-specific type in MatchBox.

---

## Concurrency Model

The JVM BoxLang runtime uses Java threads. MatchBox uses a **cooperative fiber scheduler** — a single-threaded event loop where `asyncRun` tasks yield via `sleep` or I/O, not via OS thread preemption.

**Practical implications:**

- The scheduler gives each fiber a short time slice and moves on at loop back-edges, so a busy loop does not starve the other fibers. Code that does not loop (one long native call, for example) still runs to its end before the others get a turn.
- The process ends when the main fiber of a script ends, with any thread or future still running, as a JVM process ends when its main thread dies. A web server keeps its background fibers running after a request ends.
- Executors (`executorNew()` and the types `cached`, `fixed`, `fork_join`, `scheduled`, `single`, `virtual` and `work_stealing`) are named handles. Every executor runs its work as fibers on the one scheduler, so `maxThreads` and the type change nothing. `executorStatus()` returns the name, type and shutdown flag only.
- You cannot use Java `synchronized` or `volatile` constructs — they do not exist in MatchBox.
- Concurrency overhead is extremely low compared to threads.
- `then()`, `thenApply()`, `onError()` and `exceptionally()` return a new future, as in BoxLang, which the scheduler settles on its next pass (a handler on a future that has already finished runs then, not at the call).
- `get()` on a failed future throws the original exception (BoxLang wraps it in `java.util.concurrent.ExecutionException`), and an `onError()` handler receives that exception (a struct with `type`, `message` and `getMessage()`), not a Java `CompletionException`.
- `get( timeout, [unit] )` waits for the timeout and throws when the future is still not done. `orTimeout( timeout, [unit] )` and `completeOnTimeout( value, timeout, [unit] )` start their clock when they are called and settle a future that is still pending at the deadline (with a `TimeoutException`, or with the value). Like on the JVM, the work behind the future is not stopped. The executor argument of `futureNew()`, `asyncRun()`, `asyncAll()` and `asyncAny()` is checked by name only (it must exist and not be shut down); all work runs on the one scheduler.
- A thread's record (`bxthread.name`) holds `name`, `status`, `priority`, `startTime` and, for a failed thread, `error`. `status` is refreshed when a thread function or `thread action="join"` looks at the thread, not when it ends. `endTime`, `elapsedTime` and `output` are not set.
- `threadCurrent()` returns an object, not a `java.lang.Thread`. It answers `getName()`, `threadId()`, `getState()`, `getPriority()`, `isAlive()`, `isDaemon()`, `isVirtual()`, `isInterrupted()`, `interrupted()` (reads and clears the flag), `interrupt()` and `join( [ms] )`, which covers what ColdBox calls on `java.lang.Thread.currentThread()`. `createObject( "java", "java.lang.Thread" )` is not mapped to it.

---

## Writing Portable Code

To maximize compatibility with the JVM BoxLang runtime:

1. **Avoid Java-specific BIFs** — don't use `createObject("java", ...)` or rely on JVM classes.
2. **Stick to core BIFs** — prefer functions that exist in both runtimes.
3. **Use `.bxs` for classes** — avoid `.cfc` or BL-template syntax.
4. **Test on both runtimes** — MatchBox uses a high-performance integration test suite; the JVM has its own.
5. **Keep scoping simple** — use `var` for locals and avoid web-specific scopes.

Code that follows these rules will run identically on both MatchBox and the JVM runtime.

---

## `getFunctionList()`

`getFunctionList()` returns the same shape as BoxLang's: an ordered struct keyed by function name, each value `{ module, className, namespace, arguments, isGlobal }` with `arguments` a struct of `{ validators, annotations, type, required, documentation, defaultValue }` per argument. It lists the functions this VM has, not BoxLang's 730: nothing is invented. The spelling of a function and of its arguments, the argument `type` and `required` come from a table of the BoxLang 1.20 functions (`crates/matchbox-vm/src/bifs/boxlang_functions.txt`, made by `boxlang_functions.bxs`) for the functions and arguments MatchBox has. What still differs:

| | BoxLang | MatchBox | Why |
| :--- | :--- | :--- | :--- |
| Which functions | every BIF of the JVM runtime (730 on 1.20) | the native BIFs registered in the VM (modules and plugins add theirs), and the built-ins written in BoxLang when the program mentions `getFunctionList` (see below). The program's own functions are not listed, as in BoxLang | a function BoxLang has and MatchBox does not is not an entry |
| Key spelling | `ArrayAppend` | `ArrayAppend` for a function BoxLang has; a function only MatchBox has keeps the lower-case name it is registered under | the table has no spelling for it |
| Argument names | as declared (`sortType`) | BoxLang's spelling for an argument BoxLang has under that name; only the arguments MatchBox declares are listed, so a BIF that lacks one of BoxLang's arguments lists fewer | an argument MatchBox does not accept is not listed |
| Argument `type` | declared (`numeric`, `modifiableArray`, ...) | BoxLang's for a matched argument; `any` for one only MatchBox has | MatchBox declares no parameter types |
| Argument `required` | declared | BoxLang's for a matched argument; "has no default" for one only MatchBox has | |
| `defaultValue` | BoxLang's default | MatchBox's own default (null when it has none) | the table keeps no defaults, and MatchBox's may differ |
| `validators`, `annotations`, `documentation` | filled | empty | MatchBox keeps no such metadata |
| `className` | the Java class (`ortus.boxlang.runtime.bifs.global.math.Abs`) | an empty string | a JVM class name would name something MatchBox does not have |
| `module` and `namespace` | `---` for a core function | `---` | |

**Built-ins written in BoxLang.** MatchBox writes part of the standard library in BoxLang (the prelude) and compiles into a program only the functions it uses (tree-shaking), so a running program cannot know the others. When the program mentions `getFunctionList` the compiler keeps all of them and records their names (`__mb_prelude_functions`), so they are listed. A program that reaches `getFunctionList` another way (`evaluate( "getFunctionList()" )`, a name built at run time) does not mention it, and lists only the native built-ins. The binary is a few kilobytes larger for such a program.
