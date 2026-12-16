# Session scope parity

The session scope of [MatchBox (RUST)](https://matchbox.boxlang.io): `this.sessionManagement`, the `session` scope, the
hooks `onSessionStart` and `onSessionEnd`, `sessionRotate()`, `sessionInvalidate()` and `sessionStartTime()`, for a
script, a native binary and the web server. The reference is BoxLang 1.20.1. Every row below was recorded by running
the script (or, for the web, the MiniServer) on BoxLang, and `tests/application_oracle` (`session_*`) and
`crates/matchbox-server/tests/session_parity.rs` pin it.

## What BoxLang does

| Behavior | JVM 1.20.1 |
| :--- | :--- |
| Without `this.sessionManagement` or with `false` | no `session` scope (`isNull( session )` is true), no session hook fires |
| Hook order | `onApplicationStart`, `onSessionStart( jsessionID )`, `onRequestStart`, the script, `onRequestEnd`, `onError`, `onSessionEnd( session, application )`, `onApplicationEnd` |
| Keys of a new session | `lastVisit`, `sessionId`, `jsessionID`, `timeCreated` (this is the order `structKeyList()` gives) |
| `sessionId` | `<applicationName>:<uuid>`; `jsessionID` is the uuid; there is no `cfid` or `cftoken` |
| `timeCreated`, `lastVisit` | `DateTime` values set when the session starts; `sessionStartTime()` is `timeCreated` |
| An error in `onSessionStart` | no request hook and no `onError` runs, `onSessionEnd` and `onApplicationEnd` still run, exit code 1 |
| An error in `onSessionEnd` | dropped, exit code 0 |
| An error in the script | `onRequestEnd`, `onError`, `onSessionEnd`, `onApplicationEnd` |
| `onRequestStart` returning `false` | the script is skipped, `onRequestEnd` and `onSessionEnd` still run |
| `sessionRotate()` | `onSessionEnd` (old data), a second `onSessionEnd` with an empty scope, `onSessionStart`; new id, same data |
| `sessionInvalidate()` | the same sequence; new id, no data |
| Sessions off | `sessionRotate()` does nothing, `sessionInvalidate()` fails with `No session to invalidate.  Is session management enabled?`, `sessionStartTime()` is now, `lock scope="session"` fails with `The requested scope name [session] was not located in any context` |
| Web: the cookie | `jsessionid=<uuid>; Path=/; HttpOnly; Expires=<30 years on>; SameSite=Lax` |
| Web: the `cookie` scope | holds what the request brought, so `jsessionid` is not in it on the first request |
| Web: a returning client | the cookie finds the session; a session that timed out comes back new under the same id and `onSessionStart` fires again |
| Web: rotate and invalidate | rotate keeps the data, invalidate drops it, both set a new cookie |
| Web: `onSessionEnd` | never seen in the probes (rotate, invalidate, 200 seconds idle with a 3 second timeout, shutdown) |

## How it is built

- `matchbox_vm::bifs::session` owns the rules: `new_scope()` makes the scope, `session_id()` the id, and the BIFs
  `__bxSessionEnabled`, `__bxSessionStart`, `__bxSessionEnd`, `sessionRotate`, `sessionInvalidate` and `sessionStartTime`
  run a script's session. The web server calls `new_scope()` too, so a session has the same shape everywhere.
- The wrapper of `src/app_descriptor.rs` starts the session after `onApplicationStart` and ends it in the `finally` that
  also ends the application, so the order above holds for every outcome. A native binary carries the wrapper.
- The web server (`crates/matchbox-server/src/sessions.rs`) keeps its store, cookies and expiry. It registers its own
  `sessionRotate()`, `sessionInvalidate()` and `sessionStartTime()`, which replace the script versions in a request.

## Deliberate differences

- `this.sessionStorage` other than `memory`, `this.sessionType` and `this.setClientCookies` are stored in the metadata and
  change nothing in a script run.
- The web server calls `onSessionEnd` when a session times out or is replaced. BoxLang's MiniServer did not in the probes,
  which looks like a gap there, and the web tests of this project already pin the call.
- The second `onSessionEnd` of a rotate is kept because BoxLang does it, even though it looks unintended.
