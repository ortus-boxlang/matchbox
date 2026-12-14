//! The script side of the scheduler: `schedulerNew()` and the other `scheduler*` BIFs, the scheduler
//! object, and the task object with BoxLang's `ScheduledTask` DSL.
//!
//! The rules live in [`crate::scheduler`]. This module turns script values into calls on them,
//! keeps the script's callbacks rooted, runs a task (hooks, body, statistics) and wraps errors the
//! way BoxLang does.

use crate::scheduler::record::{RunOutcome, RunStart};
use crate::scheduler::cluster::{self, ClusterConfig};
use crate::scheduler::scheduler::{SchedulerCore, StartSkip, TaskStart};
use crate::scheduler::settings::{SchedulerSettings, SecuritySettings};
use crate::scheduler::task::{Plan, PlanKind, TaskSpec, WhenGate};
use crate::scheduler::time::{Clock, SystemClock, TimeUnit, ZoneId};
use crate::types::{BxNativeObject, BxVM, BxValue, NativeBif};
use crate::vm::gc::RootedValue;
use chrono::{DateTime, NaiveDateTime, Utc};
use web_time::{Duration, Instant};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::cache::{application_name, attempt_of, object, string, typed_error};

/// The script values a task keeps, rooted so the collector leaves them alone.
#[derive(Default)]
struct Payload {
    /// What `call()` was given: a function, or an object whose `method` is called.
    body: Option<Rc<RootedValue>>,
    /// The method called on an object body.
    method: String,
    /// `before( function( task ) )`.
    before: Option<Rc<RootedValue>>,
    /// `after( function( task, result ) )`.
    after: Option<Rc<RootedValue>>,
    /// `onSuccess( function( task, result ) )`.
    on_success: Option<Rc<RootedValue>>,
    /// `onFailure( function( task, exception ) )`.
    on_failure: Option<Rc<RootedValue>>,
    /// `when( function( task ) )`.
    when: Option<Rc<RootedValue>>,
    /// The metadata struct, created when first needed.
    meta: Option<Rc<RootedValue>>,
    /// The result of the last run, `None` for none.
    last_result: Option<Rc<RootedValue>>,
    /// What the driver does for the task, `None` until the scheduler starts.
    plan: Option<Plan>,
    /// When the next tick is due, `None` once a task that runs once has run.
    next_due: Option<Instant>,
    /// When the run in progress started.
    run_started: Option<Instant>,
    /// The fibers of the runs in progress that the task's loop started, to interrupt them.
    fibers: Vec<usize>,
}

impl std::fmt::Debug for Payload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Payload")
    }
}

/// A scheduler of the script and the tasks it holds.
type Shared = Rc<RefCell<SchedulerCore<Payload>>>;

thread_local! {
    /// The schedulers of this VM by name, in registration order. A VM runs on one thread.
    static SCHEDULERS: RefCell<Vec<(String, Shared)>> = const { RefCell::new(Vec::new()) };
    /// The script function each task runs as a fiber, handed over by the prelude's `schedulerNew`.
    static LOOP: RefCell<Option<Rc<RootedValue>>> = const { RefCell::new(None) };
    /// The scheduler class instance of a scheduler, keyed by the address of the scheduler (it can be
    /// renamed while the class configures it). It receives the `onStartup`, `onShutdown` and
    /// `*AnyTask*` hooks.
    static TARGETS: RefCell<Vec<(usize, Rc<RootedValue>)>> = const { RefCell::new(Vec::new()) };
    /// The cluster settings of `boxlang.json`, `None` when this node is not configured.
    static CLUSTER: RefCell<Option<ClusterConfig>> = const { RefCell::new(None) };
    /// The script function that proves the coordination cache works, handed over by `schedulerNew`.
    static PROBE: RefCell<Option<Rc<RootedValue>>> = const { RefCell::new(None) };
    /// The script function that waits for the runs in progress when a scheduler shuts down.
    static DRAIN: RefCell<Option<Rc<RootedValue>>> = const { RefCell::new(None) };
    /// The `scheduler` settings of the configuration.
    static SETTINGS: RefCell<SchedulerSettings> = RefCell::new(SchedulerSettings::default());
    /// The task load of this node over the last minute, published in its node record.
    static LOAD: RefCell<cluster::LoadWindow> = RefCell::new(cluster::LoadWindow::default());
    /// The `security` settings: the key that encrypts the credentials of persisted tasks.
    static SECURITY: RefCell<SecuritySettings> = RefCell::new(SecuritySettings::default());
    /// The MatchBox home, where the default tasks file lives.
    static HOME: RefCell<std::path::PathBuf> = const { RefCell::new(std::path::PathBuf::new()) };
}

/// The file `bx:schedule` keeps its tasks in: `scheduler.tasksFile`, or `config/tasks.json` in the MatchBox home.
pub fn tasks_file() -> std::path::PathBuf {
    let mut home = HOME.with(|h| h.borrow().clone());
    if home.as_os_str().is_empty() {
        // A thread nobody configured has no MatchBox home: never resolve the default under the filesystem root.
        home = std::env::temp_dir().join("matchbox-unconfigured-home");
    }
    let configured = settings().tasks_file.unwrap_or_else(|| "${boxlang-home}/config/tasks.json".to_string());
    let expanded = configured.replace("${boxlang-home}", &home.to_string_lossy()).replace("${matchbox-home}", &home.to_string_lossy());
    let path = std::path::PathBuf::from(expanded);
    std::path::absolute(&path).unwrap_or(path)
}

/// Whether the scheduler service has anything to start when the runtime starts: scheduler classes
/// in `scheduler.schedulers`, or a tasks file with at least one task. A missing, empty or unreadable
/// file is no work (the loader reports a corrupt file when it reads it).
pub fn has_startup_work() -> bool {
    if !settings().schedulers.is_empty() {
        return true;
    }
    std::fs::read_to_string(tasks_file())
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.as_array().map(|tasks| !tasks.is_empty()))
        .unwrap_or(false)
}

/// A `bx:schedule` call made on another thread, waiting for the scheduler thread's answer. Only owned
/// text crosses: the attributes as JSON in, the result as JSON out.
struct RemoteCall {
    /// The attributes of the call, as JSON.
    request: String,
    /// Where the scheduler thread sends the result as JSON, or the message of the error.
    reply: std::sync::mpsc::Sender<Result<String, String>>,
}

/// The way into the scheduler thread, once it serves calls.
static REMOTE: std::sync::Mutex<Option<std::sync::mpsc::Sender<RemoteCall>>> = std::sync::Mutex::new(None);

thread_local! {
    /// The calls waiting for this thread: set on the scheduler thread, which serves them.
    static INBOX: RefCell<Option<std::sync::mpsc::Receiver<RemoteCall>>> = const { RefCell::new(None) };
    /// The calls this thread took and has not answered, by id.
    static PENDING: RefCell<HashMap<u64, std::sync::mpsc::Sender<Result<String, String>>>> = RefCell::new(HashMap::new());
    /// The id of the next call this thread takes.
    static NEXT_CALL: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// The inbox of the scheduler thread, opened before the thread runs so no call is missed while it starts.
pub struct RemoteInbox(std::sync::mpsc::Receiver<RemoteCall>);

/// Opens the way for other threads to send `bx:schedule` calls to the scheduler thread (the server's scheduler
/// service). From now on a call waits for the thread to serve it, which it does once it runs [`RemoteInbox::serve`].
pub fn open_remote_calls() -> RemoteInbox {
    let (sender, receiver) = std::sync::mpsc::channel();
    if let Ok(mut remote) = REMOTE.lock() {
        *remote = Some(sender);
    }
    RemoteInbox(receiver)
}

impl RemoteInbox {
    /// Makes this thread the one that serves the calls: it takes them with `__bxSchedulerRemoteNext()` and answers them.
    pub fn serve(self) {
        INBOX.with(|i| *i.borrow_mut() = Some(self.0));
    }
}

/// Stops serving calls. Callers that wait for an answer get an error, and later calls too.
pub fn stop_serving_remote_calls() {
    if let Ok(mut remote) = REMOTE.lock() {
        *remote = None;
    }
    INBOX.with(|i| *i.borrow_mut() = None);
    PENDING.with(|p| p.borrow_mut().clear());
}

/// `__bxSchedulerRemote()`: whether `bx:schedule` has to go to the scheduler thread: it serves calls and
/// this is another thread, a request's VM on the server.
fn remote_enabled(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let served = REMOTE.lock().map(|r| r.is_some()).unwrap_or(false);
    let here = INBOX.with(|i| i.borrow().is_some());
    Ok(BxValue::new_bool(served && !here))
}

/// `__bxSchedulerRemoteCall( json )`: sends the attributes of a `bx:schedule` call to the scheduler thread and
/// waits for its answer: the result as JSON (empty for none). The error the scheduler raises is raised here.
fn remote_call(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let request = text_arg(vm, args, 0, "");
    let sender = REMOTE.lock().ok().and_then(|r| r.clone());
    let Some(sender) = sender else { return Err(typed_error(vm, "Application", "The scheduler service is not running".to_string())) };
    let (reply, answer) = std::sync::mpsc::channel();
    if sender.send(RemoteCall { request, reply }).is_err() {
        return Err(typed_error(vm, "Application", "The scheduler service is not running".to_string()));
    }
    match answer.recv_timeout(Duration::from_secs(120)) {
        Ok(Ok(json)) => Ok(string(vm, json)),
        Ok(Err(message)) => Err(typed_error(vm, "Application", message)),
        Err(_) => Err(typed_error(vm, "Application", "The scheduler service did not answer".to_string())),
    }
}

/// `__bxSchedulerRemoteNext()`: the next call waiting for this thread as `{ id, request }`, or null.
fn remote_next(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let call = INBOX.with(|i| i.borrow().as_ref().and_then(|receiver| receiver.try_recv().ok()));
    let Some(call) = call else { return Ok(BxValue::new_null()) };
    let id = NEXT_CALL.with(|n| n.replace(n.get() + 1));
    PENDING.with(|p| p.borrow_mut().insert(id, call.reply));
    let result = vm.struct_new();
    vm.struct_set(result, "id", BxValue::new_number(id as f64));
    let request = string(vm, call.request);
    vm.struct_set(result, "request", request);
    Ok(BxValue::new_ptr(result))
}

/// `__bxSchedulerRemoteReply( id, json, error )`: answers a call taken with `__bxSchedulerRemoteNext()`: with the
/// error when there is one, else with the result as JSON.
fn remote_reply(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let id = number_arg(vm, args, 0, 0.0) as u64;
    let (json, error) = (text_arg(vm, args, 1, ""), text_arg(vm, args, 2, ""));
    if let Some(reply) = PENDING.with(|p| p.borrow_mut().remove(&id)) {
        let _ = reply.send(if error.is_empty() { Ok(json) } else { Err(error) });
    }
    Ok(BxValue::new_null())
}

/// `__bxSchedulerRuntimeEnded()`: tells the task fibers the runtime ended, so a scheduler started afterwards stops at once.
fn end_bif(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    set_ended(true);
    Ok(BxValue::new_null())
}

/// `__bxSchedulerLog( level, text )`: writes a line of the scheduler's log.
fn log_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let (level, text) = (text_arg(vm, args, 0, "information"), text_arg(vm, args, 1, ""));
    log_line(&level, &text);
    Ok(BxValue::new_null())
}

/// `__bxSchedulerBootPaths()`: the paths of `scheduler.schedulers`, made absolute.
fn boot_paths(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let array = vm.array_new();
    for path in settings().schedulers {
        let path = std::path::PathBuf::from(path);
        let absolute = std::path::absolute(&path).unwrap_or(path);
        let value = string(vm, absolute.to_string_lossy().to_string());
        vm.array_push(array, value);
    }
    Ok(BxValue::new_ptr(array))
}

/// How long a change of the tasks file must stay quiet before it is reloaded, like the 500 ms debounce
/// of BoxLang's watcher.
const WATCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(500);

