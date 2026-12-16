# Session scope parity (plan)

Status: a plan, nothing here is built. It covers `this.sessionManagement`, the `session` scope and the hooks
`onSessionStart` and `onSessionEnd` for a script, a class or a native binary run by [MatchBox (RUST)](https://matchbox.boxlang.io).
The reference is BoxLang 1.20.1 on the JVM. Every row below was recorded by running the script on BoxLang.

## What the JVM does for a script

A script next to an `Application.bx` is one request of one application. With `this.sessionManagement = true` the runtime
creates a session for it and fires the session hooks around the request.

| Behavior | JVM 1.20.1 |
| :--- | :--- |
| Without `this.sessionManagement` or with `false` | no `session` scope (`isNull( session )` is true), no session hook fires |
| Hook order | `onApplicationStart`, `onSessionStart`, `onRequestStart`, the script, `onRequestEnd`, `onSessionEnd( sessionScope, applicationScope )`, `onApplicationEnd( applicationScope )` |
| Keys of a new session | `lastVisit`, `sessionId`, `jsessionID`, `timeCreated` |
| `sessionId` | `<applicationName>:<uuid>` (`ss:d524f01b-e30b-4931-9c92-7ad022179442`); `jsessionID` is the same uuid without the prefix; `cfid` and `cftoken` do not exist |
| `timeCreated`, `lastVisit` | `DateTime` values, set when the session starts |
| Scope class | `SessionScope`; `lock scope="session"` works |
| `onSessionEnd` arguments | the session scope with the keys the script added (`user=ann` is there), and the application scope (`applicationName`) |
| `onSessionEnd` runs | at the end of the run, after `onRequestEnd`, even when the script failed |
| Each run | a new session: two runs never share one (the storage is `memory`, and the process ends) |
| An error in `onSessionStart` | ends the run with exit code 1 and the exception; no other hook runs, not `onError`, not `onRequestStart` |
| An error in `onSessionEnd` | dropped, exit code 0 |
| `sessionRotate()` | fires `onSessionEnd` for the old session, a second `onSessionEnd` with an empty scope, then `onSessionStart`, and gives a new `sessionId` |
| `sessionInvalidate()` | the same sequence, and the scope keeps the four keys of a new session |
| `this.sessionTimeout` | a `Duration`; metadata default `PT30M`; it matters only for a run that outlives it |
| `this.sessionStorage`, `this.sessionType`, `this.setClientCookies` | stored in the metadata, no visible effect in a script |
| `sessionStartTime()` | the `timeCreated` of the session |
| The `bxSessions` cache | exists in `cacheNames()` |

## Where MatchBox (RUST) is today

- The web server (`crates/matchbox-server/src/sessions.rs`, 429 lines) has sessions with cookies, `onSessionStart` and
  `onSessionEnd`, and tests in `crates/matchbox-server/tests/webroot_sessions.rs`. It does not share code with the
  script wrapper, because the server creates the scope, the id and the timeout handling itself.
- `ScopeKind` already has `session`, and `__bxScopeNew( "session" )` makes a tagged scope.
- The script wrapper (`src/app_descriptor.rs`) knows nothing of sessions, so `session` does not exist and no session hook fires.
- `getApplicationMetadata()` already reports `sessionManagement`, `sessionTimeout`, `sessionStorage` and `sessionType`.

## Shape

One module owns the rules, and both hosts call it.

```text
matchbox_vm::session            (new)  what a session is for a program that runs once
  Session::start( vm, application_name, settings ) -> the scope struct, with the four keys
  Session::end( vm, scope, application )
  session_id( application_name ) -> "<name>:<uuid>"
bifs: sessionRotate(), sessionInvalidate(), sessionStartTime() (the three session functions BoxLang 1.20.1 has)
wrapper: __bxSessionStart( app, settings ), __bxSessionEnd( app, session ), both fire the hook
```

The server keeps its cookie and expiry logic and takes the scope, the id and the key names from `matchbox_vm::session`,
so a session looks the same in a script and in a request.

## Tasks

1. **Probe set.** Add oracle cases to `tests/application_oracle` for every row above (ordering, error, rotate, invalidate,
   disabled), recorded from BoxLang. Nothing else is built before they exist.
2. **The module.** `matchbox_vm::session` with the scope, the id and the four keys; unit tests; the server switches to it
   and `webroot_sessions` stays green.
3. **The wrapper.** `this.sessionManagement` read from the settings; `session` created before `onRequestStart`;
   `onSessionStart` after `onApplicationStart`; `onSessionEnd` after `onRequestEnd` and before `onApplicationEnd`; the
   error rules of the table.
4. **`sessionRotate()`, `sessionInvalidate()` and `sessionStartTime()`** with the double `onSessionEnd` sequence.
5. **Native binaries.** The wrapper is compiled in, so no change besides a case in `a_native_binary_prints_what_boxlang_prints`.
6. **The `bxSessions` cache** appears in `cacheNames()` when sessions are on, backed by the existing cache service
   (`crates/matchbox-vm/src/cache`), so `cacheGet` and the cache settings behave as on the JVM.
7. **Docs.** `docs/application-bx.md` loses the "no sessions" line.

## Deliberate differences, proposed

- `this.sessionStorage` other than `memory` (a datasource or a cache name) is stored in the metadata and not used. A script
  run has no use for a store that outlives it, and the server has its own store.
- Session cookies exist only in the web server.

## Open questions

- Is `bxSessions` backed by the cache service on every runtime, or only where the cache module is built in?
- Should `sessionRotate()` in a script fire the same double `onSessionEnd`? The JVM does, and it looks like a bug there, but
  parity says to do it and to record it in the oracle.
- Does bx-tui need `session` at all? If not, tasks 1 to 3 are enough and the rest can wait.
