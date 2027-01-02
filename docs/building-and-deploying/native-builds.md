# Native Builds

MatchBox can compile your BoxLang application into a **single, self-contained native binary** for your operating system. The resulting executable requires no JVM, no MatchBox installation, and no runtime dependencies of any kind.

---

## How it Works

MatchBox uses a **runner stub** architecture to produce lean binaries:

1. A pre-compiled, stripped, architecture-specific runner stub (~500 KB) contains only the VM core.
2. The `matchbox` compiler compiles your `.bxs` source to bytecode.
3. The bytecode (the payload) is attached to the stub binary where its format keeps it: a section named `.mbpay` in a Windows (PE) executable, a segment named `__MATCHBOX` in a macOS (Mach-O) executable, and the end of the file on Linux. See [Code signing](#code-signing).
4. At startup, the stub reads its own file, finds the payload, and executes it.

This means no intermediate files, no installers, and no external loaders — just a single file you can `chmod +x` and ship.

---

## Templates

A native binary has no parser or compiler, so it cannot compile a template when `include` asks for one. The build
does it instead. `matchbox --target native app/main.bxs` compiles every `.bxm`, `.bxs` and `.bx` file under the
entry script's folder (hidden folders, `node_modules` and `target` are skipped, and so is anything the `ignore` list of a `box.json` names, see below), plus every template under the
folders of the program's mappings (`boxlang.json`, `Application.bx`), and packs the compiled chunks into the binary.
There is no flag: it always does this, as it does for classes. What is packed is only compiled chunks: a raw file is
never packed (a file the program reads while it runs goes in `--resources`). The build cannot know which templates the
program includes (`include name;` picks them while it runs), so it packs every one it finds, including views the app
never includes.

The build tells you what it did:

- A file that does not compile is a warning on stderr that names the file and says an `include` of it fails when the
  program runs. The file is left out.
- With `--verbose` the build also logs how many templates were packed, how many class files were compiled as classes
  (they are not packed as templates), and the folders the templates came from (the entry folder and each mapping), with
  a count for each.
- To leave templates out, give the folder a `box.json` with an `ignore` list, the CommandBox packaging convention:

  ```json
  { "name": "my-app", "ignore": [ "/views/", "*.draft.bxm", "docs" ] }
  ```

  Entries are gitignore-style globs relative to the folder of the `box.json` (the entry script's folder, or a mapping's
  folder): a name with no `/` matches at any depth, a leading `/` anchors it, a trailing `/` matches folders only,
  `**` crosses folders, and a match on a folder leaves out everything in it. Negated entries (`!x`) are an error.
  `--verbose` lists what was left out. An ignored template is not compiled, so an `include` of it fails when the
  program runs, like any template that is not packed. There is no flag for this: the list lives with the app.

`include` resolves its path in the same order as a program run from source (see
[path resolution](../design/path-resolution.md)): a mapping, then the folder of the including template, then the root
mapping. The packed templates are a virtual disk behind that order, so they never change it.

- A template is stored under a key: the mapping name plus the rest of the path (`/app/x.bxm` for a file under the
  `/app` mapping), or `/` plus the path under the root mapping (`/app/views/page.bxm`). The root mapping is what `/`
  means when you run the script from source: the `/` mapping, or else the working folder of the build, as in
  `boxlang script.bxs`. It is not the entry script's folder. A file under no root is keyed by its absolute path, so a
  relative include still finds it. Keys are matched without regard to case, like mapping names, and keep their
  spelling. At run time `include "/app/x.bxm"` is looked up under the program's root mapping (its `/` mapping, or the
  working folder it is started in), so source and native agree: build `app/main.bxs` from the folder that holds `app/`
  and `/app/views/page.bxm` resolves the same way in both, and the binary finds it from any working folder.
- The entry script's folder is not `/`. Built from the folder that holds `examples/`, the entry script `examples/app/run.bxs` includes `examples/app/views/x.bxm` as `/examples/app/views/x.bxm` (from any working folder, in the binary) or as `views/x.bxm` (relative to the entry script). `/views/x.bxm` is `Include file not found`, from source and in the binary.
- A packed template is named by its key, not by the folder it was built in. A relative include inside it starts from
  its key, so the binary runs from any folder, on any machine, and the folders it was built from do not have to exist.