/// How long after the service wrote the tasks file itself that a change is taken for its own write, as
/// BoxLang's `SELF_WRITE_GRACE_MS`.
const WATCH_SELF_WRITE_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// What the file system thread tells the scheduler about the tasks file.
#[derive(Default)]
struct WatchState {
    /// When the file last changed, until the change is handled.
    pending: Option<std::time::Instant>,
    /// When the service last wrote the file itself.
    self_write: Option<std::time::Instant>,
}

#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
mod tasks_watch {
    use super::{WATCH_DEBOUNCE, WATCH_SELF_WRITE_GRACE, WatchState};
    use notify::{RecursiveMode, Watcher};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    thread_local! {
        /// The running watcher of this thread, with the state its file system thread writes to.
        static WATCH: std::cell::RefCell<Option<(notify::RecommendedWatcher, Arc<Mutex<WatchState>>)>> = const { std::cell::RefCell::new(None) };
    }

    /// Watches the directory of the tasks file, like BoxLang's watcher: a file that does not exist yet
    /// is noticed when it is created. Returns whether the watcher runs.
    ///
    /// # Errors
    ///
    /// Fails with the message of the file system when the directory cannot be created or watched.
    pub(super) fn start(file: &std::path::Path) -> Result<bool, String> {
        if WATCH.with(|w| w.borrow().is_some()) {
            return Ok(true);
        }
        let dir = file.parent().ok_or("The tasks file has no directory")?.to_path_buf();
        let name = file.file_name().map(|n| n.to_os_string()).ok_or("The tasks file has no name")?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot create the tasks directory: {e}"))?;
        let state = Arc::new(Mutex::new(WatchState::default()));
        let shared = state.clone();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            let relevant = matches!(event.kind, notify::EventKind::Create(_) | notify::EventKind::Modify(_));
            if relevant && event.paths.iter().any(|p| p.file_name() == Some(name.as_os_str())) {
                if let Ok(mut state) = shared.lock() {
                    state.pending = Some(Instant::now());
                }
            }
        })
        .map_err(|e| format!("Cannot watch the tasks file: {e}"))?;
        watcher.watch(&dir, RecursiveMode::NonRecursive).map_err(|e| format!("Cannot watch the tasks file: {e}"))?;
        WATCH.with(|w| *w.borrow_mut() = Some((watcher, state)));
        Ok(true)
    }

    /// Whether the watcher runs.
    pub(super) fn running() -> bool {
        WATCH.with(|w| w.borrow().is_some())
    }

    /// Stops the watcher.
    pub(super) fn stop() {
        WATCH.with(|w| *w.borrow_mut() = None);
    }

    /// Notes that the service wrote the file, so the change it causes is not reloaded.
    pub(super) fn self_write() {
        WATCH.with(|w| {
            if let Some((_, state)) = w.borrow().as_ref() {
                if let Ok(mut state) = state.lock() {
                    state.self_write = Some(Instant::now());
                }
            }
        });
    }

    /// Whether the file changed outside the service and the change has been quiet for the debounce
    /// time. A change within the self-write grace window is dropped.
    pub(super) fn changed() -> bool {
        WATCH.with(|w| {
            let guard = w.borrow();
            let Some((_, state)) = guard.as_ref() else { return false };
            let Ok(mut state) = state.lock() else { return false };
            let Some(at) = state.pending else { return false };
            if at.elapsed() < WATCH_DEBOUNCE {
                return false;
            }
            state.pending = None;
            !state.self_write.is_some_and(|written| written.elapsed() < WATCH_SELF_WRITE_GRACE)
        })
    }
}

#[cfg(any(target_family = "wasm", target_os = "espidf"))]
mod tasks_watch {
    //! There is no file watching on this target.
    pub(super) fn start(_file: &std::path::Path) -> Result<bool, String> {
        Ok(false)
    }
    pub(super) fn running() -> bool {
        false
    }
    pub(super) fn stop() {}
    pub(super) fn self_write() {}
    pub(super) fn changed() -> bool {
        false
    }
}

/// `__bxSchedulerWatchStart()`: starts watching the tasks file when `scheduler.reloadOnChange` is on.
/// Returns whether a watcher runs.
fn watch_start(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    if !settings().reload_on_change {
        return Ok(BxValue::new_bool(false));
    }
    Ok(BxValue::new_bool(tasks_watch::start(&tasks_file()).unwrap_or(false)))
}

/// `__bxSchedulerWatching()`: whether the tasks file is being watched.
fn watch_running(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    Ok(BxValue::new_bool(tasks_watch::running()))
}

/// `__bxSchedulerWatchChanged()`: whether the tasks file changed outside the service since the last call.
fn watch_changed(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    Ok(BxValue::new_bool(tasks_watch::changed()))
}

/// `__bxSchedulerWatchSelfWrite()`: notes that the service wrote the tasks file.
fn watch_self_write(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    tasks_watch::self_write();
    Ok(BxValue::new_null())
}

/// `__bxSchedulerWatchStop()`: stops watching the tasks file.
fn watch_stop(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    tasks_watch::stop();
    Ok(BxValue::new_null())
}

/// Whether the service should start when the runtime starts: there is work, or the tasks file is
/// watched (a file that appears later has to be noticed).
pub fn has_startup_work_or_watch() -> bool {
    has_startup_work() || settings().reload_on_change
}

/// `__bxSchedulerSecurity()`: the key settings for the credentials of persisted tasks: `seed` (empty when
/// the configuration has none), `algorithm` and `seedFile`, the file the key is kept in otherwise.
fn security_settings(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let security = SECURITY.with(|s| s.borrow().clone());
    let home = HOME.with(|h| h.borrow().clone());
    let result = vm.struct_new();
    let seed = string(vm, security.secret_seed.unwrap_or_default());
    vm.struct_set(result, "seed", seed);
    let algorithm = string(vm, security.secret_algorithm);
    vm.struct_set(result, "algorithm", algorithm);
    let file = string(vm, home.join("config").join(".seed").to_string_lossy().to_string());
    vm.struct_set(result, "seedFile", file);
    Ok(BxValue::new_ptr(result))
}

/// `__bxSchedulerRestrict( file )`: lets only the owner read a file, which the key file needs. Does nothing where there are no file modes.
fn restrict_file(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = text_arg(vm, args, 0, "");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| format!("Cannot restrict [{path}]: {e}"))?;
    }
    #[cfg(not(unix))]
    let _ = (vm, args);
    Ok(BxValue::new_null())
}

/// `__bxSchedulerTasksFile()`: the path of the tasks file.
fn tasks_file_bif(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    Ok(string(vm, tasks_file().to_string_lossy().to_string()))
}

/// The `scheduler` settings of the configuration.
pub fn settings() -> SchedulerSettings {
    SETTINGS.with(|s| s.borrow().clone())
}

/// Hands the `cluster`, `scheduler` and `caches` settings of the merged `boxlang.json` to the
/// scheduler and the cache. The command line calls this once at startup.
///
/// # Errors
///
/// Fails with the message of a setting that has a value BoxLang would reject.
pub fn configure(config: &serde_json::Value, home: &std::path::Path) -> Result<(), String> {
    HOME.with(|h| *h.borrow_mut() = home.to_path_buf());
    set_cluster_config(Some(ClusterConfig::from_json(config)?));
    let settings = SchedulerSettings::from_json(config)?;
    SETTINGS.with(|s| *s.borrow_mut() = settings);
    SECURITY.with(|s| *s.borrow_mut() = SecuritySettings::from_json(config));
    Ok(())
}

/// Sets the cluster settings that tasks use to decide whether to coordinate through a cache. The
/// command line calls this with what it read from `boxlang.json`.
pub fn set_cluster_config(config: Option<ClusterConfig>) {
    CLUSTER.with(|c| *c.borrow_mut() = config);
}

/// The cluster settings of this process, `None` when there are none.
fn cluster_config() -> Option<ClusterConfig> {
    CLUSTER.with(|c| c.borrow().clone())
}

/// The class BoxLang's messages name when a method with a checked exception fails.
const TASK_CLASS: &str = "ortus.boxlang.runtime.async.tasks.ScheduledTask";

/// Raises an error the way BoxLang types it, by the message it carries: a time that is not `HH:mm`
/// is a checked exception that the method call wraps, Java date errors have their own types, and the
/// rest are application errors.
fn scheduler_error(vm: &mut dyn BxVM, method: &str, message: String) -> String {
    if message.starts_with("Invalid time representation") {
        let wrapped = format!("Error invoking method {method}() for class {TASK_CLASS}. Due to: {message}");
        typed_error(vm, "InvalidAttributeValueException", wrapped)
    } else if message.starts_with("Invalid value for ") || message.starts_with("Invalid date ") {
        typed_error(vm, "DateTimeException", message)
    } else if message.starts_with("Text '") || message.starts_with("Unknown time-zone ID") || message.starts_with("Invalid ID for ") || message.starts_with("Zone offset") {
        typed_error(vm, "DateTimeException", message)
    } else {
        typed_error(vm, "Application", message)
    }
}

/// The current instant.
fn now() -> DateTime<Utc> {
    SystemClock.now()
}

/// A script date from a local time in `zone`.
fn local_date(vm: &mut dyn BxVM, zone: &ZoneId, local: NaiveDateTime) -> BxValue {
    BxValue::new_ptr(vm.datetime_new(zone.to_utc(local)))
}

/// A date, or null for none.
fn optional_date(vm: &mut dyn BxVM, zone: &ZoneId, local: Option<NaiveDateTime>) -> BxValue {
    local.map_or_else(BxValue::new_null, |l| local_date(vm, zone, l))
}

/// A `TimeUnit` as scripts print it: `SECONDS`.
#[derive(Debug)]
struct TimeUnitObject(TimeUnit);

impl BxNativeObject for TimeUnitObject {
    fn display_string(&self) -> Option<String> {
        Some(self.0.to_string())
    }
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }
    fn set_property(&mut self, _name: &str, _value: BxValue) {}
    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, _args: &[BxValue]) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            "tostring" | "name" => Ok(string(vm, self.0.to_string())),
            _ => Err(format!("TimeUnit method '{name}' not found")),
        }
    }
}

/// A `ZoneId` as scripts print it: `UTC`, `America/New_York`.
#[derive(Debug)]
struct ZoneObject(ZoneId);

impl BxNativeObject for ZoneObject {
    fn display_string(&self) -> Option<String> {
        Some(self.0.id().to_string())
    }
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }
    fn set_property(&mut self, _name: &str, _value: BxValue) {}
    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, _args: &[BxValue]) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            "tostring" | "getid" => Ok(string(vm, self.0.id().to_string())),
            _ => Err(format!("ZoneId method '{name}' not found")),
        }
    }
}

/// A text argument, or `fallback` when it is missing.
fn text_arg(vm: &dyn BxVM, args: &[BxValue], index: usize, fallback: &str) -> String {
    args.get(index).filter(|v| !v.is_null()).map_or_else(|| fallback.to_string(), |v| vm.to_string(*v))
}

/// A number argument, or `fallback` when it is missing.
fn number_arg(vm: &dyn BxVM, args: &[BxValue], index: usize, fallback: f64) -> f64 {
    match args.get(index) {
        Some(v) if v.is_number() => v.as_number(),
        Some(v) if v.is_int() => f64::from(v.as_int()),
        Some(v) if !v.is_null() => vm.to_string(*v).parse().unwrap_or(fallback),
        _ => fallback,
    }
}

/// Roots a script value to keep it, or `None` for null.
fn root(vm: &mut dyn BxVM, args: &[BxValue], index: usize) -> Result<Option<Rc<RootedValue>>, String> {
    match args.get(index) {
        Some(v) if !v.is_null() => vm.retain_value(*v).map(Some),
        _ => Ok(None),
    }
}

// ----------------------------------------------------------------------------
// The task object
// ----------------------------------------------------------------------------

/// A task as scripts hold it: the scheduler and the task's name. Every call looks the record up again.
#[derive(Debug)]
struct TaskObject {
    /// The scheduler the task belongs to.
    scheduler: Shared,
    /// The task's name.
    name: String,
}

