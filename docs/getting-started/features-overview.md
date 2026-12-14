# Features Overview

MatchBox supports the core BoxLang language. This page covers each major feature group with brief examples. For a full language reference, see the [BoxLang documentation](https://boxlang.io/docs).

---

## Variables & Types

Variables are dynamically typed and can be assigned without declaration.

```boxlang
name   = "Jacob"          // String
age    = 30               // Number
active = true             // Boolean
score  = 9.5              // Number (float)
```

Use `var` for block-scoped variables inside functions:

```boxlang
function example() {
    var count = 0   // scoped to this function
    count = count + 1
    return count
}
```

Most keywords are ordinary names where a name goes, as in BoxLang. `var include = 1;`, `function f( class, default )`, `default = 2;`, `s.include`, `{ if : 1 }` and `catch ( any catch )` all work, and `include "x.bxs";` is still the include statement. The operator words are function names too (`function and( a ) { ... }` and `and( 1 )`; as an operator `a and b` is unchanged), `static` is a variable outside a class (inside a class it is the static scope), and `include( "x.bxs" )` is a call to a function named `include`, which fails unless you define one, as in BoxLang. Only `true`, `false`, `null`, `new` and `return` cannot be a parameter or variable name, and `not` cannot be called as `not()`.

---

## Operators

| Category | Operators |
| :--- | :--- |
| Arithmetic | `+`, `-`, `*`, `/`, `%` |
| Comparison | `==`, `!=`, `<`, `>`, `<=`, `>=` |
| Logical | `&&`, `\|\|`, `!` |
| String concat | `&` |
| Increment / Decrement | `++`, `--` |

```boxlang
result = (10 + 5) * 2          // 30
greeting = "Hello" & ", " & name  // String concatenation
```

---

## Strings & Interpolation

MatchBox supports BoxLang-style `#variable#` interpolation inside double-quoted strings:

```boxlang
city = "Austin"
println("Welcome to #city#!")         // Welcome to Austin!
println("1 + 1 = #(1 + 1)#")         // 1 + 1 = 2
```

---

## Control Flow

### If / Else

```boxlang
score = 85

if (score >= 90) {
    println("A")
} else if (score >= 80) {
    println("B")
} else {
    println("C or below")
}
```

### For Loop

```boxlang
for (i = 1; i <= 5; i++) {
    println(i)
}
```

### For-In Loop

```boxlang
colors = ["red", "green", "blue"]

for (color in colors) {
    println(color)
}
```

For-in also works on structs, iterating over keys:

```boxlang
user = { name: "Jacob", age: 30 }

for (key in user) {
    println(key & " = " & user[key])
}
```

### Break & Continue

Use `continue` to skip the rest of the current iteration and move to the next. Both `for` and `for-in` loops support it.

```boxlang
for (i = 1; i <= 5; i++) {
    if (i == 3) { continue }   // skip 3
    println(i)                  // prints 1, 2, 4, 5
}
```

### Ternary Operator

The ternary `?:` operator is a compact one-line `if/else` that evaluates to a value:

```boxlang
label = (score >= 90) ? "Pass" : "Fail"

// Nestable
grade = (score >= 90) ? "A" : (score >= 80) ? "B" : "C"
```

---

## Functions

### Basic Functions

```boxlang
function add(a, b) {
    return a + b
}

println(add(3, 4))   // 7
```

### Default Arguments

```boxlang
function greet(name = "World", greeting = "Hello") {
    return greeting & ", " & name & "!"
}

println(greet())            // Hello, World!
println(greet("Jacob"))     // Hello, Jacob!
```

### Required Arguments & Type Hints

```boxlang
public string function greet(required string name) {
    return "Hello, " & name
}

private numeric function add(numeric a, numeric b) {
    return a + b
}
```

### Arrow Functions (Lambdas)

```boxlang
double   = (x)    => x * 2
add      = (x, y) => x + y
sayHello = ()     => println("Hello!")
```

### Closures

```boxlang
function makeCounter() {
    count = 0
    return () => {
        count = count + 1
        return count
    }
}

counter = makeCounter()
println(counter())   // 1
println(counter())   // 2
```

---

## Arrays

Arrays are 1-indexed and can contain mixed types.

```boxlang
fruits = ["apple", "banana", "cherry"]

println(fruits[1])              // apple
arrayAppend(fruits, "date")
println(len(fruits))            // 4

// Iteration
for (fruit in fruits) {
    println(fruit)
}
```

### Sparse Array Assignment

Arrays auto-grow when you assign to an index beyond their current length. Gaps are filled with `null`.

```boxlang
records = []
records[1] = "first"    // array is now ["first"]
records[3] = "third"    // array is now ["first", null, "third"]

println(len(records))   // 3
println(records[2])     // (null — the gap)
```

Reading beyond the end of an array also returns `null` rather than throwing an error.

### Common Array BIFs

| BIF | Description |
| :--- | :--- |
| `arrayLen(arr)` | Number of elements |
| `arrayAppend(arr, val)` | Append a value |
| `arrayMap(arr, fn)` | Map over elements |
| `arrayToList(arr, delim)` | Join as delimited string |

---

## Structs

Structs are key-value maps. Keys are case-insensitive.

```boxlang
user = {
    name: "Jacob",
    age:  30,
    active: true
}

println(user.name)      // Jacob
println(user["AGE"])    // 30 (case-insensitive)

user.email = "jacob@example.com"   // add a key
```

---

## Classes & Objects

### Defining a Class

```boxlang
class Person {
    property name
    property age

    function init(name, age) {
        this.name = name
        this.age  = age
        return this
    }

    function greet() {
        return "Hi, I'm " & this.name
    }
}

p = new Person()
p.init("Jacob", 30)
println(p.greet())    // Hi, I'm Jacob
```

### Implicit Accessors

When `accessors="true"` is set on the class, MatchBox auto-generates `getX()` and `setX()` methods for every `property`:

```boxlang
class Product accessors="true" {
    property name
    property price
}

p = new Product()
p.setName("Widget")
p.setPrice(9.99)
println(p.getName())   // Widget
```

### Inheritance

```boxlang
class Animal {
    function speak() { return "..." }
}

class Dog extends="Animal" {
    function speak() { return "Woof!" }
}

d = new Dog()
println(d.speak())    // Woof!
```

### onMissingMethod

Intercept calls to methods that don't exist, enabling dynamic dispatch patterns:

```boxlang
class DynamicModel {
    function onMissingMethod(methodName, args) {
        println("Called: " & methodName)
        return "dynamic_result"
    }
}

model = new DynamicModel()
model.findUserByName("Jacob")   // Called: findUserByName
```

---

## Interfaces

Interfaces define a contract. A class that `implements` an interface must provide all of its abstract methods.

```boxlang
interface IGreetable {
    function greet(name);
}

class Person implements="IGreetable" {
    function greet(name) {
        println("Hello, " & name)
    }
}
```

Interfaces can also provide default method implementations (trait-like behaviour):

```boxlang
interface ISpeakable {
    function speak() {
        println("I can speak!")
    }
}

class Person implements="ISpeakable" {
    // speak() inherited from the interface default
}
```

---

## Exception Handling

```boxlang
try {
    throw "Something went wrong!"
} catch (e) {
    println("Caught: " & e)
} finally {
    println("Always runs")
}
```

Division by zero automatically throws:

```boxlang
try {
    result = 10 / 0
} catch (e) {
    println("Error: " & e)
}
```

---

## Async / Concurrency

MatchBox includes a cooperative fiber scheduler. Use `asyncRun` to execute work concurrently:

```boxlang
future = asyncRun(() => {
    sleep(100)
    return "done"
})

result = future.get()
println(result)   // done
```

Chain `.onError()` (or `.exceptionally()`) for async error handling. The handler receives the exception, and what it returns becomes the value of the future:

```boxlang
future = asyncRun(() => {
    throw( type = "AsyncException", message = "async error" )
})
.onError((e) => "Caught async error: " & e.message)

println(future.get())   // Caught async error: async error
```

Use `asyncAll()` to run several futures or functions together and `asyncAny()` to take the first result:

```boxlang
all = asyncAll([
    () => { sleep(100); return "a" },
    () => { sleep(50); return "b" }
]).get()                       // ["a", "b"], in input order

first = asyncAny([
    () => { sleep(100); return "slow" },
    () => { sleep(50); return "fast" }
]).get()                       // "fast"
```

Both take an array of futures (from `futureNew()` or `asyncRun()`) and functions, and an optional executor name that must exist. They return a future at once; `get()` waits. If an input fails, `asyncAll()` fails with that error and `asyncAny()` fails when the first input to finish failed. An empty array gives `[]` (`asyncAll`) or `null` (`asyncAny`). A value that is not a future or a function raises `Invalid future type: <type>. Expected BoxFuture, CompletableFuture, or Function`.

Future methods: `get( [timeout], [unit] )`, `join()`, `getOrDefault()`, `joinOrDefault()`, `isDone()`, `isCancelled()`, `isCompletedExceptionally()`, `complete()`, `completeExceptionally()`, `cancel()`, `completeOnTimeout()`, `orTimeout()`, `then()` / `thenApply()` / `thenAsync()`, `onError()` / `exceptionally()` and `getAsAttempt()`.

Executors are named: `executorNew( name, type, [maxThreads] )`, `executorGet()`, `executorHas()`, `executorList()`, `executorStatus( [name] )`, `executorShutdown()` and `executorDelete()`. `asyncRun( fn, [executor] )` and `futureNew( value, [executor] )` take one by name or object.

### Threads

The `thread` component and `threadNew()` start a thread and give its body the `attributes` scope (a copy of the extra attributes) and the `thread` scope (its record):

```boxlang
thread name="loader" url="https://example.com" {
    thread.size = len( attributes.url )
}
thread action="join" name="loader" timeout=2000
println( bxthread.loader.size )
```

Actions are `run` (the default), `join` (`name` takes a comma separated list, no name joins all), `terminate` and `sleep` (`duration`). The BIFs are `threadNew`, `threadJoin`, `threadTerminate`, `threadInterrupt`, `threadCurrent`, `isThreadAlive`, `isThreadInterrupted` and `isInThread`.

---

## JavaScript Interop (WASM only)

When running in the browser via WASM, the `js` global object provides access to the JavaScript environment:

```boxlang
// Read from the DOM
href = js.window.location.href
println("Current page: " & href)

// Show an alert
js.alert("Hello from BoxLang!")

// Access browser APIs
js.console.log("Logged from BoxLang")
```

> **Note:** `js.*` APIs are only available when MatchBox is running inside a browser or JS runtime. They will throw an error in native builds.

---

## Native Fusion (Rust Interop)

Native Fusion lets you write performance-critical code in Rust and call it directly from BoxLang. See [Native Builds](../building-and-deploying/native-builds.md#native-fusion-rust-interop) for the complete guide.

```boxlang
// Calls a Rust function bundled into the binary
result = fast_process(data)
println("Result: " & result)
```

---

## Web Runtime & Templates

MatchBox currently has two web runtime models:

* a webroot server for static files and `.bxm` templates
* a routed app server built around `web.server()`

### BoxLang Markup (BXM)

`.bxm` files allow you to mix HTML with BoxLang tags and expressions.

```html
<bx:set name = "MatchBox">
<html>
    <body>
        <bx:if condition="name == 'MatchBox'">
            <bx:output><h1>Hello, #name#!</h1></bx:output>
        </bx:if>
    </body>
</html>
```

### Webroot Automatic Scopes

When running the webroot server, MatchBox automatically populates several global scopes:

*   **`url`**: Access query string parameters (e.g. `url.name`).
*   **`form`**: Access POST data.
*   **`cookie`**: Access browser cookies.
*   **`session`**: Persistent, in-memory data for the current user.
*   **`cgi`**: Environment variables like `server_port` and `remote_addr`.

### Starting the Webroot Server

```bash
cargo run -p matchbox_server -- --port 8080 --webroot ./www
```

### Routed App Server

The app server uses explicit route registration and ColdBox-style handlers:

```boxlang
import boxlang.web;

app = web.server();

app.get( "/users/:id", function( event, rc, prc ) {
    event.renderJson( {
        "id": rc.id
    } );
} );

app.listen( 8080 );
```

Handlers receive:

* **`event`**: Request/response API
* **`rc`**: Public request collection
* **`prc`**: Private request collection

The `web` namespace is host-provided, but you must opt into it explicitly with `import boxlang.web;`.

The app server supports:

* route groups
* middleware with `next.run()`
* static asset mounts with `app.middleware.buildStaticFiles( mount, dir )`
* cookies and in-memory sessions
* explicit template rendering with `event.setView()`
* webhook endpoints with `buildWebhook()`
* SocketBox-style websocket listeners with `app.enableWebSockets()`

These features currently target the native server runtime. ESP32 builds intentionally reject the heavier app-server features like `listen()`, static asset mounts, template rendering, webhooks, cookies, and sessions until the embedded HTTP transport exists.

Start it with:

```bash
cargo run -p matchbox_server -- --app path/to/app.bxs
```

For a websocket example that serves a page and broadcasts a shared counter, see [websocket_counter](/home/jacob/dev/ortus-boxlang/matchbox/docs/examples/websocket_counter/README.md).

---

## Resources

Files a program reads at run time travel with it. Put them in a `resources/` folder next to the program
(or pass `--resources DIR`) and read them by their path inside that folder:

```boxlang
apps = jsonDeserialize( resourceRead( "catalog/apps.json" ) );
logo = resourceReadBinary( "icons/logo.png" );
if ( resourceExists( "templates/app.toml" ) ) println( resourceRead( "templates/app.toml" ) );
for ( path in resourceList( "templates", true, "path", "*.html" ) ) println( path );
```

Run from source they are read from disk; a native build packs them into the binary, and both give the
same answers. A module's own `resources/` folder is read with the module name, `templates/hello.html@greeter`.

The functions mirror the file functions, so code moves between the disk and the resources with the same
arguments:

| Function | Like | What it does |
| :--- | :--- | :--- |
| `resourceRead( path, [charset] )` | `fileRead` | The resource as text. UTF-8 unless `charset` (`UTF-8`, `US-ASCII`, `ISO-8859-1`, `windows-1252`) says otherwise |
| `resourceReadBinary( path )` | `fileReadBinary` | The resource as binary |
| `resourceExists( path )` | `fileExists` and `directoryExists` | `true` for a file or a folder |
| `resourceInfo( path )` | `fileInfo` | A struct: `name`, `path`, `size`, `type` (`File` or `Dir`), `is_file`, `is_directory`, `lastModified` |
| `resourceList( [path], recurse, listInfo, filter, sort, type )` | `directoryList` | The files and folders under `path` |

`resourceList` takes `directoryList`'s arguments and defaults:

| Argument | Default | Meaning |
| :--- | :--- | :--- |
| `path` | `""` | The folder to list (the top). `"@greeter"` or `"dir@greeter"` lists a module |
| `recurse` | `false` | Also list what is in the folders below. Before this argument existed the list was always recursive, so pass `true` for that |
| `listInfo` | `"path"` | `"path"` or `"array"`: the paths to give `resourceRead` (a module's carry `@module`). `"name"`: the last component. `"query"`: a query with the columns `name`, `size`, `type`, `dateLastModified`, `attributes`, `mode`, `directory` |
| `filter` | none | A glob matched against the name (`"*.bxm"`, `"*.json\|*.toml"`), or a closure called with the path |
| `sort` | `"name"` | `name`, `size`, `date` or `type`, optionally followed by `asc` or `desc` |
| `type` | `"all"` | `"file"`, `"dir"` or `"all"` |

Things to know:

- Folders are the ones the file paths imply (`catalog` exists because `catalog/apps.json` does). An empty
  folder on disk is not a resource. A path that is not a folder lists nothing.
- Paths are matched ignoring case, as BoxLang matches mappings, and come back in the spelling the file has.
  Two files, or two folders, that differ only by case, or one path in two resource folders, are an error.
- A packed file has no modification time: `lastModified` of `resourceInfo` and `dateLastModified` of the
  query are null, and `sort="date"` treats it as the oldest. Run from source they are the file's time.
  Everything else is the same either way.

See [Resources](../building-and-deploying/native-builds.md#resources).

## Standard Library (Prelude)

MatchBox includes a small standard library of BIFs compiled into every program. A selection:

| Function | Description |
| :--- | :--- |
| `println(...)` | Print with newline |
| `arrayLen(arr)` | Length of an array |
| `arrayAppend(arr, val)` | Append to an array |
| `arrayMap(arr, fn)` | Map over an array |
| `arrayToList(arr, delim)` | Join array as string |
| `deserializeYAML(yaml)` | Convert YAML null, boolean, number, string, sequence, and string-keyed mapping values to native BoxLang values |
| `resourceRead(path, [charset])` / `resourceReadBinary(path)` | A file packed with the program, as text or binary ([Resources](#resources)) |
| `resourceExists(path)` / `resourceInfo(path)` / `resourceList([path], recurse, listInfo, filter, sort, type)` | Whether a resource file or folder exists; its details; the files and folders under a folder, like `directoryList` |
| `fileWriteExclusive(path, content, mode)` | Create and write a new file atomically, failing if the path already exists (`bif-io`) |
| `abs(n)` | Absolute value |
| `min(a, b)` | Minimum of two numbers |
| `max(a, b)` | Maximum of two numbers |
| `sleep(ms)` | Pause for `ms` milliseconds |
| `asyncRun(fn, [executor])` | Run function on the fiber scheduler |
| `futureNew(value)` | A future completed with a value, or started from a function |
| `asyncAll(futures, executor)` | Future of the results of all futures or functions, in order |
| `asyncAny(futures, executor)` | Future of the first result of the futures or functions |
| `systemExecute(name, arguments, timeout, terminateOnTimeout, directory, output, error, inheritEnvironment, environment, inheritIO, input)` | Execute a native process with BoxLang-compatible output, timeout, directory, environment, terminal inheritance, and optional stdin content (native hosts only) |
| `systemOutput(obj, addNewLine, doErrorStream)` | Write to the process output or error stream |
| `cliReadPassword(prompt)` | Read terminal input with echo disabled (`bif-cli`, native terminals only) |
