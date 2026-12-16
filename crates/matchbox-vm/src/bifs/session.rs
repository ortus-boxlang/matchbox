//! The session scope: what a session is, how a script run starts and ends one, and `sessionRotate()`,
//! `sessionInvalidate()` and `sessionStartTime()`.
//!
//! A session is a struct tagged `session` with the four keys BoxLang gives it (`sessionId`, `jsessionID`, `timeCreated`,
//! `lastVisit`). [`new_scope`] makes one, and both hosts use it: the front end that wraps a script in its
//! `Application.bx` (`__bxSessionStart`, `__bxSessionEnd`, this module) and the web server, which keeps its sessions
//! between requests and registers its own `sessionRotate()` over the one here.
//!
//! A script run is one request, so it has one session: it starts after `onApplicationStart`, and ends after the request
//! hooks and before `onApplicationEnd`. The hooks run in the order BoxLang runs them, and an error in `onSessionEnd` is
//! dropped.

use crate::types::{BxValue, BxVM};

/// VM global that holds the `Application.bx` instance whose session hooks the script run calls.
const SESSION_APPLICATION: &str = "__mb_session_application";

/// The keys every session has, which `sessionInvalidate()` leaves and `sessionRotate()` does not carry over.
const BASE_KEYS: [&str; 4] = ["sessionId", "jsessionID", "timeCreated", "lastVisit"];

/// The id of a session of the application `application` with the cookie value `uuid`: `<application>:<uuid>`.
pub fn session_id(application: &str, uuid: &str) -> String {
    format!("{application}:{uuid}")
}

/// A new session scope for the application `application`: a struct tagged `session` with the four keys of a session,
/// both dates set to now. `uuid` is the id the client knows (the value of the `jsessionid` cookie).
pub fn new_scope(vm: &mut dyn BxVM, application: &str, uuid: &str) -> usize {
    let scope = vm.struct_new();
    vm.struct_set_scope(scope, "session");
    for (key, value) in [("sessionId", session_id(application, uuid)), ("jsessionID", uuid.to_string())] {
        let value = BxValue::new_ptr(vm.string_new(value));
        vm.struct_set(scope, key, value);
    }
    let now = BxValue::new_ptr(vm.datetime_new(chrono::Utc::now()));
    vm.struct_set(scope, "timeCreated", now);
    vm.struct_set(scope, "lastVisit", now);
    scope
}

/// Calls the session hook `name` of the listener when it has one. A missing hook does nothing.
///
/// # Errors
///
/// What the hook throws.
fn call_hook(vm: &mut dyn BxVM, listener: BxValue, name: &str, args: Vec<BxValue>) -> Result<(), String> {
    if !vm.has_method_by_value(listener, name) {
        return Ok(());
    }
    let chunk = vm.current_chunk().ok_or_else(|| "No chunk is executing".to_string())?;
    vm.call_method_by_value(listener, name, args, chunk).map(|_| ())
}

/// The application instance of the session of this run, when sessions are on.
fn listener(vm: &dyn BxVM) -> Option<BxValue> {
    vm.get_global_value(SESSION_APPLICATION).filter(|value| !value.is_null())
}

/// `__bxSessionEnabled( settings )`: whether the `sessionManagement` setting of the application is on.
///
/// # Errors
///
/// When `settings` is missing.
pub fn enabled(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let settings = args.first().and_then(|value| value.as_gc_id()).ok_or("__bxSessionEnabled() expects the settings")?;
    let setting = vm.struct_get(settings, "sessionManagement");
    let on = !setting.is_null() && vm.cast_value_to_type(setting, "boolean").map(|value| value.as_bool()).unwrap_or(false);
    Ok(BxValue::new_bool(on))
}

