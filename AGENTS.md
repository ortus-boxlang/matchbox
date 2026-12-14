# MatchBox Agent Instructions

## What is MatchBox

MatchBox is a custom VM for BoxLang, a spiritual successor to CFML. It aims for compatibility with the BoxLang JVM reference implementation while targeting environments where the JVM struggles: WebAssembly, ESP32, cloud functions, and native binaries.

The VM includes tiered JIT compilation (Cranelift backend) for hot code paths, NaN-boxed values for efficient memory use, and generational garbage collection.

## Commands

```bash
cargo build                    # Build
cargo test                     # Run all tests
cargo test vm_array_bifs       # Run specific test
cargo test --test boxlang_compat_tests  # Run the BoxLang compat transfer suite
cargo clippy                   # Lint
cargo build --release --features "bif-http,bif-zip"  # Verify release build
```

## Performance benchmarks

For standalone runtime comparisons, load `.pi/skills/benchmark-run-suite/SKILL.md`. For adding or porting workloads, load `.pi/skills/benchmark-add-test/SKILL.md`. The durable cross-runtime suite lives in `benchmarks/runtime/` and does not require Pi. For executed machine-instruction counts of a script (whole-process or scoped after warmup), load `.pi/skills/measure-instructions/SKILL.md`; its standalone tool lives in `benchmarks/instructions/`. Running or adding a benchmark does not authorize implementation optimization or an autoresearch loop.

## Autoresearch

Before preparing or running automated experiments, load `.pi/skills/matchbox-autoresearch/SKILL.md` and follow its MatchBox-specific constraints alongside the upstream skills. Setup alone does not authorize starting a loop. See `.pi/README.md` for installation and operation.

## Project Structure

- `crates/matchbox-vm/src/bifs/mod.rs` — Native Rust BIFs
- `crates/matchbox-compiler/src/prelude.bxs` — Prelude BIFs (BoxLang)
- `tests/scripts/` — Integration test scripts (.bxs)
- `tests/integration_tests.rs` — Test registration
- `reference/boxlang/` — BoxLang JVM reference (read-only)
- `BIF_STATUS.md` — BIF implementation tracking
- `crates/matchbox-vm/src/cache/` and `crates/matchbox-vm/src/bifs/cache.rs` — the BoxLang-compatible cache
- `tests/cache_oracle/` — cache scripts with BoxLang's recorded output (`cargo test --test cache_oracle_tests`)
- `crates/matchbox-vm/src/scheduler/` and `crates/matchbox-vm/src/bifs/scheduler.rs` — the BoxLang-compatible scheduler
- `tests/scheduler_oracle/` — scheduler scripts with BoxLang's recorded output (`cargo test --test scheduler_oracle_tests`)
- `crates/matchbox-vm/src/vm/interceptors.rs` and `vm/events.rs` — the interceptor pools and the automatic events
- `tests/interceptor_oracle/` — interceptor scripts with BoxLang's recorded output (`cargo test --test interceptor_oracle_tests`)

## Adding BIFs

Load the `add-bif` skill. It covers:
- Prelude vs native decision tree
- Implementation patterns
- Testing workflow
- Registration steps

## Cache

Load the `cache-oracle` skill before changing the cache. BoxLang's recorded output in `tests/cache_oracle/expected` defines the behavior.

## Scheduler

Load the `scheduler-oracle` skill before changing the scheduler. BoxLang's recorded output in `tests/scheduler_oracle/expected` defines the behavior.

## Interceptors

Load the `interceptor-oracle` skill before changing the interceptor service. BoxLang's recorded output in `tests/interceptor_oracle/expected` defines the behavior.

## BoxLang Reference

Load the `reference-boxlang` skill. BoxLang JVM defines canonical behavior. Always check it first.


## Engineering Principles

- Do not preserve backward compatibility. Remove obsolete paths instead of adding compatibility layers, fallbacks, or migrations.
- Choose the simplest implementation that fully meets the current requirements. Avoid speculative abstractions, configuration, and indirection.
- Grow the system in layers. Start from the smallest version that works end to end, and add each new capability on top of a product that already works. Never trade a working product for unfinished complexity.
- Keep components modular and concerns clearly separated.
- Single responsibility: a module does one job, and its name says which. A resolver turns a path into a location and does nothing else.
- Abstraction: callers ask for what they need (`resolve_include( path )`) and never repeat how it is done. When two places need the same rule, it lives in one function that both call. Remove duplicated logic instead of keeping a copy in sync.
- Encapsulation: a module owns its rules and its state. Keep its items private unless a caller needs them, and give callers a small function rather than the data or the steps behind it.
- Prefer established, well-maintained libraries when they reduce overall complexity or improve reliability. Do not reimplement common functionality without a clear reason.
- Lean on the dependencies already in the project before writing your own implementation or adding packages. Do not assume a library lacks a capability without checking its documentation and types.
- Make architectural decisions for the long term. Do not accept a stopgap that only works for now and is meant to be replaced later.

## Rust Documentation

Every Rust item you add or change gets rustdoc (`///`), including private functions, methods, struct fields and enum variants. Write it for the next reader, in plain sentences.

- Start with one line that says what the item does or is. Add detail only when the behavior is not obvious from the name and types.
- A function that returns `Result` or `Option` documents when it fails or returns `None` in a `# Errors` section (or a sentence for `Option`).
- A function that can panic documents it in `# Panics`. An `unsafe` function documents its contract in `# Safety`.
- Add a doctest (`# Examples`) to pure helpers such as parsers and formatters. Skip it for code that needs a VM, the file system or the network.
- Module and crate docs (`//!`) say what the module is for and how it fits with the others.
- Link to other items with ``[`Item`]``. Use ``[`fn@name`]`` when a function shares its name with a macro.
- Do not repeat the code in prose, and do not leave stale names or paths in a doc after a rename.

`matchbox_utility` enforces this with `#![warn(missing_docs)]`. Check a crate with:

```bash
RUSTDOCFLAGS="-D warnings" cargo doc -p matchbox_utility --no-deps --document-private-items
cargo test -p matchbox_utility --doc
```

The other crates are not enforced yet. Document what you touch in them, and do not add `#![warn(missing_docs)]` to a crate in an unrelated change.
