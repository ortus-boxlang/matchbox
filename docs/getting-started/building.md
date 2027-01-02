# Building Your First App

This guide walks you through the four main ways to run BoxLang with MatchBox, from the quickest (interpreter) to the most distributable (compiled binary).

---

## Quick Start — Interpreter Mode

The fastest way to get started is to run a `.bxs` file directly. MatchBox will parse, compile, and execute it in one step.

Create a file called `hello.bxs`:

```boxlang
name = "World"
println("Hello, #name#!")
```

Run it:

```bash
matchbox hello.bxs
```

```
Hello, World!
```

No build step, no configuration — just run.

---

## Interactive REPL

Start the REPL by running `matchbox` with no arguments:

```bash
matchbox
```

Each line you type is compiled and executed immediately, making it great for experimenting with the language:

```
> x = 10
> y = 20
> println(x + y)
30
> greet = (name) => "Hello, " & name & "!"
> println(greet("BoxLang"))
Hello, BoxLang!
```

---

## Compile to Portable Bytecode

For cases where you want to pre-compile a script without tying it to a specific OS or architecture, use `--build`. This produces a `.bxb` bytecode file that any MatchBox runner can execute.

```bash
matchbox --build hello.bxs
# Produces: hello.bxb
```

Distribute `hello.bxb` and run it on any machine that has MatchBox installed:

```bash
matchbox hello.bxb
```

Bytecode files are compact and load faster than source, because the parsing and compilation step is already done.

A `.bxb` built with modules (`--module`, `--modules-home`) also carries the modules and the program's templates
compiled, the views of its modules included, so a dynamic `include` finds them from any folder (see
[Templates](../building-and-deploying/native-builds.md#templates)).

### What a Compiled Program Contains

A compiled program (a `.bxb` file, a module bundle, a native binary or a web build) never contains your source text. Errors still report the exact `filename:line`, and show the lines around it when the `.bxs` file is still on disk where it was compiled.

The `/** ... */` documentation blocks of your classes are left out as well. Keep them with `--keep-documentation` when the program reads them with `getMetadata()`:

```bash
matchbox --build --keep-documentation hello.bxs
```

Annotations always stay, so prefer them for anything the program itself reads:

```javascript
@summary( "Adds a task" )
function run( required string title hint="What to do" ) { ... }
```

### Classes Are Stored Once

Every class file a program uses is compiled once per build and stored once in the bytecode, however many `new`, `extends` or `implements` name it and however deeply classes use each other. A program of a few hundred classes compiles in seconds with a few hundred MB of memory, and its bytecode grows with the size of the source, not with how often classes are used.

A class can create itself, and classes can create each other (`A` creates `B`, `B` creates `A`, or a longer ring), as in BoxLang. Each one is still compiled and stored once, and a native binary carries all of them. A class that extends itself, directly or through its parents, is a `Circular inheritance` error.

### Bytecode Format Versions

When a MatchBox release changes the bytecode format (as the release that stores classes once did), rebuild your `.bxb` files and native binaries with that release. Native binaries carry a format marker (`BOXLANG\x03`; a program with modules `MBMODS\0\x11`, a module bundle `MBMODB\0\x04`) and a runner refuses one it does not know; `.bxb` files have no marker, so an old one fails to load.

---

## Compile to a Standalone Native Binary

The flagship feature of MatchBox. Produce a single self-contained binary with no external dependencies — not even MatchBox itself needs to be installed on the target machine.

```bash
matchbox --target native hello.bxs
# Produces: ./hello  (or hello.exe on Windows)
```

Run it directly:

```bash
./hello
Hello, World!
```

The resulting binary is typically around **500 KB** because MatchBox uses an ultra-lean runner stub architecture — only the VM core and your compiled bytecode are bundled in, with all debug symbols and dead code stripped.

See [Native Builds](../building-and-deploying/native-builds.md) for the full reference.

---

## Compile to WebAssembly / JavaScript

Compile your BoxLang app to run in browsers or Node.js:

```bash
# JavaScript ES module wrapping a WASM binary
matchbox --target js hello.bxs
# Produces: hello.js + hello.wasm

# Raw WASM binary (no JS wrapper)
matchbox --target wasm hello.bxs
# Produces: hello.wasm
```

See [JavaScript & WASM](../building-and-deploying/javascript-and-wasm.md) for integration details.

---

## CLI Reference

```
USAGE:
    matchbox [OPTIONS] [FILE]

ARGS:
    [FILE]    A .bxs source file or .bxb bytecode file to run

OPTIONS:
    --build              Compile to portable bytecode (.bxb), do not execute
    --target <TARGET>    Compile and bundle for a specific deployment target
                         Possible values: native, wasm, js
    --output <PATH>      Override the output file path for compiled artifacts
    --keep-documentation Keep the documentation blocks of classes in compiled
                         output, for getMetadata()
    --keep <SYMBOLS>     Comma-separated list of BIFs to preserve from tree-shaking
    --no-shaking         Disable tree-shaking; include full prelude
    --no-std-lib         Exclude the standard library entirely
    --version            Print version info
    -h, --help           Print help
```

When `FILE` is omitted, MatchBox starts the interactive REPL.

---

**Next:** [Features Overview →](features-overview.md)