impl TaskObject {
    /// Runs `change` on the task's spec and works the first run out again when the call asked for it.
    fn with_spec<R>(&self, change: impl FnOnce(&mut TaskSpec, NaiveDateTime, DateTime<Utc>) -> R) -> Result<R, String> {
        let mut core = self.scheduler.borrow_mut();
        let record = core.record_mut(&self.name)?;
        let utc = now();
        let local = record.spec.timezone.to_local(utc);
        let result = change(&mut record.spec, local, utc);
        record.sync_first_run(local);
        Ok(result)
    }

    /// Reads from the task's spec.
    fn read<R>(&self, read: impl FnOnce(&TaskSpec) -> R) -> Result<R, String> {
        let core = self.scheduler.borrow();
        Ok(read(&core.record(&self.name)?.spec))
    }

    /// Changes the payload.
    fn payload<R>(&self, change: impl FnOnce(&mut Payload) -> R) -> Result<R, String> {
        let mut core = self.scheduler.borrow_mut();
        Ok(change(&mut core.record_mut(&self.name)?.payload))
    }
}

impl BxNativeObject for TaskObject {
    fn display_string(&self) -> Option<String> {
        Some(format!("ScheduledTask[{}]", self.name))
    }

    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        let lower = name.to_ascii_lowercase();
        let this = BxValue::new_ptr(id);
        let display = name.to_string();
        let fail = |vm: &mut dyn BxVM, message: String| Err(scheduler_error(vm, &display, message));
        // The DSL setters that return the task.
        let outcome: Option<Result<(), String>> = match lower.as_str() {
            "every" => {
                let (period, unit) = (number_arg(vm, args, 0, 0.0), args.get(1).map(|u| vm.to_string(*u)));
                Some(self.with_spec(|s, _, _| match &unit {
                    Some(unit) => s.every_text(period, unit),
                    None => s.every(period as i64, TimeUnit::Milliseconds),
                })?)
            }
            "everysecond" => Some(self.with_spec(|s, _, _| s.every_second())?),
            "everyminute" => Some(self.with_spec(|s, _, _| s.every_minute())?),
            "everyhour" => Some(self.with_spec(|s, _, _| s.every_hour())?),
            "everyhourat" => {
                let minutes = number_arg(vm, args, 0, 0.0) as i64;
                Some(self.with_spec(|s, now, _| s.every_hour_at(minutes, now))?)
            }
            "everyday" => Some(self.with_spec(|s, now, _| s.every_day(now))?),
            "everydayat" => {
                let time = text_arg(vm, args, 0, "00:00");
                Some(self.with_spec(|s, now, _| s.every_day_at(&time, now))?)
            }
            "everyweek" => Some(self.with_spec(|s, now, _| s.every_week(now))?),
            "everyweekon" => {
                let (day, time) = (number_arg(vm, args, 0, 7.0) as i64, text_arg(vm, args, 1, "00:00"));
                Some(self.with_spec(|s, now, _| s.every_week_on(day, &time, now))?)
            }
            "everymonth" => Some(self.with_spec(|s, now, _| s.every_month(now))?),
            "everymonthon" => {
                let (day, time) = (number_arg(vm, args, 0, 1.0) as i64, text_arg(vm, args, 1, "00:00"));
                Some(self.with_spec(|s, now, _| s.every_month_on(day, &time, now))?)
            }
            "everyyear" => Some(self.with_spec(|s, now, _| s.every_year_on(1, 1, "00:00", now))?),
            "everyyearon" => {
                let (month, day, time) = (number_arg(vm, args, 0, 1.0) as i64, number_arg(vm, args, 1, 1.0) as i64, text_arg(vm, args, 2, "00:00"));
                Some(self.with_spec(|s, now, _| s.every_year_on(month, day, &time, now))?)
            }
            "onweekdays" | "onweekends" => {
                let time = text_arg(vm, args, 0, "00:00");
                let weekdays = lower == "onweekdays";
                Some(self.with_spec(|s, now, _| if weekdays { s.on_weekdays(&time, now) } else { s.on_weekends(&time, now) })?)
            }
            "onmondays" | "ontuesdays" | "onwednesdays" | "onthursdays" | "onfridays" | "onsaturdays" | "onsundays" => {
                let day = ["onmondays", "ontuesdays", "onwednesdays", "onthursdays", "onfridays", "onsaturdays", "onsundays"].iter().position(|d| *d == lower).unwrap_or(0) as i64 + 1;
                let time = text_arg(vm, args, 0, "00:00");
                Some(self.with_spec(|s, now, _| s.every_week_on(day, &time, now))?)
            }
            "onfirstbusinessdayofthemonth" | "onlastbusinessdayofthemonth" => {
                let time = text_arg(vm, args, 0, "00:00");
                let first = lower.starts_with("onfirst");
                Some(self.with_spec(|s, now, _| if first { s.on_first_business_day_of_the_month(&time, now) } else { s.on_last_business_day_of_the_month(&time, now) })?)
            }
            "delay" => {
                let (delay, unit) = (number_arg(vm, args, 0, 0.0) as i64, args.get(1).map(|u| vm.to_string(*u)));
                Some(self.with_spec(|s, _, _| match &unit {
                    Some(unit) => s.delay_text(delay, unit),
                    None => {
                        s.delay(delay, TimeUnit::Milliseconds, false);
                        Ok(())
                    }
                })?)
            }
            "spaceddelay" => {
                // BoxLang only has spacedDelay( long ): a unit is a Java TimeUnit a script cannot give.
                if args.len() > 1 {
                    return Err(typed_error(vm, "Application", format!("Error getting method [spacedDelay] for class [{TASK_CLASS}]")));
                }
                let delay = number_arg(vm, args, 0, 0.0) as i64;
                Some(self.with_spec(|s, _, _| {
                    s.spaced_delay(delay, TimeUnit::Milliseconds);
                    Ok(())
                })?)
            }
            "cron" => {
                let expression = text_arg(vm, args, 0, "");
                let result = self.with_spec(|s, _, utc| s.cron(&expression, utc))?;
                if result.is_ok() {
                    let meta_value = string(vm, expression);
                    self.set_meta_key(vm, "cronExpression", meta_value)?;
                }
                Some(result)
            }
            "between" => {
                let (start, end) = (text_arg(vm, args, 0, ""), text_arg(vm, args, 1, ""));
                Some(self.with_spec(|s, _, _| s.between(&start, &end))?)
            }
            "startontime" => {
                let time = text_arg(vm, args, 0, "");
                Some(self.with_spec(|s, _, _| s.start_on_time(&time))?)
            }
            "endontime" => {
                let time = text_arg(vm, args, 0, "");
                Some(self.with_spec(|s, _, _| s.end_on_time(&time))?)
            }
            "starton" => {
                let (date, time) = (text_arg(vm, args, 0, ""), text_arg(vm, args, 1, "00:00"));
                Some(self.with_spec(|s, _, _| s.start_on(&date, &time))?)
            }
            "endon" => {
                let (date, time) = (text_arg(vm, args, 0, ""), text_arg(vm, args, 1, "00:00"));
                Some(self.with_spec(|s, _, _| s.end_on(&date, &time))?)
            }
            "indays" | "inhours" | "inminutes" | "inseconds" | "inmilliseconds" | "inmicroseconds" | "innanoseconds" => {
                let unit = match lower.as_str() {
                    "indays" => TimeUnit::Days,
                    "inhours" => TimeUnit::Hours,
                    "inminutes" => TimeUnit::Minutes,
                    "inseconds" => TimeUnit::Seconds,
                    "inmilliseconds" => TimeUnit::Milliseconds,
                    "inmicroseconds" => TimeUnit::Microseconds,
                    _ => TimeUnit::Nanoseconds,
                };
                Some(self.with_spec(|s, _, _| {
                    s.in_unit(unit);
                    Ok(())
                })?)
            }
            "withnooverlaps" => Some(self.with_spec(|s, _, _| {
                s.with_no_overlaps();
                Ok(())
            })?),
            "ononeserver" => Some(self.with_spec(|s, _, _| {
                s.on_one_server();
                Ok(())
            })?),
            "enable" | "disable" => {
                let disable = lower == "disable";
                Some(self.with_spec(|s, _, _| {
                    if disable { s.disable() } else { s.enable() }
                    Ok(())
                })?)
            }
            "settimezone" => {
                let id = text_arg(vm, args, 0, "");
                Some(self.with_spec(|s, _, _| s.set_timezone(&id))?)
            }
            "setdayofthemonth" | "setdayoftheweek" => {
                let value = number_arg(vm, args, 0, 0.0) as u32;
                let month = lower == "setdayofthemonth";
                Some(self.with_spec(|s, _, _| {
                    if month { s.day_of_month = value } else { s.day_of_week = value }
                    Ok(())
                })?)
            }
            "setweekdays" | "setweekends" | "setfirstbusinessday" | "setlastbusinessday" | "setnooverlaps" | "setdisabled" | "setcluster" => {
                let flag = args.first().is_some_and(|v| v.is_bool() && v.as_bool() || vm.to_string(*v).eq_ignore_ascii_case("true"));
                let which = lower.clone();
                Some(self.with_spec(|s, _, _| {
                    match which.as_str() {
                        "setweekdays" => s.weekdays = flag,
                        "setweekends" => s.weekends = flag,
                        "setfirstbusinessday" => s.first_business_day = flag,
                        "setlastbusinessday" => s.last_business_day = flag,
                        "setnooverlaps" => s.no_overlaps = flag,
                        "setdisabled" => s.disabled = flag,
                        _ => s.cluster = Some(flag),
                    }
                    Ok(())
                })?)
            }
            "setgroup" => {
                let group = text_arg(vm, args, 0, "");
                let mut core = self.scheduler.borrow_mut();
                core.record_mut(&self.name)?.group = group;
                Some(Ok(()))
            }
            "setmethod" => {
                let method = text_arg(vm, args, 0, "run");
                self.payload(|p| p.method = method)?;
                Some(Ok(()))
            }
            _ => None,
        };
        if let Some(result) = outcome {
            return match result {
                Ok(()) => Ok(this),
                Err(message) => fail(vm, message),
            };
        }
        // Callbacks and the body.
        match lower.as_str() {
            "call" => {
                let rooted = root(vm, args, 0)?;
                let method = text_arg(vm, args, 1, "run");
                let mut core = self.scheduler.borrow_mut();
                let record = core.record_mut(&self.name)?;
                record.callable = rooted.is_some();
                record.payload.body = rooted;
                record.payload.method = method;
                return Ok(this);
            }
            "when" | "before" | "after" | "onsuccess" | "onfailure" | "setbeforetask" | "setaftertask" | "setontasksuccess" | "setontaskfailure" | "setwhenpredicate" => {
                let rooted = root(vm, args, 0)?;
                let slot = lower.trim_start_matches("set").to_string();
                let is_when = slot == "when" || slot == "whenpredicate";
                self.payload(|p| match slot.as_str() {
                    "before" | "beforetask" => p.before = rooted,
                    "after" | "aftertask" => p.after = rooted,
                    "onsuccess" | "ontasksuccess" => p.on_success = rooted,
                    "onfailure" | "ontaskfailure" => p.on_failure = rooted,
                    _ => p.when = rooted,
                })?;
                if is_when {
                    self.with_spec(|s, _, _| s.when_user())?;
                }
                return Ok(this);
            }
            "setmeta" => {
                let rooted = root(vm, args, 0)?;
                self.payload(|p| p.meta = rooted)?;
                return Ok(this);
            }
            "setmetakey" => {
                let key = text_arg(vm, args, 0, "");
                let value = args.get(1).copied().unwrap_or_else(BxValue::new_null);
                self.set_meta_key(vm, &key, value)?;
                return Ok(this);
            }
            "deletemetakey" => {
                let key = text_arg(vm, args, 0, "");
                if let Some(meta) = self.meta_id(vm)? {
                    vm.struct_delete(meta, &key);
                }
                return Ok(this);
            }
            "getmetakey" => {
                let key = text_arg(vm, args, 0, "");
                return Ok(match self.meta_id(vm)? {
                    Some(meta) => vm.struct_get(meta, &key),
                    None => BxValue::new_null(),
                });
            }
            "getmeta" => {
                return Ok(match self.meta_id(vm)? {
                    Some(meta) => BxValue::new_ptr(meta),
                    None => {
                        let fresh = vm.struct_new();
                        BxValue::new_ptr(fresh)
                    }
                });
            }
            "run" => {
                let force = args.first().is_some_and(|v| v.is_bool() && v.as_bool());
                run_task(vm, &self.scheduler, &self.name, force, None)?;
                return Ok(this);
            }
            "isconstrained" => {
                let at = match args.first() {
                    Some(v) if !v.is_null() => match crate::scheduler::calendar::parse_local_date_time(&vm.to_string(*v).replace(' ', "T")) {
                        Ok(at) => Some(at),
                        Err(message) => return fail(vm, message),
                    },
                    _ => None,
                };
                return Ok(BxValue::new_bool(self.with_spec(|s, local, _| s.is_constrained(at.unwrap_or(local), None))?));
            }
            "getstats" => return self.stats(vm),
            "getlastresult" => {
                let rooted = self.scheduler.borrow().record(&self.name)?.payload.last_result.clone();
                let value = match rooted {
                    Some(r) => Some(vm.read_retained_value(&r)?),
                    None => None,
                };
                return attempt_of(vm, value);
            }
            _ => {}
        }
        self.getter(vm, &lower, name)
    }
}