/// `__bxSessionStart( app, applicationName )`: starts the session of the run. It becomes the `session` scope and
/// `onSessionStart( jsessionID )` runs.
///
/// # Errors
///
/// What `onSessionStart` throws. The session exists by then, so `__bxSessionEnd()` still ends it.
pub fn start(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let [app, name] = args else {
        return Err("__bxSessionStart() expects (app, applicationName)".to_string());
    };
    let name = vm.to_string(*name);
    vm.insert_global(SESSION_APPLICATION.to_string(), *app);
    open(vm, *app, &name, None)?;
    Ok(BxValue::new_null())
}

/// Makes a session the `session` scope and runs `onSessionStart`. `carried` are the values the new session keeps.
fn open(vm: &mut dyn BxVM, app: BxValue, application: &str, carried: Option<Vec<(String, BxValue)>>) -> Result<(), String> {
    let uuid = uuid::Uuid::new_v4().to_string();
    let scope = new_scope(vm, application, &uuid);
    for (key, value) in carried.into_iter().flatten() {
        vm.struct_set(scope, &key, value);
    }
    vm.insert_global("session".to_string(), BxValue::new_ptr(scope));
    let uuid = BxValue::new_ptr(vm.string_new(uuid));
    call_hook(vm, app, "onSessionStart", vec![uuid])
}

/// `__bxSessionEnd( application )`: ends the session of the run with `onSessionEnd( session, application )`. An error
/// in the hook is dropped.
pub fn end(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if let (Some(app), Some(session), Some(application)) = (listener(vm), vm.get_global_value("session"), args.first()) {
        let _ = call_hook(vm, app, "onSessionEnd", vec![session, *application]);
    }
    Ok(BxValue::new_null())
}

/// Ends the current session and starts another one, as BoxLang does for `sessionRotate()` and `sessionInvalidate()`:
/// `onSessionEnd` for the session, a second `onSessionEnd` for an empty session scope (which BoxLang does), then
/// `onSessionStart` for the new session. `keep` carries the values of the old session over to the new one.
fn renew(vm: &mut dyn BxVM, app: BxValue, keep: bool) -> Result<(), String> {
    let old = vm.get_global_value("session").and_then(|value| value.as_gc_id());
    let application = vm.get_global_value("application").unwrap_or_else(BxValue::new_null);
    let mut carried = Vec::new();
    let mut name = String::new();
    if let Some(old) = old {
        let id = vm.struct_get(old, "sessionId");
        name = vm.to_string(id).rsplit_once(':').map(|(name, _)| name.to_string()).unwrap_or_default();
        if keep {
            for key in vm.struct_key_array(old) {
                if !BASE_KEYS.iter().any(|base| base.eq_ignore_ascii_case(&key)) {
                    carried.push((key.clone(), vm.struct_get(old, &key)));
                }
            }
        }
        let _ = call_hook(vm, app, "onSessionEnd", vec![BxValue::new_ptr(old), application]);
    }
    let empty = vm.struct_new();
    vm.struct_set_scope(empty, "session");
    let _ = call_hook(vm, app, "onSessionEnd", vec![BxValue::new_ptr(empty), application]);
    open(vm, app, &name, Some(carried))
}

/// `sessionRotate()`: a new session id for the same data. Does nothing when sessions are off, as on the JVM.
///
/// # Errors
///
/// What `onSessionStart` throws.
pub fn rotate(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    if let Some(app) = listener(vm) {
        renew(vm, app, true)?;
    }
    Ok(BxValue::new_null())
}

/// `sessionInvalidate()`: a new session with no data.
///
/// # Errors
///
/// When sessions are off, or what `onSessionStart` throws.
pub fn invalidate(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let app = listener(vm).ok_or("No session to invalidate.  Is session management enabled?")?;
    renew(vm, app, false)?;
    Ok(BxValue::new_null())
}

/// `sessionStartTime()`: when the session was created, or now when sessions are off.
pub fn start_time(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    if listener(vm).is_some()
        && let Some(session) = vm.get_global_value("session").and_then(|value| value.as_gc_id())
    {
        return Ok(vm.struct_get(session, "timeCreated"));
    }
    Ok(BxValue::new_ptr(vm.datetime_new(chrono::Utc::now())))
}