- A persisted scheduled task that runs a template (`path` and `file` in the tasks file, see `bx:schedule`) runs the
  packed template, so the task works in the binary as it does from source. A task that fails is logged to
  `scheduler.log` as `Task [bxschedule.name] has failed with <message>`.
- A file that is not a template (`.txt`, `.html`) is read from disk and written to the output.
- A template that was not packed (it is outside the entry folder and the mappings, or it did not compile) fails with an
  error that says so. `Include file not found: <path>` is the error for a path that resolves to nothing.
- The `bx:` tags of a packed template (`<bx:card>`, `<bx:use>`) call the components of the modules that are loaded,
  whether they were built into the program, installed as `.bxb` bundles in the modules home (see `--modules-home`), or
  loaded from source with `--module` when you run a script.

A module folder may contain symbolic links (`models -> lib`): classes and BIFs are found through links to files and folders, and a link that leads back into a folder already being walked is skipped. Resources are read the way `directoryList( folder, true )` reads a folder in BoxLang: a link to a file is that file, a link to a folder is not walked into. A link to a class file or class folder whose real path is outside the module's real folder is an error that names the link and its target (`Module class path escapes module package`).
- `include name;` with a path that is only known while the program runs works when the template is one of the packed
  ones. A template the program writes or downloads while it runs is not: the runner has no parser or compiler, so
  ship it in the entry script's folder (or a mapping) and include it from there.
- A Rust-fusion build (an entry folder with a `native/` Rust module, see below) packs and serves its templates the same
  way: it is built from the same packed program, and its `include` is the one the runner has.
- `--target wasi` and `--target wasm` (the WASI runner) pack and serve their templates the same way, and also take the
  `boxlang.json` mappings. The program is patched into a fixed 1 MiB region of the runner, so the bytecode and the
  packed templates together must fit in it: a larger program fails the build with a message that says so (leave views
  out with a `box.json` `ignore` list). `--target js` (the browser bundle) has no file system and packs no templates.
- A program `.bxb` built with modules (`matchbox --build --module mods/greet main.bxs`, or `--modules-home`) packs its
  templates the same way, so `matchbox main.bxb` serves them from any folder, without the module or app folders.
  `matchbox` still compiles a template it finds on disk that the program did not pack.

### Templates of modules

A module's views and scripts (`.bxm` files, and `.bxs` files that declare no class) are templates too, and they live
under the module's mapping, `/bxModules/<name>/`:

- A module built into a program (`--module`) is a mapping of the program, so the build packs its templates with the
  program's own.
- A module bundle (`matchbox --build-module mods/greet --output greet.bxb`) carries its templates compiled, keyed
  `/bxModules/greet/views/hello.bxm`, so a module can ship in compiled form with its views. An app that loads the
  bundle from its modules home (`--modules-home`) serves them like packed templates. The folders `bifs/`, `modules/`
  (nested modules have their own), `resources/` (read as files), `build/`, `dist/` and `target/` at the top of the
  module are not searched, and the `ignore` list of the module's `box.json` leaves files out. A template that does not
  compile fails the bundle build and names the file.

`include "views/hello.bxm";` in `Greeter.bx` of the module and `include path;` with `path = "views/hello.bxm"` find the
same template, from source, in a native binary, in a `.bxb` and from a bundle.

An included template runs in the scopes of the code that includes it, whatever form its path has, as in BoxLang:
inside a function it reads that function's `arguments` and `local` variables, an unscoped assignment goes to `local`,
and it sees the `variables` of the class. At the top of a script it reads and writes the script's variables.

---

## Building a Native Binary

```bash
matchbox --target native my_app.bxs
```

This produces an executable named after your input file (e.g., `my_app` on macOS/Linux, `my_app.exe` on Windows).

### Full Example

Create `cli_tool.bxs`:

```boxlang
println("MatchBox CLI Tool")
println("Running on MatchBox " & matchbox.version)

for (i = 1; i <= 5; i++) {
    println("Step #i# complete")
}
```

Compile:

```bash
matchbox --target native cli_tool.bxs
```

Run:

```bash
./cli_tool
MatchBox CLI Tool
Step 1 complete
Step 2 complete
Step 3 complete
Step 4 complete
Step 5 complete
```

---

## Building for Another Platform

A native binary runs on one operating system and processor. One `matchbox` builds all five:

| Platform | Runner |
|---|---|
| `linux-x86_64` | `runner-linux-x86_64` |
| `linux-aarch64` | `runner-linux-aarch64` |
| `macos-x86_64` | `runner-macos-x86_64` |
| `macos-aarch64` | `runner-macos-aarch64` |
| `windows-x86_64` | `runner-windows-x86_64.exe` |

```bash
matchbox --list-platforms
matchbox --target native --platform linux-aarch64 app.bxs -o app
matchbox --target native --platform windows-x86_64 app.bxs        # writes app.exe
```

```
PLATFORM        RUNNER
linux-x86_64    embedded (host)
linux-aarch64   cached (1.0.0+123)
macos-x86_64    downloads on first use
...
```

Each `matchbox` embeds the runner of its own platform. The first build for another platform downloads that
runner from `https://downloads.ortussolutions.com/ortussolutions/matchbox/<version>/`, checks it against the sha256
in that release's `version.json`, and keeps it in the MatchBox home (`runners/<version>/`). The runner must belong to
the same build as `matchbox`: a `matchbox` that is not a release build cannot download one.

For a machine without network access, download the runner file with the release and name it:

```bash
matchbox --target native --runner ./runner-linux-aarch64 app.bxs -o app
```

The platform is read from the runner's header. `--platform` is optional with `--runner`, and an error when it names
another platform. `--target` takes `native`, `wasi`, `wasm`, `js` and `esp32`; a Rust target triple is not a target for a program
build. (`--build-module` still takes a triple, because module artifacts are keyed by it.)

A native build for another platform cannot use a `native/` folder or native modules built from source (Native
Fusion compiles Rust for the machine it runs on). Modules that ship prebuilt artifacts for the platform work.

### Code signing

A signature must not break the payload, so it never lives in a place a signer rewrites:

- **Windows:** Authenticode signs the headers and every section, then appends its certificate table. The payload is
  in the `.mbpay` section, so `signtool sign` keeps it and covers it. Sign the output of `matchbox`, not the runner.
- **macOS:** `codesign` hashes every segment and rewrites only the end of `__LINKEDIT`. The payload is in the
  `__MATCHBOX` segment in front of it. Adding the payload removes the runner's own signature, so the result is
  unsigned. Apple silicon will not run an unsigned binary: `matchbox` signs it ad hoc when it runs on a Mac, and
  anywhere else you run `codesign --force --sign - app` or sign it with your certificate.
- **Linux:** nothing signs an ELF file. The payload is at the end.

To check a program after signing, without running it:

```bash
matchbox --verify-payload ./app
```

```
platform: windows-x86_64
payload:  36 KB in PE section .mbpay
status:   ok
```

It exits 1 and says why when the payload is missing or damaged. It does not check the signature: `signtool verify`
and `codesign --verify` do that.

---

## Executable Modules