impl TaskObject {
    /// The metadata struct of the task, `None` before it has one.
    fn meta_id(&self, vm: &mut dyn BxVM) -> Result<Option<usize>, String> {
        let rooted = self.scheduler.borrow().record(&self.name)?.payload.meta.clone();
        Ok(match rooted {
            Some(r) => vm.read_retained_value(&r)?.as_gc_id(),
            None => None,
        })
    }

    /// Sets a metadata key, creating the struct on first use.
    fn set_meta_key(&self, vm: &mut dyn BxVM, key: &str, value: BxValue) -> Result<(), String> {
        let id = match self.meta_id(vm)? {
            Some(id) => id,
            None => {
                let id = vm.struct_new();
                let rooted = vm.retain_value(BxValue::new_ptr(id))?;
                self.payload(|p| p.meta = Some(rooted))?;
                id
            }
        };
        vm.struct_set(id, key, value);
        Ok(())
    }

    /// The task's stats struct.
    fn stats(&self, vm: &mut dyn BxVM) -> Result<BxValue, String> {
        let (state, zone, name, group) = {
            let core = self.scheduler.borrow();
            let record = core.record(&self.name)?;
            (record.state.clone(), record.spec.timezone.clone(), record.name.clone(), record.group.clone())
        };
        let id = vm.struct_new();
        let put = |vm: &mut dyn BxVM, key: &str, value: BxValue| vm.struct_set(id, key, value);
        let (n, g) = (string(vm, name), string(vm, group));
        put(vm, "name", n);
        put(vm, "group", g);
        let created = local_date(vm, &zone, state.created);
        put(vm, "created", created);
        let last_run = optional_date(vm, &zone, state.last_run);
        put(vm, "lastRun", last_run);
        let next_run = optional_date(vm, &zone, state.next_run);
        put(vm, "nextRun", next_run);
        put(vm, "totalRuns", BxValue::new_number(state.total_runs as f64));
        put(vm, "totalFailures", BxValue::new_number(state.total_failures as f64));
        put(vm, "totalSuccess", BxValue::new_number(state.total_success as f64));
        put(vm, "lastExecutionTime", BxValue::new_number(state.last_execution_ms as f64));
        put(vm, "neverRun", BxValue::new_bool(state.never_run));
        Ok(BxValue::new_ptr(id))
    }

    /// The getters.
    fn getter(&self, vm: &mut dyn BxVM, lower: &str, name: &str) -> Result<BxValue, String> {
        let number = |n: i64| BxValue::new_number(n as f64);
        let unit_object = |vm: &mut dyn BxVM, unit: Option<TimeUnit>| match unit {
            Some(u) => object(vm, TimeUnitObject(u)),
            None => BxValue::new_null(),
        };
        Ok(match lower {
            "getname" => string(vm, self.name.clone()),
            "getgroup" => string(vm, self.scheduler.borrow().record(&self.name)?.group.clone()),
            "getperiod" => number(self.read(|s| s.period)?),
            "getspaceddelay" => number(self.read(|s| s.spaced_delay)?),
            "getinitialdelay" => number(self.read(|s| s.initial_delay)?),
            "gettimeunit" => {
                let unit = self.read(|s| s.time_unit)?;
                unit_object(vm, Some(unit))
            }
            "getinitialdelaytimeunit" => {
                let unit = self.read(|s| s.initial_delay_unit)?;
                unit_object(vm, unit)
            }
            "gettasktime" => string(vm, self.read(|s| s.task_time.clone())?),
            "getstarttime" => string(vm, self.read(|s| s.start_time.clone())?),
            "getendtime" => string(vm, self.read(|s| s.end_time.clone())?),
            "getmethod" => string(vm, self.scheduler.borrow().record(&self.name)?.payload.method.clone()),
            "getcronexpression" => match self.read(|s| s.cron.as_ref().map(|c| c.expression.expression().to_string()))? {
                Some(expression) => string(vm, expression),
                None => BxValue::new_null(),
            },
            "getdayofthemonth" => number(i64::from(self.read(|s| s.day_of_month)?)),
            "getdayoftheweek" => number(i64::from(self.read(|s| s.day_of_week)?)),
            "getweekdays" => BxValue::new_bool(self.read(|s| s.weekdays)?),
            "getweekends" => BxValue::new_bool(self.read(|s| s.weekends)?),
            "getfirstbusinessday" => BxValue::new_bool(self.read(|s| s.first_business_day)?),
            "getlastbusinessday" => BxValue::new_bool(self.read(|s| s.last_business_day)?),
            "isannually" => BxValue::new_bool(self.read(|s| s.annually)?),
            "getannualdate" => match self.read(|s| s.annual_date)? {
                Some((m, d)) => string(vm, format!("--{m:02}-{d:02}")),
                None => BxValue::new_null(),
            },
            "getcluster" => match self.read(|s| s.cluster)? {
                Some(flag) => BxValue::new_bool(flag),
                None => string(vm, ""),
            },
            "getnooverlaps" | "isnooverlaps" => BxValue::new_bool(self.read(|s| s.no_overlaps)?),
            "getoverlap" => match self.read(|s| s.overlap.clone())? {
                Some(o) => string(vm, o),
                None => BxValue::new_null(),
            },
            "isenabled" => BxValue::new_bool(!self.read(|s| s.disabled)?),
            "isdisabled" => BxValue::new_bool(self.read(|s| s.disabled)?),
            "isscheduled" => BxValue::new_bool(self.scheduler.borrow().record(&self.name)?.scheduled_at.is_some()),
            "gettimezone" => {
                let zone = self.read(|s| s.timezone.clone())?;
                object(vm, ZoneObject(zone))
            }
            "getstartondatetime" => {
                let zone = self.read(|s| s.timezone.clone())?;
                let at = self.read(|s| s.start_on)?;
                optional_date(vm, &zone, at)
            }
            "getendondatetime" => {
                let zone = self.read(|s| s.timezone.clone())?;
                let at = self.read(|s| s.end_on)?;
                optional_date(vm, &zone, at)
            }
            _ => return Err(format!("ScheduledTask method '{name}' not found")),
        })
    }
}

// ----------------------------------------------------------------------------
// Running a task
// ----------------------------------------------------------------------------

/// Calls a rooted callback with arguments, if there is one.
fn call_hook(vm: &mut dyn BxVM, hook: &Option<Rc<RootedValue>>, args: Vec<BxValue>) -> Result<Option<BxValue>, String> {
    let Some(hook) = hook else { return Ok(None) };
    let func = vm.read_retained_value(hook)?;
    let chunk = vm.current_chunk().ok_or("No chunk context available")?;
    vm.call_function_by_value(&func, args, chunk).map(Some)
}

/// Calls a hook method of the scheduler class that owns `scheduler`, if it has one and defines the
/// method. A scheduler built from script has no class and nothing happens.
fn call_target(vm: &mut dyn BxVM, scheduler: &Shared, hook: &str, args: Vec<BxValue>) -> Result<(), String> {
    let key = Rc::as_ptr(scheduler) as usize;
    let Some(rooted) = TARGETS.with(|t| t.borrow().iter().find(|(n, _)| *n == key).map(|(_, r)| r.clone())) else { return Ok(()) };
    let instance = vm.read_retained_value(&rooted)?;
    if !vm.has_method_by_value(instance, hook) {
        return Ok(());
    }
    let chunk = vm.current_chunk().ok_or("No chunk context available")?;
    vm.call_method_by_value(instance, hook, args, chunk).map(|_| ())
}

/// Whether the class a scheduler runs for defines the method `hook`.
fn target_has(vm: &mut dyn BxVM, scheduler: &Shared, hook: &str) -> bool {
    let key = Rc::as_ptr(scheduler) as usize;
    let Some(rooted) = TARGETS.with(|t| t.borrow().iter().find(|(n, _)| *n == key).map(|(_, r)| r.clone())) else { return false };
    vm.read_retained_value(&rooted).is_ok_and(|instance| vm.has_method_by_value(instance, hook))
}

/// How [`run_begin`] decided.
enum Begin {
    /// The tick does not run.
    Skip,
    /// The tick runs: this is the body to call.
    Run {
        /// The task as a script value, for the hooks.
        task: BxValue,
        /// A function body, or the object whose `method` is called.
        body: Option<BxValue>,
        /// The method called on an object body.
        method: String,
    },
}

/// What [`run_check`] decided: the tick is skipped, or it passed the constraints and the gate.
enum Check {
    /// The tick does not run.
    Skip,
    /// The tick may run. `fire_time` is the cron fire time it stands for.
    Go {
        /// The task as a script value, for the hooks.
        task: BxValue,
        /// The local time a cron or calendar task fired for.
        fire_time: Option<NaiveDateTime>,
    },
}

/// The first part of a run: decides whether the tick passes the checks (disabled, constraints, the
/// `when` or cron gate) without counting it. A clustered task claims its occurrence between this
/// and [`run_commit`].
fn run_check(vm: &mut dyn BxVM, scheduler: &Shared, name: &str, force: bool, due: Option<NaiveDateTime>) -> Result<Check, String> {
    let task = BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(TaskObject { scheduler: scheduler.clone(), name: name.to_string() }))));
    let started = now();
    // The script's `when` runs before the decision, but only when the decision would reach it.
    let user_when = {
        let core = scheduler.borrow();
        let record = core.record(name)?;
        let reaches = force || (record.accepting_submissions && !record.spec.disabled);
        if !force && reaches && record.spec.when == WhenGate::User { record.payload.when.clone() } else { None }
    };
    let when_value = match &user_when {
        Some(_) => call_hook(vm, &user_when, vec![task])?.is_some_and(|v| v.is_bool() && v.as_bool() || (!v.is_bool() && !v.is_null() && vm.to_string(v) != "false")),
        None => true,
    };
    let start = {
        let mut core = scheduler.borrow_mut();
        core.record_mut(name)?.check_run(started, due, force, &mut || when_value)
    };
    Ok(match start {
        RunStart::Skip(_) => Check::Skip,
        RunStart::Run { fire_time } => Check::Go { task, fire_time },
    })
}

/// The second part of a run: counts the tick as started and calls the `before` hooks. The body is
/// called by the caller, which is what lets a task that sleeps yield to the others when it is
/// called from a fiber. A `before` that fails is a failed run.
fn run_commit(vm: &mut dyn BxVM, scheduler: &Shared, name: &str, task: BxValue) -> Result<Begin, String> {
    let (body, before, method) = {
        let mut core = scheduler.borrow_mut();
        let record = core.record_mut(name)?;
        record.commit_run();
        record.payload.run_started = Some(Instant::now());
        (record.payload.body.clone(), record.payload.before.clone(), record.payload.method.clone())
    };
    let before_result = call_target(vm, scheduler, "beforeAnyTask", vec![task]).and_then(|()| call_hook(vm, &before, vec![task]).map(|_| ()));
    if let Err(message) = before_result {
        let error = error_value(vm, &message);
        run_end(vm, scheduler, name, RunOutcome::Failure, BxValue::new_null(), Some(error))?;
        return Ok(Begin::Skip);
    }
    let body = match body {
        Some(b) => Some(vm.read_retained_value(&b)?),
        None => None,
    };
    Ok(Begin::Run { task, body, method })
}

