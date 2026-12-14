---
name: interceptor-oracle
description: Work on the MatchBox interceptor service (boxRegisterInterceptor, boxAnnounce, pools, interception points, automatic events such as onBIFInvocation) so it behaves exactly like BoxLang. Use when changing vm/interceptors.rs, vm/events.rs, the box*Interceptor BIFs, or when announcing a new event.
---

# Interceptor parity with the BoxLang oracle

BoxLang defines how interceptors behave. Run a script on BoxLang, record what it prints, make MatchBox print the same.

## Where things live

| Path | What |
| --- | --- |
| `crates/matchbox-vm/src/vm/interceptors.rs` | The pools: registries of points and listeners kept in VM globals, register, unregister, announce. `InterceptionPool` (`types/mod.rs`) names the pool. |
| `crates/matchbox-vm/src/vm/events.rs` | The automatic events: function events, `call_native_bif` (BIF events of Rust functions) and the BIF events of prelude functions (`BxCompiledFunction.builtin`, set by the compiler from the `matchbox-builtin` attribute). |
| `crates/matchbox-vm/src/bifs/system.rs` | The BIFs: `boxAnnounce`, `boxRegister*`, `boxUnregister*`, `boxRegisterInterceptionPoints`, plus `__bxTemplateEvent`, `__bxClassEvents`, `__bxInterceptionHasState`. |
| `crates/matchbox-compiler/src/prelude.bxs` | `boxAnnounceAsync` (a fiber through `asyncRun`). |
| `crates/matchbox-compiler/src/compiler/mod.rs` | Wraps every `new` of a BoxLang class in `__bxClassEvents` and every included template in `__bxTemplateEvent` calls. |
| `crates/matchbox-vm/src/module_services.rs` | The module `interceptorService` object (`newAndRegister`, `register`, `announce`). |
| `tests/interceptor_oracle/cases` and `expected` | Scripts that run unchanged on BoxLang and MatchBox, and what BoxLang printed. `pending.txt` is the ratchet. |
| `docs/design/interceptor-parity.md` | What BoxLang does that its docs do not say, and what is out of scope. |

## Add or change a behavior

1. **Write a case**. A script (`NN_name.bxs`) can use closures only. A case that needs class listeners is a class program (`cNN_name.bx`, run as `matchbox Case.bx` and `boxlang Case.bx`, which both call `main( args )`): a script cannot see class files next to it, so the class makes instances of itself with `new cNN_name(...)`. The class name cannot start with a digit. Print with `p( label, value )`, never class names or timings.
2. **Record on BoxLang**: `ORACLE_ROOT=tests/interceptor_oracle python3 tests/cache_oracle/oracle.py record NN`. Read the output. A listener closure for a function event recurses forever on BoxLang, so cases do not listen to those.
3. **Check**: `ORACLE_ROOT=tests/interceptor_oracle python3 tests/cache_oracle/oracle.py check`, then `cargo test --test interceptor_oracle_tests` and `cargo test --test integration_tests intercept`.
4. A new automatic event is announced only when `has_interception_state` says something listens, and never from inside a listener (`automatic_event_depth`).
5. Prelude changes shift the line numbers in `matchbox-docs/docs/data/functions.json`: regenerate it with `node tools/gen-bif-reference.mjs ../matchbox` in the docs repo.