A module whose `ModuleConfig.bx` has a `main( args )` method can be the program of a native binary of [MatchBox](https://matchbox.boxlang.io) (RUST):

```bash
matchbox --target native --module mods/sampleapp --output sampleapp module:sampleapp
./sampleapp a b    # runs configure(), onLoad(), then ModuleConfig.main( [ "a", "b" ] )
```

The module is built into the binary. Put the options before `module:<name>`: everything after it is kept for `main`. The binary passes its own arguments to `main` untouched, `--help` included, and exits with the integer `main` returns (0 for anything else). The build fails when a source module has no `main`. See [Differences from BoxLang](../differences-from-boxlang.md#executable-modules) for the run-from-source form.

## Resources

Files a program reads at run time (data, templates, pictures) go in a `resources/` folder next to the program,
or in any folder passed with `--resources DIR` (repeatable). A native build packs every file, raw and once,
into the binary, which serves them from memory from any directory; run from source they are read from disk.
Both answer `resourceRead`, `resourceReadBinary`, `resourceExists`, `resourceInfo` and `resourceList` the same
way, except that a packed file has no modification time. Paths are matched ignoring case, and a build fails
when two files or folders differ only by case or one path is in two folders. `--no-resources` leaves a
module's `resources/` out of its bundle. The functions and their arguments are described in
[Resources](../getting-started/features-overview.md#resources).

## Templates and Tags at Run Time

A native binary can compile and run a template it only learns about while it runs. `include` with a path that is not a
string literal (a view a framework writes to a temp folder, a page picked by name) is a function call, and the native
runner has it, with the parser and compiler behind it, like `matchbox script.bxs` does. Roughly 200 KB are added to the
runner for it. The `bx:` tags of the template (`<bx:card>`, `<bx:use>`) call the components of the modules that are loaded,
whether they were built into the program, installed as `.bxb` bundles in the modules home (see `--modules-home`), or
loaded from source with `--module` when you run a script.

```boxlang
// views/main.bxm is a template that uses the tags of a module
name = "views/main.bxm";
include name;
```

`include` looks for the path, in this order:

1. next to the file that includes it (or the working folder), and as an absolute path;
2. in the program's [resources](../getting-started/features-overview.md#resources) (`resources/` next to the program and
   every `--resources DIR`), which a native binary carries inside itself.

So an app can ship its views, layouts and themes as resources: `--resources views` packs them, `resourceRead( "main.bxm" )`
reads one as text, and `include "main.bxm"` runs it. A path with no extension also tries `.bxs` and `.bx`.

A literal path, `include "views/main.bxm";`, is read and compiled into the program at build time and needs none of this.

The WebAssembly and WASI runners stay small and have no run time `include`.

## Binary Size

MatchBox applies aggressive size optimizations in the release profile:

```toml
[profile.release]
opt-level    = "z"   # Optimize for size
lto          = true  # Link-Time Optimization
codegen-units = 1    # Better dead-code elimination
panic        = "abort"
strip        = true  # Strip symbols
```

The resulting binaries are typically **~500 KB** — small enough to ship as a GitHub release asset or embed in a container image.

What a program adds on top of the runner is its bytecode. Each class is stored once, however many places use it (see [Classes Are Stored Once](../getting-started/building.md#classes-are-stored-once)), so a large program stays proportional to its source: BxRig, about 200 classes and 2.4 MB of source, builds a 12 MB native binary (runner included) that starts in about 45 ms. It holds no source text, and the documentation blocks of classes only with `--keep-documentation`.

---

## Native Fusion: Rust Interop

**Native Fusion** lets you write performance-critical functions in Rust and expose them as BoxLang BIFs (Built-In Functions), all statically linked into your final binary.

> For the full macro and API reference, see [Native Fusion Reference](native-fusion.md).

### When to Use It

- You need maximum throughput for a hot path (e.g., data parsing, compression, crypto).
- You want to use a Rust crate (e.g., `serde`, `reqwest`, `image`) from BoxLang.
- You need direct access to OS or hardware APIs.

### Setting Up a Native Fusion Project

1. Create your BoxLang entry point, e.g., `app.bxs`.
2. Create a `native/` directory alongside it.
3. Write one or more `.rs` files inside `native/`.

When MatchBox detects the `native/` directory, it compiles the Rust files together with the VM and links everything into the final binary.

### Writing a Native BIF

Each file in `native/` must expose a `register_bifs` function that returns a map of function names to implementations:

```rust
// native/math.rs
use matchbox_vm::types::{BxValue, BxVM, BxNativeFunction};
use std::collections::HashMap;

/// Compute the factorial of a non-negative integer.
pub fn factorial(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let n = args
        .first()
        .map(|v| v.as_number())
        .ok_or("factorial: expected a number argument")? as u64;

    let result = (1..=n).product::<u64>();
    Ok(BxValue::new_number(result as f64))
}

pub fn register_bifs() -> HashMap<String, BxNativeFunction> {
    let mut map = HashMap::new();
    map.insert("factorial".to_string(), factorial as BxNativeFunction);
    map
}
```

Call it from BoxLang like any other BIF:

```boxlang
println(factorial(10))   // 3628800
```

### Build

```bash
matchbox --target native app.bxs
```

MatchBox automatically detects `native/`, compiles the Rust code, merges the BIF registrations, and produces the final binary. No extra tooling needed.

---

## Experimental Java Interop (JNI)

In native builds only, MatchBox includes an experimental JNI bridge that lets you instantiate Java classes and call methods — provided a compatible JVM is installed on the host machine at runtime.

> **This feature is highly experimental.** APIs may change and stability is not guaranteed.

```boxlang
// Instantiate a Java class via JNI
sb = java.new("java.lang.StringBuilder", "Hello")
sb.append(", World!")
println(sb.toString())    // Hello, World!
```

This is not available in WASM builds.