/// A whole first half of a run for a task that does not coordinate: the checks, then the count and
/// the `before` hooks.
fn run_begin(vm: &mut dyn BxVM, scheduler: &Shared, name: &str, force: bool, due: Option<NaiveDateTime>) -> Result<Begin, String> {
    match run_check(vm, scheduler, name, force, due)? {
        Check::Skip => Ok(Begin::Skip),
        Check::Go { task, .. } => run_commit(vm, scheduler, name, task),
    }
}

/// The error of a failed run as the failure hooks get it: a struct with its message.
fn error_value(vm: &mut dyn BxVM, message: &str) -> BxValue {
    let exception = vm.struct_new();
    let text = string(vm, message.to_string());
    vm.struct_set(exception, "message", text);
    BxValue::new_ptr(exception)
}

/// The second half of a run: stores the result, calls the `after`, `onSuccess` and `onFailure`
/// hooks and records the counters and the next run.
fn run_end(vm: &mut dyn BxVM, scheduler: &Shared, name: &str, outcome: RunOutcome, result: BxValue, error: Option<BxValue>) -> Result<(), String> {
    let task = BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(TaskObject { scheduler: scheduler.clone(), name: name.to_string() }))));
    let (after, on_success, on_failure, started) = {
        let mut core = scheduler.borrow_mut();
        let record = core.record_mut(name)?;
        let p = &record.payload;
        (p.after.clone(), p.on_success.clone(), p.on_failure.clone(), p.run_started)
    };
    match outcome {
        RunOutcome::Success => {
            let rooted = if result.is_null() { None } else { Some(vm.retain_value(result)?) };
            scheduler.borrow_mut().record_mut(name)?.payload.last_result = rooted;
            let attempt = attempt_of(vm, Some(result))?;
            let _ = call_hook(vm, &after, vec![task, attempt]);
            let _ = call_target(vm, scheduler, "afterAnyTask", vec![task, attempt]);
            let _ = call_hook(vm, &on_success, vec![task, attempt]);
            let _ = call_target(vm, scheduler, "onAnyTaskSuccess", vec![task, attempt]);
        }
        RunOutcome::Abort => {
            let attempt = attempt_of(vm, None)?;
            let _ = call_hook(vm, &on_success, vec![task, attempt]);
            let _ = call_target(vm, scheduler, "onAnyTaskSuccess", vec![task, attempt]);
        }
        RunOutcome::Failure => {
            let error = error.unwrap_or_else(BxValue::new_null);
            let _ = call_hook(vm, &on_failure, vec![task, error]);
            // BoxLang's default `onAnyTaskError` logs the failure; a scheduler class that defines its own replaces it.
            if !target_has(vm, scheduler, "onAnyTaskError") {
                let message = error.as_gc_id().map(|id| vm.struct_get(id, "message")).map_or_else(String::new, |m| vm.to_string(m));
                log_line("error", &format!("Task [{}.{name}] has failed with {message}", scheduler.borrow().name()));
            }
            let _ = call_target(vm, scheduler, "onAnyTaskError", vec![task, error]);
            if let Ok(attempt) = attempt_of(vm, Some(error)) {
                let _ = call_hook(vm, &after, vec![task, attempt]);
                let _ = call_target(vm, scheduler, "afterAnyTask", vec![task, attempt]);
            }
        }
    }
    let elapsed = started.map_or(0, |s| i64::try_from(s.elapsed().as_millis()).unwrap_or(i64::MAX));
    scheduler.borrow_mut().record_mut(name)?.finish_run(outcome, now(), elapsed);
    Ok(())
}

/// Runs one task once from native code, as `task.run()` does: both halves around a nested call of
/// the body. A forced run skips the checks. The executor does not use this: it calls the body from
/// the task's fiber so a body that sleeps lets the other tasks run.
///
/// # Errors
///
/// Fails when the task is not found. An error of the task body is a failed run, not an error here.
pub(super) fn run_task(vm: &mut dyn BxVM, scheduler: &Shared, name: &str, force: bool, due: Option<NaiveDateTime>) -> Result<(), String> {
    let Begin::Run { body, method, .. } = run_begin(vm, scheduler, name, force, due)? else { return Ok(()) };
    let called = (|| -> Result<BxValue, String> {
        let chunk = vm.current_chunk().ok_or("No chunk context available")?;
        match body {
            Some(value) if vm.instance_class_name(value).is_ok() => vm.call_method_by_value(value, &method, vec![], chunk),
            Some(value) => vm.call_function_by_value(&value, vec![], chunk),
            None => Ok(BxValue::new_null()),
        }
    })();
    match called {
        Ok(result) => run_end(vm, scheduler, name, RunOutcome::Success, result, None),
        Err(message) if vm.is_native_abort(&message) => run_end(vm, scheduler, name, RunOutcome::Abort, BxValue::new_null(), None),
        Err(message) => {
            let error = error_value(vm, &message);
            run_end(vm, scheduler, name, RunOutcome::Failure, BxValue::new_null(), Some(error))
        }
    }
}

// ----------------------------------------------------------------------------
// The scheduler object and the BIFs
// ----------------------------------------------------------------------------

/// A scheduler as scripts hold it.
#[derive(Debug)]
struct SchedulerObject {
    /// The scheduler.
    core: Shared,
}

/// The scheduler registered under `name`, or BoxLang's error.
fn find_scheduler(vm: &mut dyn BxVM, name: &str) -> Result<Shared, String> {
    SCHEDULERS.with(|all| {
        let all = all.borrow();
        match all.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
            Some((_, s)) => Ok(s.clone()),
            None => {
                let names: Vec<String> = all.iter().map(|(n, _)| n.clone()).collect();
                Err(format!("Scheduler [{name}] not registered. Registered schedulers are: [{}]", names.join(", ")))
            }
        }
    })
    .map_err(|message| typed_error(vm, "Application", message))
}

impl BxNativeObject for SchedulerObject {
    fn display_string(&self) -> Option<String> {
        Some(format!("Scheduler[{}]", self.core.borrow().name()))
    }

    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(&mut self, vm: &mut dyn BxVM, id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        let lower = name.to_ascii_lowercase();
        let this = BxValue::new_ptr(id);
        let flag = |i: usize| args.get(i).is_some_and(|v| v.is_bool() && v.as_bool());
        match lower.as_str() {
            "task" | "xtask" => {
                let (task_name, group) = (text_arg(vm, args, 0, ""), text_arg(vm, args, 1, ""));
                let registered = {
                    let mut core = self.core.borrow_mut();
                    if lower == "task" { core.task(&task_name, &group, Payload { method: "run".into(), ..Payload::default() }, now()) } else { core.xtask(&task_name, &group, Payload { method: "run".into(), ..Payload::default() }, now()) }
                };
                match registered {
                    Ok(_) => Ok(object(vm, TaskObject { scheduler: self.core.clone(), name: task_name })),
                    Err(message) => Err(typed_error(vm, "Application", message)),
                }
            }
            "getschedulername" => Ok(string(vm, self.core.borrow().name().to_string())),
            "setschedulername" => {
                let new_name = text_arg(vm, args, 0, "");
                self.core.borrow_mut().set_name(&new_name);
                // The registry finds schedulers by name, and the task fibers look theirs up that way.
                SCHEDULERS.with(|all| {
                    if let Some(entry) = all.borrow_mut().iter_mut().find(|(_, s)| Rc::ptr_eq(s, &self.core)) {
                        entry.0 = new_name;
                    }
                });
                Ok(this)
            }
            "gettimezone" => {
                let zone = self.core.borrow().timezone().clone();
                Ok(object(vm, ZoneObject(zone)))
            }
            "settimezone" => match ZoneId::parse(&text_arg(vm, args, 0, "")) {
                Ok(zone) => {
                    self.core.borrow_mut().set_timezone(zone);
                    Ok(this)
                }
                Err(message) => Err(typed_error(vm, "DateTimeException", message)),
            },
            "hasstarted" | "isrunning" => Ok(BxValue::new_bool(self.core.borrow().has_started())),
            "isshuttingdown" => Ok(BxValue::new_bool(self.core.borrow().is_shutting_down())),
            "getregisteredtasks" => {
                let names = self.core.borrow().registered_tasks();
                let array = vm.array_new();
                for n in names {
                    let s = string(vm, n);
                    vm.array_push(array, s);
                }
                Ok(BxValue::new_ptr(array))
            }
            "gettaskrecord" => {
                let task_name = text_arg(vm, args, 0, "");
                let (group, disabled, error, message, registered, scheduled, zone) = {
                    let core = self.core.borrow();
                    match core.record(&task_name) {
                        Ok(r) => (r.group.clone(), r.disabled || r.spec.disabled, r.error, r.error_message.clone(), r.registered_at, r.scheduled_at, r.spec.timezone.clone()),
                        Err(message) => {
                            drop(core);
                            return Err(typed_error(vm, "Application", message));
                        }
                    }
                };
                let record = vm.struct_new();
                let name_value = string(vm, task_name.clone());
                vm.struct_set(record, "name", name_value);
                let group_value = string(vm, group);
                vm.struct_set(record, "group", group_value);
                vm.struct_set(record, "disabled", BxValue::new_bool(disabled));
                vm.struct_set(record, "error", BxValue::new_bool(error));
                vm.struct_set(record, "future", BxValue::new_null());
                let empty = string(vm, String::new());
                vm.struct_set(record, "stacktrace", empty);
                let message_value = string(vm, message);
                vm.struct_set(record, "errorMessage", message_value);
                let registered_value = local_date(vm, &zone, registered);
                vm.struct_set(record, "registeredAt", registered_value);
                let scheduled_value = optional_date(vm, &zone, scheduled);
                vm.struct_set(record, "scheduledAt", scheduled_value);
                let task = object(vm, TaskObject { scheduler: self.core.clone(), name: task_name });
                vm.struct_set(record, "task", task);
                Ok(BxValue::new_ptr(record))
            }
            "startuptask" => {
                let task_name = text_arg(vm, args, 0, "");
                start_task(vm, &self.core, &task_name)?;
                Ok(this)
            }
            "hastask" => Ok(BxValue::new_bool(self.core.borrow().has_task(&text_arg(vm, args, 0, "")))),
            "removetask" => {
                let removed = self.core.borrow_mut().remove_task(&text_arg(vm, args, 0, ""));
                removed.map(|_| this).map_err(|message| typed_error(vm, "Application", message))
            }
            "cleartasks" => {
                self.core.borrow_mut().clear_tasks();
                Ok(this)
            }
            "gettaskstats" => {
                let names = self.core.borrow().registered_tasks();
                let stats = vm.struct_new();
                for n in names {
                    let task = TaskObject { scheduler: self.core.clone(), name: n.clone() };
                    let value = task.stats(vm)?;
                    vm.struct_set(stats, &n, value);
                }
                Ok(BxValue::new_ptr(stats))
            }
            "configure" | "onstartup" | "onshutdown" => Ok(this),
            "startup" => {
                let first = !self.core.borrow().has_started();
                let scheduler_name = self.core.borrow().name().to_string();
                if !first {
                    log_line("debug", &format!("+ Scheduler [{scheduler_name}] already started, skipping startup again"));
                }
                let began = Instant::now();
                if first {
                    log_line("debug", &format!("+ Starting up scheduler [{scheduler_name}] ..."));
                }
                start_scheduler(vm, &self.core)?;
                if first {
                    call_target(vm, &self.core, "onStartup", vec![])?;
                    log_line("information", &format!("+ Scheduler [{scheduler_name}] started in [{}]ms", began.elapsed().as_millis()));
                }
                Ok(this)
            }
            "shutdown" => {
                if self.core.borrow().has_started() {
                    call_target(vm, &self.core, "onShutdown", vec![])?;
                }
                let timeout = args.get(1).filter(|v| !v.is_null()).map(|_| number_arg(vm, args, 1, 0.0).max(0.0) as u64);
                shutdown_scheduler(vm, &self.core, flag(0), timeout)?;
                Ok(this)
            }
            "restart" => {
                restart_scheduler(vm, &self.core, flag(0))?;
                Ok(this)
            }
            _ => Err(format!("Scheduler method '{name}' not found")),
        }
    }
}

