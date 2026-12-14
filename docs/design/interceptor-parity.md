# Interceptor service parity

BoxLang's `InterceptorService` and `InterceptorPool` are the reference. The oracle in `tests/interceptor_oracle`
holds BoxLang's recorded output (`ORACLE_ROOT=tests/interceptor_oracle python3 tests/cache_oracle/oracle.py check`).
MatchBox passes a case when it prints the same lines.

## What BoxLang does that the docs do not say

Recorded in `expected/` and ported as is.

- Unregistering a **closure or function never works**. Registering wraps it in an `IInterceptorLambda`, unregistering
  wraps it in a different object, so nothing is equal. `boxUnregisterInterceptor( fn, "state" )` returns `true` and the
  listener keeps running.
- Unregistering a class instance removes the **first** matching entry per state. A class registered twice stays
  registered once after one unregister.
- A class listens to the methods whose name is a known point **at the time it is registered**, or that carry
  `@interceptionPoint`. The `states` argument registers those names as points first. Registering `onOracleOne` as a
  point later does not subscribe classes registered earlier.
- A class method is called with `( data, context )`, a function with `( data )`. A class method that throws keeps its own
  exception. A function that throws becomes `Application` `Error invoking IInterceptorLambda`.
- Returning `true` stops the chain. Any other value, `false` included, does not.
- `boxAnnounce` returns `true` for a state nobody listens to. `boxAnnounceAsync` returns `null` for such a state and a
  future that resolves to the data struct otherwise.
- `poolname` is validated by the BIF (`BoxValidationException` for anything but `global` or `request`).
- The request pool exists in a plain script. It has its own listeners and its own interception points.
- A function listener for `preFunctionInvoke`, `postFunctionInvoke` or `onFunctionException` recurses forever on BoxLang.
  The oracle does not cover those events, MatchBox keeps its re-entrancy guard.
- `throw( ... )` with parentheses is the `throw` BIF: it announces `onBIFInvocation` then `onBIFException` (never
  `postBIFInvocation`), with `arguments` holding `message`, `type`, `detail`, `errorcode`, `extendedinfo` and `object`.
  The statement `throw "x"` is not announced. MatchBox's parser wraps the arguments of the call form in
  `__bxThrowCall( ... )`, which announces and hands the fields to the `throw` statement.
- A built-in written in BoxLang (the prelude, for example `arrayToList`) is announced as a BIF too, with
  `onBIFInvocation` and `postBIFInvocation`, and a listener may replace `result`. The compiler tags every prelude
  function (`BxCompiledFunction.builtin`). What a built-in calls inside is not announced, and the prelude's internal
  `__bx...` helpers are not announced at all.
- `boxRegisterInterceptor` does **not** call `configure()` and injects nothing. `newAndRegister`, used for module
  interceptors, does. The oracle cannot reach it, the module tests do.

## Gaps found by the first check (before any change)

| Area | Gap |
|---|---|
| BIFs | `boxUnregisterInterceptor`, `boxRegisterInterceptionPoints`, `boxAnnounceAsync`, `boxRegisterRequestInterceptor`, `boxUnregisterRequestInterceptor` missing |
| Pools | only one pool, `poolname = "request"` errors |
| Events | `onBIFInvocation`, `postBIFInvocation`, `onBIFException`, `afterBoxClassCreation`, `afterBoxClassInit`, `preTemplateInvoke`, `postTemplateInvoke` never announced; `file component` and the BIF events around queries are missing |
| Service API | no `getInterceptorService()` |

## API shape

```
boxRegisterInterceptor( interceptor, states = [] ) : true
boxUnregisterInterceptor( interceptor, states = [] ) : true
boxRegisterRequestInterceptor( interceptor, states = [] ) : true
boxUnregisterRequestInterceptor( interceptor, states = [] ) : true
boxRegisterInterceptionPoints( states = [], poolname = "global" ) : true
boxAnnounce( state, data = {}, poolname = "global" ) : true
boxAnnounceAsync( state, data = {}, poolname = "global" ) : future | null
```

`states` is an array or a comma list. Inside the VM a **pool** is a pair of registries (`points`, `states`) held in VM
globals. There are two pools, `global` and `request`, named by a small `Pool` enum. Everything that takes a pool takes
that enum, so the BIFs do not repeat the rules.

## Plan

One PR, built in layers. Each layer ends with the oracle and `cargo test` green.

1. **Pools.** `interceptors.rs` takes a `Pool` argument. The registries become `__mb_interception_points` and
   `__mb_interceptor_states` for `global` and `__mb_request_*` for `request`.
2. **Unregister.** Class instances: remove the first entry per state (or per listed state). Functions: accepted and
   ignored, as BoxLang does.
3. **BIFs.** The five missing ones, with `poolname` validation (`BoxValidationException`) and argument errors of the
   `Application` type. `boxAnnounceAsync` runs the announcement on a fiber and returns a future of the data struct,
   `null` when the state has no listeners.
4. **Events.** Announce the missing ones where the VM already has the data: BIF invoke / post / exception (only when
   something listens, like `has_interception_state` does today), class creation and init, template include. Data keys are
   copied from the oracle.
5. **Service API.** `getInterceptorService()` is not reachable from a script on BoxLang either (no BIF), so it is out of
   scope. Module interceptors keep using `module_services.rs`.
6. **Docs.** `matchbox-docs` page for interceptors, BIF reference, CHANGELOG, `.opencode/skills/interceptor-oracle`
   (same shape as the cache and scheduler skills), `AGENTS.md` entry.
7. **Oracle in CI.** `tests/interceptor_oracle_tests.rs` copies the scheduler one (ratchet with `pending.txt`).

## Out of scope, and why

- Function events recursion: BoxLang overflows the stack, nothing to match.
- Events about BoxLang's own object construction (`onParse`, `onBIFInstance`, `onComponentInstance`,
  `afterDynamicObjectCreation`): they describe the JVM implementation.
- Session, request and application events: the web server already announces what it has, and BoxLang only announces them
  under an `Application.bx` listener, which the oracle runner cannot start. Covered by the server tests.