/// A duration of `amount` of `unit`, never negative.
fn std_duration(unit: TimeUnit, amount: i64) -> Duration {
    let nanos = (i128::from(amount.max(0)) * unit.nanos()).min(i128::from(u64::MAX));
    Duration::from_nanos(nanos as u64)
}

/// The id of a run of the scheduler: the microsecond it started in. A fiber of an earlier run stops.
fn generation(core: &Shared) -> i64 {
    core.borrow().started_at().map_or(0, |t| t.timestamp_micros())
}

/// Proves that the coordination cache exists and returns what is written to it, so a missing or
/// unshared cache fails when the scheduler starts, not on a claim minutes later.
fn probe_cache(vm: &mut dyn BxVM, config: &ClusterConfig) -> Result<(), String> {
    let Some(probe) = PROBE.with(|p| p.borrow().clone()) else { return Ok(()) };
    let function = vm.read_retained_value(&probe)?;
    let chunk = vm.current_chunk().ok_or("No chunk context available")?;
    let key = format!("bxcluster:{}:health:{}", config.name, config.node_id);
    let args = vec![string(vm, config.cache_name.clone()), string(vm, key)];
    vm.call_function_by_value(&function, args, chunk).map(|_| ())
}

/// Starts a scheduler: plans its tasks and gives each one a fiber that sleeps until the task is due.
fn start_scheduler(vm: &mut dyn BxVM, core: &Shared) -> Result<(), String> {
    if !core.borrow().has_started() {
        let config = cluster_config();
        let mut clustered = false;
        {
            let scheduler = core.borrow();
            for name in scheduler.registered_tasks() {
                let spec = &scheduler.record(&name)?.spec;
                cluster::validate_task(spec, scheduler.name(), config.as_ref()).map_err(|message| typed_error(vm, "Application", message))?;
                clustered |= config.as_ref().is_some_and(|c| c.enabled && cluster::is_clustered(spec.cluster, Some(c)));
            }
        }
        if let (true, Some(config)) = (clustered, &config) {
            probe_cache(vm, config)?;
        }
    }
    let report = core.borrow_mut().startup(now());
    let Some(report) = report else { return Ok(()) };
    let loop_fn = LOOP.with(|l| l.borrow().clone()).ok_or_else(|| typed_error(vm, "Application", "The scheduler cannot start: its task loop is missing".to_string()))?;
    let loop_value = vm.read_retained_value(&loop_fn)?;
    let (scheduler_name, run) = (core.borrow().name().to_string(), generation(core));
    for entry in report {
        if let TaskStart::Scheduled { name, plan } = entry {
            spawn_task(vm, core, &name, plan, &loop_value, &scheduler_name, run)?;
        }
    }
    Ok(())
}

/// Gives a planned task its fiber.
fn spawn_task(vm: &mut dyn BxVM, core: &Shared, name: &str, plan: Plan, loop_value: &BxValue, scheduler_name: &str, run: i64) -> Result<(), String> {
    {
        let mut scheduler = core.borrow_mut();
        let payload = &mut scheduler.record_mut(name)?.payload;
        payload.plan = Some(plan);
        payload.next_due = Some(Instant::now() + std_duration(plan.unit, plan.delay));
    }
    let chunk = vm.current_chunk().ok_or("No chunk context available")?;
    let args = vec![string(vm, scheduler_name.to_string()), string(vm, name.to_string()), BxValue::new_number(run as f64)];
    vm.spawn_by_value(loop_value, args, 0, chunk)?;
    Ok(())
}

/// Starts one task of a scheduler that has started, which is how a task added later gets its fiber.
fn start_task(vm: &mut dyn BxVM, core: &Shared, name: &str) -> Result<(), String> {
    if !core.borrow().has_started() {
        return Ok(());
    }
    let start = core.borrow_mut().startup_task(name, now()).map_err(|message| typed_error(vm, "Application", message))?;
    if let TaskStart::Scheduled { plan, .. } = start {
        let loop_fn = LOOP.with(|l| l.borrow().clone()).ok_or_else(|| typed_error(vm, "Application", "The scheduler cannot start: its task loop is missing".to_string()))?;
        let loop_value = vm.read_retained_value(&loop_fn)?;
        let (scheduler_name, run) = (core.borrow().name().to_string(), generation(core));
        spawn_task(vm, core, name, plan, &loop_value, &scheduler_name, run)?;
    }
    Ok(())
}

/// The task a fiber of the driver is for, `None` when the fiber should stop: the scheduler was
/// shut down or restarted since, or the task was removed.
fn live_task(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<Option<(Shared, String)>, String> {
    find_task(vm, args, false)
}

/// The scheduler and task of a driver call, `None` when they are gone. A run that ends while the
/// scheduler drains (`during_shutdown`) still counts: its outcome is recorded.
fn find_task(vm: &mut dyn BxVM, args: &[BxValue], during_shutdown: bool) -> Result<Option<(Shared, String)>, String> {
    let (scheduler_name, task_name) = (text_arg(vm, args, 0, ""), text_arg(vm, args, 1, ""));
    let run = number_arg(vm, args, 2, 0.0) as i64;
    let Some(core) = SCHEDULERS.with(|all| all.borrow().iter().find(|(n, _)| n == &scheduler_name).map(|(_, c)| c.clone())) else { return Ok(None) };
    let live = {
        let scheduler = core.borrow();
        scheduler.has_started() && (during_shutdown || !scheduler.is_shutting_down()) && scheduler.started_at().map(|t| t.timestamp_micros()) == Some(run) && scheduler.has_task(&task_name)
    };
    Ok(if live { Some((core, task_name)) } else { None })
}

/// `__bxSchedulerWait( scheduler, task, run )`: how many milliseconds the task's fiber sleeps
/// before its next tick, or -1 when the fiber is done.
fn driver_wait(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if ENDED.load(std::sync::atomic::Ordering::SeqCst) {
        return Ok(BxValue::new_number(-1.0));
    }
    let Some((core, name)) = live_task(vm, args)? else { return Ok(BxValue::new_number(-1.0)) };
    let due = core.borrow().record(&name)?.payload.next_due;
    Ok(BxValue::new_number(match due {
        Some(due) => due.saturating_duration_since(Instant::now()).as_millis() as f64,
        None => -1.0,
    }))
}

/// `__bxSchedulerBegin( scheduler, task, run )`: the first half of a tick. Answers a struct: `run`
/// is true when the body is to be called (`body` is the function, or `target` and `method` name an
/// object's method), false when the tick is skipped.
fn driver_begin(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let job = vm.struct_new();
    let Some((core, name)) = live_task(vm, args)? else {
        vm.struct_set(job, "run", BxValue::new_bool(false));
        return Ok(BxValue::new_ptr(job));
    };
    let (plan, due) = {
        let scheduler = core.borrow();
        let payload = &scheduler.record(&name)?.payload;
        (payload.plan, payload.next_due)
    };
    let (Some(plan), Some(due)) = (plan, due) else {
        vm.struct_set(job, "run", BxValue::new_bool(false));
        return Ok(BxValue::new_ptr(job));
    };
    // The local time the tick was due is what constraints are judged against.
    let late = Instant::now().saturating_duration_since(due);
    let zone = core.borrow().record(&name)?.spec.timezone.clone();
    let due_local = zone.to_local(now() - chrono::Duration::from_std(late).unwrap_or_default());
    // A fixed rate counts from when the tick was due, so the next one is set now; a fixed delay and a
    // task that runs once are set when the run ends or never.
    {
        let mut scheduler = core.borrow_mut();
        let payload = &mut scheduler.record_mut(&name)?.payload;
        payload.next_due = match plan.kind {
            PlanKind::Once => None,
            PlanKind::FixedRate { period } => Some(due + std_duration(plan.unit, period)),
            PlanKind::FixedDelay { .. } => None,
        };
    }
    let config = cluster_config().filter(|c| c.enabled);
    let flag = core.borrow().record(&name)?.spec.cluster;
    let begin = match &config {
        Some(config) if cluster::is_clustered(flag, Some(config)) => match run_check(vm, &core, &name, false, Some(due_local))? {
            Check::Skip => Begin::Skip,
            Check::Go { fire_time, .. } => {
                // The tick passed the checks: the script claims the occurrence, then starts the run.
                let due_utc = now() - chrono::Duration::from_std(late).unwrap_or_default();
                let claim = claim_info(vm, &core, &name, due_utc, fire_time, config);
                vm.struct_set(job, "run", BxValue::new_bool(false));
                vm.struct_set(job, "claim", claim);
                return Ok(BxValue::new_ptr(job));
            }
        },
        _ => run_begin(vm, &core, &name, false, Some(due_local))?,
    };
    finish_begin(vm, &core, &name, job, begin);
    Ok(BxValue::new_ptr(job))
}

/// Fills the answer of a tick: `run`, and the body to call. A skipped fixed-delay task waits its delay again.
fn finish_begin(vm: &mut dyn BxVM, core: &Shared, name: &str, job: usize, begin: Begin) {
    match begin {
        Begin::Skip => {
            let plan = core.borrow().record(name).ok().and_then(|r| r.payload.plan);
            if let Some(Plan { kind: PlanKind::FixedDelay { spaced }, unit, .. }) = plan
                && let Ok(record) = core.borrow_mut().record_mut(name)
            {
                record.payload.next_due = Some(Instant::now() + std_duration(unit, spaced));
            }
            vm.struct_set(job, "run", BxValue::new_bool(false));
        }
        Begin::Run { body, method, .. } => {
            // The loop fiber runs the body: remember it, so a shutdown can interrupt the run.
            if let (Some(handle), Ok(record)) = (vm.current_fiber_handle(), core.borrow_mut().record_mut(name)) {
                record.payload.fibers.push(handle);
            }
            vm.struct_set(job, "run", BxValue::new_bool(true));
            match body {
                Some(value) if vm.instance_class_name(value).is_ok() => {
                    vm.struct_set(job, "target", value);
                    let m = string(vm, method);
                    vm.struct_set(job, "method", m);
                }
                Some(value) => vm.struct_set(job, "body", value),
                None => {}
            }
        }
    }
}

/// What the script needs to claim one occurrence of a clustered task.
fn claim_info(vm: &mut dyn BxVM, core: &Shared, name: &str, due: DateTime<Utc>, fire_time: Option<NaiveDateTime>, config: &ClusterConfig) -> BxValue {
    let scheduler = core.borrow().name().to_string();
    let application = application_name(vm).unwrap_or_default();
    let (occurrence, overlap) = {
        let guard = core.borrow();
        let spec = &guard.record(name).expect("task exists").spec;
        (cluster::occurrence_id(spec, due, fire_time), spec.overlap.clone().filter(|o| !o.trim().is_empty()).unwrap_or_else(|| config.overlap.clone()))
    };
    let info = vm.struct_new();
    let mut set_text = |vm: &mut dyn BxVM, key: &str, value: String| {
        let v = string(vm, value);
        vm.struct_set(info, key, v);
    };
    set_text(vm, "scheduler", scheduler.clone());
    set_text(vm, "task", name.to_string());
    set_text(vm, "occurrence", occurrence.clone());
    set_text(vm, "key", cluster::task_key(config, &application, &scheduler, name, Some(&occurrence)));
    set_text(vm, "pointerKey", cluster::task_key(config, &application, &scheduler, name, None));
    set_text(vm, "node", config.node_id.clone());
    set_text(vm, "cache", config.cache_name.clone());
    set_text(vm, "overlap", overlap.to_ascii_lowercase());
    set_text(vm, "mode", config.mode.name().to_string());
    set_text(vm, "hostname", cluster::local_hostname().to_string());
    set_text(vm, "ip", cluster::local_ip().to_string());
    vm.struct_set(info, "heartbeatSeconds", BxValue::new_number(config.heartbeat_seconds as f64));
    vm.struct_set(info, "ttl", BxValue::new_number(config.record_ttl_seconds() as f64));
    BxValue::new_ptr(info)
}

/// `__bxSchedulerStart( scheduler, task, run, claimed )`: the rest of a tick of a clustered task. When
/// the node won the claim the run starts (the count, the `before` hooks), otherwise the tick is dropped.
fn driver_start(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let job = vm.struct_new();
    let claimed = args.get(3).is_some_and(|v| v.is_bool() && v.as_bool());
    let Some((core, name)) = live_task(vm, args)? else {
        vm.struct_set(job, "run", BxValue::new_bool(false));
        return Ok(BxValue::new_ptr(job));
    };
    let begin = if claimed {
        let task = BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(TaskObject { scheduler: core.clone(), name: name.clone() }))));
        run_commit(vm, &core, &name, task)?
    } else {
        Begin::Skip
    };
    finish_begin(vm, &core, &name, job, begin);
    Ok(BxValue::new_ptr(job))
}

/// `__bxClusterSample()`: adds the runs in progress to the load window, once a second.
fn cluster_sample(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let running = running_total(vm, args)?;
    LOAD.with(|l| l.borrow_mut().sample(running.as_number() as u64));
    Ok(BxValue::new_null())
}

/// `__bxClusterLoad()`: the task seconds of the load window.
fn cluster_load(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    Ok(BxValue::new_number(LOAD.with(|l| l.borrow().task_seconds()) as f64))
}

/// `__bxClusterSettings()`: what the node loop of the prelude needs (the node, the cache and the keys), or null when this node is not clustered.
fn cluster_settings(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let Some(config) = cluster_config().filter(|c| c.enabled) else { return Ok(BxValue::new_null()) };
    let settings = vm.struct_new();
    let mut set_text = |vm: &mut dyn BxVM, key: &str, value: String| {
        let v = string(vm, value);
        vm.struct_set(settings, key, v);
    };
    set_text(vm, "node", config.node_id.clone());
    set_text(vm, "cache", config.cache_name.clone());
    set_text(vm, "nodeKeyPrefix", cluster::node_key(&config, ""));
    set_text(vm, "nodesKey", cluster::nodes_key(&config));
    set_text(vm, "mode", config.mode.name().to_string());
    set_text(vm, "hostname", cluster::local_hostname().to_string());
    set_text(vm, "ip", cluster::local_ip().to_string());
    vm.struct_set(settings, "heartbeatSeconds", BxValue::new_number(config.heartbeat_seconds as f64));
    vm.struct_set(settings, "windowSeconds", BxValue::new_number(cluster::LOAD_WINDOW_SECONDS as f64));
    vm.struct_set(settings, "nodeTtl", BxValue::new_number((config.heartbeat_seconds * 6) as f64));
    Ok(BxValue::new_ptr(settings))
}

/// `__bxSchedulerRunningTotal()`: how many runs are in progress in all schedulers, the load a node publishes.
fn running_total(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let total: usize = SCHEDULERS.with(|all| {
        all.borrow()
            .iter()
            .map(|(_, core)| {
                let scheduler = core.borrow();
                scheduler.registered_tasks().iter().filter_map(|n| scheduler.record(n).ok()).map(|r| r.running).sum::<usize>()
            })
            .sum()
    });
    Ok(BxValue::new_number(total as f64))
}

/// Whether the cluster service is up: a node then takes part in the cluster from startup to shutdown,
/// whether or not a clustered task runs.
static CLUSTER_SERVICE_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tells the node loop whether the cluster service is up.
pub fn set_cluster_service_up(up: bool) {
    CLUSTER_SERVICE_UP.store(up, std::sync::atomic::Ordering::SeqCst);
}

/// What the cluster service needs to start: the node, the cluster, its cache and mode and the key it
/// proves the cache with, `None` when `cluster.enabled` is off.
pub fn cluster_service_info() -> Option<(String, String, String, String, String)> {
    let config = cluster_config().filter(|c| c.enabled)?;
    let key = format!("bxcluster:{}:health:{}", config.name, config.node_id);
    Some((config.node_id, config.name, config.cache_name, config.mode.name().to_string(), key))
}

/// `__bxClusterActive()`: whether the node takes part in the cluster: the cluster service is up, or a
/// scheduler that runs a clustered task is running.
fn cluster_active(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let Some(config) = cluster_config().filter(|c| c.enabled) else { return Ok(BxValue::new_bool(false)) };
    if CLUSTER_SERVICE_UP.load(std::sync::atomic::Ordering::SeqCst) {
        return Ok(BxValue::new_bool(true));
    }
    let active = SCHEDULERS.with(|all| {
        all.borrow().iter().any(|(_, core)| {
            let scheduler = core.borrow();
            scheduler.has_started()
                && !scheduler.is_shutting_down()
                && scheduler.registered_tasks().iter().filter_map(|n| scheduler.record(n).ok()).any(|r| cluster::is_clustered(r.spec.cluster, Some(&config)))
        })
    });
    Ok(BxValue::new_bool(active))
}

/// `__bxSchedulerRemove( name )`: forgets a scheduler, which `reload` does before it registers the scheduler anew.
fn scheduler_remove(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = text_arg(vm, args, 0, "");
    SCHEDULERS.with(|all| all.borrow_mut().retain(|(n, _)| !n.eq_ignore_ascii_case(&name)));
    Ok(BxValue::new_null())
}

/// `__bxInjectVariable( instance, name, value )`: puts a value in the `variables` scope of an object, as
/// BoxLang does with the `scheduler` of a class that `bx:schedule` runs.
fn inject_variable(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let (Some(&instance), Some(&value)) = (args.first(), args.get(2)) else { return Err("__bxInjectVariable() expects (instance, name, value)".to_string()) };
    let name = text_arg(vm, args, 1, "");
    vm.set_instance_variable_value(instance, &name, value)?;
    Ok(BxValue::new_null())
}

/// `__bxClusterNow()`: the milliseconds since the epoch, which every node reads the same way.
fn cluster_now(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    Ok(BxValue::new_number(now().timestamp_millis() as f64))
}

/// `__bxSchedulerSpawn( function, argument )`: runs a function in a fiber of its own. A claimed run
/// uses it for the heartbeat that keeps the claim alive while the body works.
fn driver_spawn(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let Some(&function) = args.first() else { return Err("__bxSchedulerSpawn() expects a function".to_string()) };
    let chunk = vm.current_chunk().ok_or("No chunk context available")?;
    vm.spawn_by_value(&function, args[1..].to_vec(), 0, chunk)?;
    Ok(BxValue::new_null())
}

/// `__bxSchedulerEnd( scheduler, task, run, completed, failed, result, error )`: the second half of
/// a tick. A body that neither completed nor failed was aborted.
fn driver_end(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let Some((core, name)) = find_task(vm, args, true)? else { return Ok(BxValue::new_null()) };
    if let (Some(handle), Ok(record)) = (vm.current_fiber_handle(), core.borrow_mut().record_mut(&name)) {
        record.payload.fibers.retain(|h| *h != handle);
    }
    let flag = |i: usize| args.get(i).is_some_and(|v| v.is_bool() && v.as_bool());
    let outcome = if flag(3) { RunOutcome::Success } else if flag(4) { RunOutcome::Failure } else { RunOutcome::Abort };
    let result = args.get(5).copied().unwrap_or_else(BxValue::new_null);
    let error = args.get(6).copied().filter(|v| !v.is_null());
    run_end(vm, &core, &name, outcome, result, error)?;
    let mut scheduler = core.borrow_mut();
    if let Ok(record) = scheduler.record_mut(&name)
        && let Some(Plan { kind: PlanKind::FixedDelay { spaced }, unit, .. }) = record.payload.plan
    {
        record.payload.next_due = Some(Instant::now() + std_duration(unit, spaced));
    }
    Ok(BxValue::new_null())
}

/// Interrupts the runs in progress of `core` that the task loops started: a run that waits (`sleep`) wakes and
/// raises `sleep interrupted`, so its `catch` and `finally` run and its failure is recorded; a run that does not
/// wait is not stopped. Returns how many runs were interrupted.
fn interrupt_runs(vm: &mut dyn BxVM, core: &Shared) -> usize {
    let handles: Vec<usize> = {
        let scheduler = core.borrow();
        scheduler.registered_tasks().iter().filter_map(|n| scheduler.record(n).ok()).flat_map(|r| r.payload.fibers.clone()).collect()
    };
    handles.into_iter().filter(|h| vm.interrupt_fiber(*h, "sleep interrupted")).count()
}

/// `__bxSchedulerInterrupt( name, run )`: interrupts the runs in progress of the scheduler, for the drain that
/// waited the grace period for them. Does nothing when the scheduler started again since.
fn interrupt_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let Some(core) = draining(vm, args)? else { return Ok(BxValue::new_number(0.0)) };
    Ok(BxValue::new_number(interrupt_runs(vm, &core) as f64))
}

/// Shuts a scheduler down, as BoxLang does: no new work from this moment, the scheduled ticks stop,
/// and the runs in progress get `timeout` seconds (`shutdownGraceSeconds` when none is given) to
/// finish, then `shutdownInterruptGraceSeconds` more. A forced shutdown waits for nothing. A call
/// cannot wait for the runs, which are fibers that need the VM, so when there are runs in progress
/// a fiber of the prelude waits and then completes the shutdown: `hasStarted()` stays true until it does.
/// After the grace the runs are interrupted (see [`interrupt_runs`]); a run that does not wait is left to finish.
fn shutdown_scheduler(vm: &mut dyn BxVM, core: &Shared, force: bool, timeout: Option<u64>) -> Result<(), String> {
    if !core.borrow_mut().begin_shutdown() {
        return Ok(());
    }
    log_line("information", &format!("+ Shutting down scheduler [{}]", core.borrow().name()));
    let running: usize = {
        let scheduler = core.borrow();
        scheduler.registered_tasks().iter().filter_map(|n| scheduler.record(n).ok()).map(|r| r.running).sum()
    };
    let drain = DRAIN.with(|d| d.borrow().clone());
    // A forced shutdown interrupts the runs now and waits for nothing, as a pool's `shutdownNow` does.
    if force && running > 0 {
        let interrupted = interrupt_runs(vm, core);
        log_line("warning", &format!("+ Scheduler [{}] forced shutdown: interrupted [{interrupted}] running task(s)", core.borrow().name()));
    }
    let Some(drain) = drain.filter(|_| !force && running > 0) else {
        core.borrow_mut().complete_shutdown();
        return Ok(());
    };
    let settings = SETTINGS.with(|s| s.borrow().clone());
    let grace = timeout.unwrap_or(settings.shutdown_grace_seconds);
    let function = vm.read_retained_value(&drain)?;
    let chunk = vm.current_chunk().ok_or("No chunk context available")?;
    let name = core.borrow().name().to_string();
    let args = vec![
        string(vm, name),
        BxValue::new_number(generation(core) as f64),
        BxValue::new_number((grace * 1_000) as f64),
        BxValue::new_number((settings.shutdown_interrupt_grace_seconds * 1_000) as f64),
    ];
    vm.spawn_by_value(&function, args, 0, chunk)?;
    Ok(())
}

/// The scheduler of a drain call, when it is still the shutdown the drain was started for.
fn draining(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<Option<Shared>, String> {
    let name = text_arg(vm, args, 0, "");
    let run = number_arg(vm, args, 1, 0.0) as i64;
    let Some(core) = SCHEDULERS.with(|all| all.borrow().iter().find(|(n, _)| *n == name).map(|(_, c)| c.clone())) else { return Ok(None) };
    let same = {
        let scheduler = core.borrow();
        scheduler.has_started() && scheduler.is_shutting_down() && scheduler.started_at().map(|t| t.timestamp_micros()) == Some(run)
    };
    Ok(same.then_some(core))
}

/// `__bxSchedulerRunning( scheduler, run )`: how many runs are in progress while the scheduler drains, 0 when it does not.
fn drain_running(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let Some(core) = draining(vm, args)? else { return Ok(BxValue::new_number(0.0)) };
    let scheduler = core.borrow();
    let running: usize = scheduler.registered_tasks().iter().filter_map(|n| scheduler.record(n).ok()).map(|r| r.running).sum();
    Ok(BxValue::new_number(running as f64))
}

/// `__bxSchedulerFinish( scheduler, run )`: ends the shutdown that the drain waited for.
fn drain_finish(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if let Some(core) = draining(vm, args)? {
        core.borrow_mut().complete_shutdown();
    }
    Ok(BxValue::new_null())
}

/// Restarts a scheduler: shuts it down if it runs, reopens it, forgets its tasks (a scheduler class
/// registers them again in `configure()`) and starts it.
fn restart_scheduler(vm: &mut dyn BxVM, core: &Shared, force: bool) -> Result<(), String> {
    if core.borrow().has_started() {
        call_target(vm, core, "onShutdown", vec![])?;
    }
    shutdown_scheduler(vm, core, true, None)?;
    {
        let mut scheduler = core.borrow_mut();
        scheduler.reopen();
        scheduler.clear_tasks();
    }
    call_target(vm, core, "configure", vec![])?;
    start_scheduler(vm, core)?;
    call_target(vm, core, "onStartup", vec![])
}

/// Set when the process is asked to stop (Ctrl+C), which ends the wait of `matchbox schedule`.
static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the runtime has shut the schedulers down. A task fiber of a scheduler that something started
/// afterwards (a reload that was running while the program ended) ends at its first wait.
static ENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Writes a line of the scheduler's log (`scheduler.log`) at `level` (`information`, `warning`, `debug`...),
/// as BoxLang's scheduler service does. A log that cannot be written never fails the scheduler.
pub fn log_line(level: &str, text: &str) {
    let _ = matchbox_utility::logger::write(text, level, "scheduler", false);
}

/// Tells the task fibers that the runtime ended, or (with `false`) that it starts.
pub fn set_ended(ended: bool) {
    ENDED.store(ended, std::sync::atomic::Ordering::SeqCst);
}

/// Asks the scheduler host to shut down and return. Safe to call from a signal handler thread.
pub fn request_stop() {
    STOP.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Whether [`request_stop`] was called, for a host that waits for the process to stop.
pub fn stop_requested() -> bool {
    STOP.load(std::sync::atomic::Ordering::SeqCst)
}

/// `__bxSchedulerStopped()`: whether [`request_stop`] was called.
fn scheduler_stopped(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    Ok(BxValue::new_bool(stop_requested()))
}

/// `__bxSchedulerClass( scheduler, instance )`: makes `instance` the class of `scheduler`. The
/// scheduler becomes its `scheduler` variable and it receives the lifecycle and `*AnyTask*` hooks.
fn scheduler_class(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let (Some(&scheduler), Some(&instance)) = (args.first(), args.get(1)) else {
        return Err("__bxSchedulerClass() expects (scheduler, instance)".to_string());
    };
    let name = vm.to_string(scheduler);
    let core = find_scheduler(vm, &name)?;
    let handle = object(vm, SchedulerObject { core: core.clone() });
    vm.set_instance_variable_value(instance, "scheduler", handle)?;
    let key = Rc::as_ptr(&core) as usize;
    let rooted = vm.retain_value(instance)?;
    TARGETS.with(|t| {
        let mut t = t.borrow_mut();
        t.retain(|(n, _)| *n != key);
        t.push((key, rooted));
    });
    call_target(vm, &core, "configure", vec![])?;
    Ok(BxValue::new_null())
}

/// `__bxSchedulerNew( name, timezone, force, loop )`, which the prelude's `schedulerNew` calls with
/// the function each task runs as a fiber.
fn scheduler_new(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if let Some(function) = root(vm, args, 3)? {
        LOOP.with(|l| *l.borrow_mut() = Some(function));
    }
    if let Some(function) = root(vm, args, 4)? {
        PROBE.with(|p| *p.borrow_mut() = Some(function));
    }
    if let Some(function) = root(vm, args, 5)? {
        DRAIN.with(|d| *d.borrow_mut() = Some(function));
    }
    let name = text_arg(vm, args, 0, "");
    if name.is_empty() {
        return Err(typed_error(vm, "Application", "The parameter [name] cannot be empty".to_string()));
    }
    let zone = match args.get(1).filter(|v| !v.is_null()).map(|v| vm.to_string(*v)).filter(|t| !t.trim().is_empty()) {
        Some(id) => ZoneId::parse(&id).map_err(|message| typed_error(vm, "DateTimeException", message))?,
        None => ZoneId::system(),
    };
    let force = args.get(2).is_some_and(|v| v.is_bool() && v.as_bool());
    let core: Shared = Rc::new(RefCell::new(SchedulerCore::new(&name, zone)));
    let exists = SCHEDULERS.with(|all| all.borrow().iter().any(|(n, _)| n.eq_ignore_ascii_case(&name)));
    if exists && !force {
        return Err(typed_error(vm, "Application", format!("A scheduler with the name [{name}] already exists")));
    }
    SCHEDULERS.with(|all| {
        let mut all = all.borrow_mut();
        all.retain(|(n, _)| !n.eq_ignore_ascii_case(&name));
        all.push((name.clone(), core.clone()));
    });
    if exists {
        log_line("information", &format!("+ Replacing existing scheduler [{name}]"));
    }
    log_line("information", &format!("+ Registered scheduler [{name}]"));
    Ok(object(vm, SchedulerObject { core }))
}

/// `schedulerGet( name )`.
fn scheduler_get(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = text_arg(vm, args, 0, "");
    let core = find_scheduler(vm, &name)?;
    Ok(object(vm, SchedulerObject { core }))
}

/// `schedulerList()`: the names of the schedulers.
fn scheduler_list(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let names: Vec<String> = SCHEDULERS.with(|all| all.borrow().iter().map(|(n, _)| n.clone()).collect());
    let array = vm.array_new();
    for n in names {
        let s = string(vm, n);
        vm.array_push(array, s);
    }
    Ok(BxValue::new_ptr(array))
}

/// `schedulerGetAll()`: a struct of the schedulers by name.
fn scheduler_get_all(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let all: Vec<(String, Shared)> = SCHEDULERS.with(|all| all.borrow().clone());
    let result = vm.struct_new();
    for (name, core) in all {
        let value = object(vm, SchedulerObject { core });
        vm.struct_set(result, &name, value);
    }
    Ok(BxValue::new_ptr(result))
}

/// `schedulerStats( [name] )`: the stats of the tasks of one scheduler, or of every scheduler by name.
fn scheduler_stats(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let call = |vm: &mut dyn BxVM, core: Shared| -> Result<BxValue, String> {
        let mut scheduler = SchedulerObject { core };
        scheduler.call_method(vm, 0, "getTaskStats", &[])
    };
    match args.first().filter(|v| !v.is_null()) {
        Some(name) => {
            let name = vm.to_string(*name);
            let core = find_scheduler(vm, &name)?;
            call(vm, core)
        }
        None => {
            let all: Vec<(String, Shared)> = SCHEDULERS.with(|all| all.borrow().clone());
            let result = vm.struct_new();
            for (name, core) in all {
                let stats = call(vm, core)?;
                vm.struct_set(result, &name, stats);
            }
            Ok(BxValue::new_ptr(result))
        }
    }
}

/// `schedulerShutdown( name [, force [, timeout]] )` and `schedulerRestart( ... )`.
fn scheduler_lifecycle(vm: &mut dyn BxVM, args: &[BxValue], restart: bool) -> Result<BxValue, String> {
    let name = text_arg(vm, args, 0, "");
    let core = find_scheduler(vm, &name)?;
    let force = args.get(1).is_some_and(|v| v.is_bool() && v.as_bool());
    if restart {
        restart_scheduler(vm, &core, force)?;
    } else {
        let timeout = args.get(2).filter(|v| !v.is_null()).map(|_| number_arg(vm, args, 2, 0.0).max(0.0) as u64);
        shutdown_scheduler(vm, &core, force, timeout)?;
    }
    Ok(object(vm, SchedulerObject { core }))
}

/// Registers the `scheduler*` BIFs.
pub fn register_scheduler_bifs(bifs: &mut HashMap<String, NativeBif>) {
    bifs.insert("__bxschedulernew".to_string(), NativeBif::positional(scheduler_new));
    bifs.insert("__bxschedulerbootpaths".to_string(), NativeBif::positional(boot_paths));
    bifs.insert("__bxschedulerlog".to_string(), NativeBif::positional(log_bif));
    bifs.insert("__bxschedulerremote".to_string(), NativeBif::positional(remote_enabled));
    bifs.insert("__bxschedulerremotecall".to_string(), NativeBif::positional(remote_call));
    bifs.insert("__bxschedulerremotenext".to_string(), NativeBif::positional(remote_next));
    bifs.insert("__bxschedulerremotereply".to_string(), NativeBif::positional(remote_reply));
    bifs.insert("__bxschedulerruntimeended".to_string(), NativeBif::positional(end_bif));
    bifs.insert("__bxschedulerinterrupt".to_string(), NativeBif::positional(interrupt_bif));
    bifs.insert("__bxschedulerwatchstart".to_string(), NativeBif::positional(watch_start));
    bifs.insert("__bxschedulerwatching".to_string(), NativeBif::positional(watch_running));
    bifs.insert("__bxschedulerwatchchanged".to_string(), NativeBif::positional(watch_changed));
    bifs.insert("__bxschedulerwatchselfwrite".to_string(), NativeBif::positional(watch_self_write));
    bifs.insert("__bxschedulerwatchstop".to_string(), NativeBif::positional(watch_stop));
    bifs.insert("__bxschedulerwait".to_string(), NativeBif::positional(driver_wait));
    bifs.insert("__bxschedulerbegin".to_string(), NativeBif::positional(driver_begin));
    bifs.insert("__bxschedulerend".to_string(), NativeBif::positional(driver_end));
    bifs.insert("__bxschedulerrunning".to_string(), NativeBif::positional(drain_running));
    bifs.insert("__bxschedulerfinish".to_string(), NativeBif::positional(drain_finish));
    bifs.insert("__bxschedulerstart".to_string(), NativeBif::positional(driver_start));
    bifs.insert("__bxschedulerspawn".to_string(), NativeBif::positional(driver_spawn));
    bifs.insert("__bxclusternow".to_string(), NativeBif::positional(cluster_now));
    bifs.insert("__bxschedulertasksfile".to_string(), NativeBif::positional(tasks_file_bif));
    bifs.insert("__bxschedulersecurity".to_string(), NativeBif::positional(security_settings));
    bifs.insert("__bxschedulerrestrict".to_string(), NativeBif::positional(restrict_file));
    bifs.insert("__bxinjectvariable".to_string(), NativeBif::positional(inject_variable));
    bifs.insert("__bxschedulerremove".to_string(), NativeBif::positional(scheduler_remove));
    bifs.insert("__bxclustersettings".to_string(), NativeBif::positional(cluster_settings));
    bifs.insert("__bxschedulerrunningtotal".to_string(), NativeBif::positional(running_total));
    bifs.insert("__bxclusteractive".to_string(), NativeBif::positional(cluster_active));
    bifs.insert("__bxclustersample".to_string(), NativeBif::positional(cluster_sample));
    bifs.insert("__bxclusterload".to_string(), NativeBif::positional(cluster_load));
    bifs.insert("__bxschedulerclass".to_string(), NativeBif::positional(scheduler_class));
    bifs.insert("__bxschedulerstopped".to_string(), NativeBif::positional(scheduler_stopped));
    bifs.insert("schedulerget".to_string(), NativeBif::positional(scheduler_get));
    bifs.insert("schedulerlist".to_string(), NativeBif::positional(scheduler_list));
    bifs.insert("schedulergetall".to_string(), NativeBif::positional(scheduler_get_all));
    bifs.insert("schedulerstats".to_string(), NativeBif::positional(scheduler_stats));
    bifs.insert("schedulershutdown".to_string(), NativeBif::positional(|vm, args| scheduler_lifecycle(vm, args, false)));
    bifs.insert("schedulerrestart".to_string(), NativeBif::positional(|vm, args| scheduler_lifecycle(vm, args, true)));
}
