//! The async built-in functions: futures, executors and threads.
//!
//! MatchBox runs every future and thread as a fiber on the VM's one OS thread, so an executor is a named
//! handle that only records its type and whether it was shut down, and a thread is a fiber with a record in
//! the `bxthread` scope.

use crate::types::{NativeBif, BxNativeObject, BxVM, BxValue, FutureStatus};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The executor types BoxLang's `executorNew()` accepts.
const EXECUTOR_TYPES: [&str; 7] = ["cached", "fixed", "fork_join", "scheduled", "single", "virtual", "work_stealing"];

/// The message a cancelled future fails with, as Java's `CancellationException`.
const CANCELLED: &str = "java.util.concurrent.CancellationException";

static EXECUTORS: OnceLock<Mutex<BTreeMap<String, ExecutorInfo>>> = OnceLock::new();
static THREADS: OnceLock<Mutex<HashMap<(usize, String), ThreadInfo>>> = OnceLock::new();
static THREAD_COUNTER: AtomicUsize = AtomicUsize::new(1);

/// What the registry knows about one executor.
#[derive(Clone)]
struct ExecutorInfo {
    /// One of [`EXECUTOR_TYPES`].
    kind: String,
    /// Whether `executorShutdown()` ran: a shut down executor refuses new work.
    shutdown: bool,
}

/// The registry of named executors, with the three BoxLang registers at startup.
fn executors() -> &'static Mutex<BTreeMap<String, ExecutorInfo>> {
    EXECUTORS.get_or_init(|| {
        Mutex::new(
            [("io-tasks", "virtual"), ("cpu-tasks", "fixed"), ("scheduled-tasks", "scheduled")]
                .into_iter()
                .map(|(name, kind)| (name.to_string(), ExecutorInfo { kind: kind.to_string(), shutdown: false }))
                .collect(),
        )
    })
}

fn threads() -> &'static Mutex<HashMap<(usize, String), ThreadInfo>> {
    THREADS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn vm_key(vm: &dyn BxVM) -> usize {
    vm as *const dyn BxVM as *const () as usize
}

/// What the VM keeps about one started thread.
#[derive(Clone, Copy)]
struct ThreadInfo {
    /// The future of the thread's fiber.
    future: BxValue,
    /// The record in the `bxthread` scope.
    record: BxValue,
    terminated: bool,
    interrupted: bool,
}

#[derive(Debug)]
struct ExecutorObject {
    name: String,
}

impl BxNativeObject for ExecutorObject {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(
        &mut self,
        vm: &mut dyn BxVM,
        _id: usize,
        name: &str,
        args: &[BxValue],
    ) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            "name" => Ok(BxValue::new_ptr(vm.string_new(self.name.clone()))),
            "submit" => {
                let callback = args
                    .first()
                    .ok_or_else(|| "submit() expects a callback".to_string())?;
                let chunk = vm
                    .current_chunk()
                    .ok_or_else(|| "No chunk context available".to_string())?;
                vm.spawn_by_value(callback, Vec::new(), 0, chunk)
            }
            _ => Err(format!("Executor method '{}' not found", name)),
        }
    }
}

pub fn register_async_bifs(bifs: &mut super::BifMap) {
    bifs.insert("futurenew".to_string(), NativeBif { func: future_new, params: params!["value", "executor"] });
    bifs.insert("asyncrun".to_string(), NativeBif { func: async_run, params: params!["callback", "executor"] });
    bifs.insert("futurecomplete".to_string(), NativeBif::positional(future_complete));
    bifs.insert("futurecancel".to_string(), NativeBif::positional(future_cancel));
    bifs.insert("futurecompleteexceptionally".to_string(), NativeBif::positional(future_complete_exceptionally));
    bifs.insert("futurecompleteontimeout".to_string(), NativeBif::positional(future_complete_on_timeout));
    bifs.insert("futurejoinordefault".to_string(), NativeBif::positional(future_join_or_default));
    bifs.insert("futuregetordefault".to_string(), NativeBif::positional(future_get_or_default));
    bifs.insert("futureortimeout".to_string(), NativeBif::positional(future_or_timeout));
    bifs.insert("futureiscompletedexceptionally".to_string(), NativeBif::positional(future_is_completed_exceptionally));
    bifs.insert("futureisdone".to_string(), NativeBif::positional(future_is_done));
    bifs.insert("futureexceptionally".to_string(), NativeBif::positional(future_exceptionally));
    bifs.insert("futurethen".to_string(), NativeBif::positional(future_then));
    bifs.insert("futuregetasattempt".to_string(), NativeBif::positional(future_get_as_attempt));
    bifs.insert("futureiscancelled".to_string(), NativeBif::positional(future_is_cancelled));
    bifs.insert("exceptiongetmessage".to_string(), NativeBif::positional(exception_get_message));
    bifs.insert("exceptiongetdetail".to_string(), NativeBif::positional(exception_get_detail));
    bifs.insert("asyncall".to_string(), NativeBif { func: async_all, params: params!["futures", "executor"] });
    bifs.insert("asyncany".to_string(), NativeBif { func: async_any, params: params!["futures", "executor"] });
    bifs.insert("asyncallapply".to_string(), NativeBif { func: async_all_apply, params: params!["items", "mapper", "errorhandler", "executor", "timeout" = Int(0), "timeunit" = Str("SECONDS")] });
    bifs.insert("executornew".to_string(), NativeBif { func: executor_new, params: params!["name", "type", "maxthreads" = Int(10)] });
    bifs.insert("executorget".to_string(), NativeBif { func: executor_get, params: params!["name" = Str("io-tasks")] });
    bifs.insert("executordelete".to_string(), NativeBif { func: executor_delete, params: params!["name"] });
    bifs.insert("executorhas".to_string(), NativeBif { func: executor_has, params: params!["name"] });
    bifs.insert("executorlist".to_string(), NativeBif { func: executor_list, params: params![] });
    bifs.insert("executorshutdown".to_string(), NativeBif { func: executor_shutdown, params: params!["name"] });
    bifs.insert("executorstatus".to_string(), NativeBif { func: executor_status, params: params!["name"] });
    bifs.insert("threadnew".to_string(), NativeBif { func: thread_new, params: params!["runnable", "attributes", "name", "priority" = Str("normal"), "virtual" = Bool(false)] });
    bifs.insert("threadjoin".to_string(), NativeBif { func: thread_join, params: params!["threadname", "timeout" = Int(0)] });
    bifs.insert("threadterminate".to_string(), NativeBif { func: thread_terminate, params: params!["threadname"] });
    bifs.insert("threadinterrupt".to_string(), NativeBif { func: thread_interrupt, params: params!["name"] });
    bifs.insert("threadcurrent".to_string(), NativeBif { func: thread_current, params: params![] });
    bifs.insert("isthreadalive".to_string(), NativeBif { func: is_thread_alive, params: params!["name"] });
    bifs.insert("isthreadinterrupted".to_string(), NativeBif { func: is_thread_interrupted, params: params!["name"] });
    bifs.insert("isinthread".to_string(), NativeBif { func: is_in_thread, params: params![] });
    bifs.insert("__bxthreadcomponent".to_string(), NativeBif { func: thread_component, params: params!["attributes", "body"] });
}

/// Checks the `executor` argument of `futureNew()`, `asyncRun()`, `asyncAll()` and the like: nothing, the name
/// of a registered executor, or an executor object.
///
/// # Errors
/// Returns an error when the executor does not exist or was shut down.
fn check_executor(vm: &mut dyn BxVM, executor: Option<&BxValue>) -> Result<(), String> {
    let Some(value) = executor.filter(|value| !value.is_null()) else {
        return Ok(());
    };
    let name = if vm.is_string_value(*value) {
        vm.to_string(*value)
    } else if let Some(id) = value.as_gc_id() {
        let name = vm.native_object_call_method(id, "name", &[]).map_err(|_| "Invalid executor".to_string())?;
        vm.to_string(name)
    } else {
        return Err("Invalid executor".to_string());
    };
    match executors().lock().map_err(|_| "Executor registry lock poisoned".to_string())?.get(&name) {
        None => Err(format!("Executor '{}' does not exist", name)),
        Some(info) if info.shutdown => Err(format!("Executor '{}' has been shut down", name)),
        Some(_) => Ok(()),
    }
}

/// Implements `futureNew( [value], [executor] )`.
///
/// Without a value the future is empty and completes later; a function runs on a fiber and its result
/// completes the future; any other value completes it at once.
///
/// # Errors
/// Returns an error when the executor does not exist or was shut down.
fn future_new(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() > 2 {
        return Err("futureNew() expects a value and an executor".to_string());
    }
    check_executor(vm, args.get(1))?;

    let future = vm.future_new();
    let Some(value) = args.first().copied() else {
        return Ok(future);
    };

    if value.as_gc_id().is_some() {
        let chunk = vm
            .current_chunk()
            .ok_or_else(|| "No chunk context available".to_string())?;
        if let Ok(started) = vm.spawn_by_value(&value, Vec::new(), 0, chunk) {
            return Ok(started);
        }
    }

    vm.future_resolve(future, value)?;
    Ok(future)
}

/// Implements `asyncRun( function, [executor] )`: runs the function on a fiber and returns its future.
///
/// # Errors
/// Returns an error when no function is given or the executor does not exist or was shut down.
fn async_run(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let callback = args.first().ok_or_else(|| "asyncRun() expects a function".to_string())?;
    check_executor(vm, args.get(1))?;
    let chunk = vm
        .current_chunk()
        .ok_or_else(|| "No chunk context available".to_string())?;
    vm.spawn_by_value(callback, Vec::new(), 0, chunk)
}

/// Implements `future.complete( value )`: completes a pending future and returns whether this call did.
fn future_complete(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let [future, value] = args else {
        return Err("complete() expects a future and a value".to_string());
    };
    if !matches!(vm.future_status(*future), Some(FutureStatus::Pending)) {
        return Ok(BxValue::new_bool(false));
    }
    vm.future_resolve(*future, *value)?;
    Ok(BxValue::new_bool(true))
}

/// Implements `future.cancel( [mayInterrupt] )`: fails a pending future as cancelled, stops the fiber that
/// runs it, and returns whether the future was still pending.
fn future_cancel(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let future = args.first().ok_or_else(|| "cancel() expects a future".to_string())?;
    if !matches!(vm.future_status(*future), Some(FutureStatus::Pending)) {
        return Ok(BxValue::new_bool(false));
    }
    match future.as_gc_id() {
        Some(id) if vm.terminate_fiber(id, CANCELLED) => {}
        _ => {
            let message = vm.string_new(CANCELLED.to_string());
            vm.future_reject(*future, BxValue::new_ptr(message))?;
        }
    }
    Ok(BxValue::new_bool(true))
}

fn future_complete_exceptionally(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let [future, error] = args else {
        return Err("completeExceptionally() expects a future and an error".to_string());
    };
    vm.future_reject(*future, *error)?;
    Ok(*future)
}

/// Reads the `timeout, [unit]` arguments of `orTimeout()` and `completeOnTimeout()` as milliseconds.
fn timeout_millis(vm: &dyn BxVM, timeout: Option<&BxValue>, unit: Option<&BxValue>, function: &str) -> Result<u64, String> {
    let timeout = timeout
        .filter(|value| value.is_number() || value.is_int())
        .ok_or_else(|| format!("{}() expects a timeout", function))?;
    let unit = unit.filter(|value| !value.is_null()).map(|value| vm.to_string(*value)).unwrap_or_default();
    Ok((timeout.as_number().max(0.0) * crate::vm::timeout_unit_millis(&unit)) as u64)
}

/// Implements `future.completeOnTimeout( value, timeout, [unit] )`: when the future is still pending after
/// the timeout, counted from this call, it completes with `value`. Returns the future.
///
/// # Errors
/// Returns an error when the timeout is missing or the receiver is not a future.
fn future_complete_on_timeout(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("completeOnTimeout() expects a value and a timeout".to_string());
    }
    let millis = timeout_millis(vm, args.get(2), args.get(3), "completeOnTimeout")?;
    vm.future_timer_add(args[0], millis, Some(args[1]))?;
    Ok(args[0])
}

fn future_join_or_default(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    future_value_or_default(vm, args)
}

fn future_get_or_default(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    future_value_or_default(vm, args)
}

fn future_value_or_default(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("Future default methods expect a default value".to_string());
    }
    // Like BoxLang: wait for the future, rethrow its failure, and use the default for a null result.
    let value = match vm.future_status(args[0]) {
        Some(FutureStatus::Completed) => vm.future_value(args[0]).unwrap_or(BxValue::new_null()),
        Some(FutureStatus::Pending) => vm.future_wait(args[0])?,
        Some(FutureStatus::Failed(error)) => return Err(vm.to_string(error)),
        None => return Err("Future default methods expect a future".to_string()),
    };
    Ok(if value.is_null() { args[1] } else { value })
}

/// Implements `future.orTimeout( timeout, [unit] )`: when the future is still pending after the timeout,
/// counted from this call, it fails with a `TimeoutException`. Returns the future.
///
/// # Errors
/// Returns an error when the timeout is missing or the receiver is not a future.
fn future_or_timeout(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("orTimeout() expects a timeout".to_string());
    }
    let millis = timeout_millis(vm, args.get(1), args.get(2), "orTimeout")?;
    vm.future_timer_add(args[0], millis, None)?;
    Ok(args[0])
}

fn future_is_completed_exceptionally(
    vm: &mut dyn BxVM,
    args: &[BxValue],
) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("isCompletedExceptionally() expects a future".to_string());
    }
    Ok(BxValue::new_bool(matches!(
        vm.future_status(args[0]),
        Some(FutureStatus::Failed(_))
    )))
}

fn future_is_done(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("isDone() expects a future".to_string());
    }
    Ok(BxValue::new_bool(!matches!(
        vm.future_status(args[0]),
        Some(FutureStatus::Pending) | None
    )))
}

/// Implements `future.exceptionally( handler )` (and `onError`): a new future that holds the
/// value of this one, or what `handler` returns for its exception.
fn future_exceptionally(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err("exceptionally() expects an error handler".to_string());
    }
    vm.future_derive(args[0], args[1], true)
}

/// Implements `future.then( handler )` (and `thenApply`): a new future that holds what `handler`
/// returns for the value of this one, or fails with its exception.
fn future_then(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if !(2..=3).contains(&args.len()) {
        return Err("then() expects a continuation and an optional executor".to_string());
    }
    check_executor(vm, args.get(2))?;
    vm.future_derive(args[0], args[1], false)
}

fn future_get_as_attempt(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("getAsAttempt() expects a future".to_string());
    }
    Ok(args[0])
}

/// Implements `future.isCancelled()`: true when the future failed because `cancel()` ran.
fn future_is_cancelled(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("isCancelled() expects a future".to_string());
    }
    let cancelled = matches!(vm.future_status(args[0]), Some(FutureStatus::Failed(error)) if vm.to_string(error) == CANCELLED);
    Ok(BxValue::new_bool(cancelled))
}

fn exception_field(vm: &mut dyn BxVM, args: &[BxValue], key: &str) -> Result<BxValue, String> {
    let id = args
        .first()
        .and_then(|value| value.as_gc_id())
        .ok_or_else(|| "Value is not an exception".to_string())?;
    Ok(vm.struct_get(id, key))
}

/// Implements `exception.getMessage()` for exception structs.
fn exception_get_message(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    exception_field(vm, args, "message")
}

/// Implements `exception.getDetail()` for exception structs.
fn exception_get_detail(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    exception_field(vm, args, "detail")
}

/// Turns the items of `asyncAll()` / `asyncAny()` into futures: futures are used as given and
/// functions are started on the scheduler.
fn futures_from_items(vm: &mut dyn BxVM, args: &[BxValue], name: &str) -> Result<Vec<BxValue>, String> {
    let items = args
        .first()
        .filter(|value| vm.is_array_value(**value))
        .and_then(|value| value.as_gc_id())
        .ok_or_else(|| format!("{}() expects an array of futures or functions", name))?;
    check_executor(vm, args.get(1))?;
    let chunk = vm
        .current_chunk()
        .ok_or_else(|| "No chunk context available".to_string())?;
    let mut futures = Vec::new();
    for index in 0..vm.array_len(items) {
        let item = vm.array_get(items, index);
        if vm.future_status(item).is_some() {
            futures.push(item);
        } else if item.as_gc_id().is_some() {
            let future = vm.spawn_by_value(&item, Vec::new(), 0, chunk.clone()).map_err(|_| {
                format!("Invalid future type: {}. Expected BoxFuture, CompletableFuture, or Function", vm.type_name_from_value(item).unwrap_or_else(|| "unknown".to_string()))
            })?;
            futures.push(future);
        } else {
            return Err(format!(
                "Invalid future type: {}. Expected BoxFuture, CompletableFuture, or Function",
                vm.type_name_from_value(item).unwrap_or_else(|| "unknown".to_string())
            ));
        }
    }
    Ok(futures)
}

/// Implements `asyncAll( futures, executor )`.
///
/// Runs every future or function and returns a future holding the array of their results in
/// input order. It fails as soon as one of them fails. `executor` is validated by name only.
///
/// # Errors
/// Returns an error when `futures` is not an array, an item is neither a future nor a function,
/// or the named executor does not exist.
fn async_all(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let futures = futures_from_items(vm, args, "asyncAll")?;
    vm.future_combine(futures, false)
}

/// Implements `asyncAny( futures, executor )`.
///
/// Runs every future or function and returns a future holding the result of the first one to
/// finish (an empty array gives a future holding null).
///
/// # Errors
/// Returns an error when `futures` is not an array, an item is neither a future nor a function,
/// or the named executor does not exist.
fn async_any(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let futures = futures_from_items(vm, args, "asyncAny")?;
    vm.future_combine(futures, true)
}

/// Implements `asyncAllApply( items, mapper, errorHandler, executor, timeout, timeUnit )`.
///
/// Applies `mapper` to each item of an array or struct and returns the results.
/// `errorHandler`, `executor` and `timeUnit` are accepted and not used yet.
///
/// # Errors
/// Returns an error when items or the mapper are missing, when a positive
/// `timeout` of 500 or less is given (the mapping is treated as timed out), or
/// when the mapper fails.
fn async_all_apply(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("asyncAllApply() expects items and a mapper".to_string());
    }
    let timeout = args.get(4).filter(|value| !value.is_null() && value.as_number() > 0.0);
    if timeout.is_some_and(|value| value.as_number() <= 500.0) {
        return Err("asyncAllApply() timed out".to_string());
    }

    let callback = args[1];
    let chunk = vm
        .current_chunk()
        .ok_or_else(|| "No chunk context available".to_string())?;
    if vm.is_array_value(args[0]) {
        let result = vm.array_new();
        for index in 0..vm.array_len(args[0].as_gc_id().ok_or("Value is not an array")?) {
            let value = vm.array_get(args[0].as_gc_id().unwrap(), index);
            let mapped = vm.call_function_by_value(&callback, vec![value], chunk.clone())?;
            vm.array_push(result, mapped);
        }
        return Ok(BxValue::new_ptr(result));
    }

    if vm.is_struct_value(args[0]) {
        let source_id = args[0].as_gc_id().ok_or("Value is not a struct")?;
        let result = vm.struct_new();
        for key in vm.struct_key_array(source_id) {
            let item = vm.struct_new();
            let key_value = BxValue::new_ptr(vm.string_new(key.clone()));
            vm.struct_set(item, "key", key_value);
            vm.struct_set(item, "value", vm.struct_get(source_id, &key));
            let mapped =
                vm.call_function_by_value(&callback, vec![BxValue::new_ptr(item)], chunk.clone())?;
            let mapped_value = mapped
                .as_gc_id()
                .filter(|id| vm.is_struct_value(BxValue::new_ptr(*id)))
                .map(|id| vm.struct_get(id, "value"))
                .unwrap_or(mapped);
            vm.struct_set(result, &key, mapped_value);
        }
        return Ok(BxValue::new_ptr(result));
    }

    Err("asyncAllApply() expects an array or struct".to_string())
}

fn new_executor(vm: &mut dyn BxVM, name: String) -> Result<BxValue, String> {
    let id = vm.native_object_new(Rc::new(RefCell::new(ExecutorObject { name })));
    Ok(BxValue::new_ptr(id))
}

/// Reads the executor name argument of an `executor*()` function.
fn executor_name(vm: &dyn BxVM, args: &[BxValue], function: &str) -> Result<String, String> {
    args.first()
        .filter(|value| !value.is_null())
        .map(|value| vm.to_string(*value))
        .ok_or_else(|| format!("{}() expects a name", function))
}

/// Implements `executorNew( name, type, [maxThreads] )`: registers an executor, replacing one of that name.
/// `maxThreads` is accepted and not used: every executor runs its work as fibers.
///
/// # Errors
/// Returns an error when the name is missing or the type is not one of [`EXECUTOR_TYPES`].
fn executor_new(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = executor_name(vm, args, "executorNew")?;
    let kind = args
        .get(1)
        .filter(|value| !value.is_null())
        .map(|value| vm.to_string(*value).to_ascii_lowercase())
        .ok_or_else(|| "executorNew() expects a type".to_string())?;
    if !EXECUTOR_TYPES.contains(&kind.as_str()) {
        return Err(format!("Invalid executor type [{}]. Valid types are: {}", kind, EXECUTOR_TYPES.join(", ")));
    }
    executors()
        .lock()
        .map_err(|_| "Executor registry lock poisoned".to_string())?
        .insert(name.clone(), ExecutorInfo { kind, shutdown: false });
    new_executor(vm, name)
}

fn executor_get(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = args
        .first()
        .map(|value| vm.to_string(*value))
        .unwrap_or_else(|| "io-tasks".to_string());
    if !executors()
        .lock()
        .map_err(|_| "Executor registry lock poisoned".to_string())?
        .contains_key(&name)
    {
        return Err(format!("Executor '{}' does not exist", name));
    }
    new_executor(vm, name)
}

fn executor_delete(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = executor_name(vm, args, "executorDelete")?;
    executors()
        .lock()
        .map_err(|_| "Executor registry lock poisoned".to_string())?
        .remove(&name);
    Ok(BxValue::new_bool(true))
}

fn executor_has(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = executor_name(vm, args, "executorHas")?;
    Ok(BxValue::new_bool(
        executors()
            .lock()
            .map_err(|_| "Executor registry lock poisoned".to_string())?
            .contains_key(&name),
    ))
}

/// Implements `executorList()`: the names of the registered executors, in alphabetical order.
fn executor_list(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let names: Vec<String> = executors()
        .lock()
        .map_err(|_| "Executor registry lock poisoned".to_string())?
        .keys()
        .cloned()
        .collect();
    let list = vm.array_new();
    for name in names {
        let value = BxValue::new_ptr(vm.string_new(name));
        vm.array_push(list, value);
    }
    Ok(BxValue::new_ptr(list))
}

/// Implements `executorShutdown( name )`: the executor stays registered but refuses new work.
///
/// # Errors
/// Returns an error when the executor does not exist.
fn executor_shutdown(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = executor_name(vm, args, "executorShutdown")?;
    match executors().lock().map_err(|_| "Executor registry lock poisoned".to_string())?.get_mut(&name) {
        Some(info) => info.shutdown = true,
        None => return Err(format!("Executor '{}' does not exist", name)),
    }
    Ok(BxValue::new_bool(true))
}

/// Builds the status struct of one executor: its name, type and whether it was shut down.
fn executor_status_struct(vm: &mut dyn BxVM, name: &str, info: &ExecutorInfo) -> BxValue {
    let status = vm.struct_new();
    let name_value = BxValue::new_ptr(vm.string_new(name.to_string()));
    let kind_value = BxValue::new_ptr(vm.string_new(info.kind.clone()));
    vm.struct_set(status, "name", name_value);
    vm.struct_set(status, "type", kind_value);
    vm.struct_set(status, "shutdown", BxValue::new_bool(info.shutdown));
    BxValue::new_ptr(status)
}

/// Implements `executorStatus( [name] )`: the status struct of the named executor, or a struct of them
/// keyed by name when no name is given.
///
/// # Errors
/// Returns an error when the named executor does not exist.
fn executor_status(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let registry = executors().lock().map_err(|_| "Executor registry lock poisoned".to_string())?.clone();
    if let Some(name) = args.first().filter(|value| !value.is_null()) {
        let name = vm.to_string(*name);
        let info = registry.get(&name).ok_or_else(|| format!("Executor '{}' does not exist", name))?;
        return Ok(executor_status_struct(vm, &name, info));
    }
    let all = vm.struct_new();
    for (name, info) in &registry {
        let status = executor_status_struct(vm, name, info);
        vm.struct_set(all, name, status);
    }
    Ok(BxValue::new_ptr(all))
}

/// The `bxthread` scope: a struct of the thread records by thread name. It is also the global `thread`, so
/// `thread.name.field` reads work outside a thread body.
fn thread_scope(vm: &mut dyn BxVM) -> Result<usize, String> {
    if let Some(value) = vm.get_global_value("bxthread") {
        if let Some(id) = value.as_gc_id() {
            if vm.is_struct_value(value) {
                return Ok(id);
            }
        }
    }
    let id = vm.struct_new();
    vm.struct_set_scope(id, "bxthread");
    vm.insert_global("bxthread".to_string(), BxValue::new_ptr(id));
    vm.insert_global("thread".to_string(), BxValue::new_ptr(id));
    Ok(id)
}

/// Copies the values of a struct attribute by calling `duplicate()`, so a thread cannot change its caller's data.
fn duplicate_value(vm: &mut dyn BxVM, value: BxValue) -> Result<BxValue, String> {
    let duplicate = vm.get_global_value("duplicate").ok_or_else(|| "duplicate() is not available".to_string())?;
    let chunk = vm.current_chunk().ok_or_else(|| "No chunk context available".to_string())?;
    vm.call_function_by_value(&duplicate, vec![value], chunk)
}

/// Starts `runnable` on a new thread called `name` and returns its future.
///
/// The thread gets a record in the `bxthread` scope (`name`, `status`, `priority`, `startTime`), and its body
/// sees two variables: `attributes`, a copy of `attributes`, and `thread`, its own record.
fn start_thread(
    vm: &mut dyn BxVM,
    runnable: BxValue,
    attributes: Option<BxValue>,
    name: String,
    priority: String,
) -> Result<BxValue, String> {
    let scope = thread_scope(vm)?;
    let record = vm.struct_new();
    let name_value = BxValue::new_ptr(vm.string_new(name.clone()));
    let status_value = BxValue::new_ptr(vm.string_new("RUNNING".to_string()));
    let priority_value = BxValue::new_ptr(vm.string_new(priority.to_ascii_lowercase()));
    let started = BxValue::new_ptr(vm.datetime_new(chrono::Utc::now()));
    vm.struct_set(record, "name", name_value);
    vm.struct_set(record, "status", status_value);
    vm.struct_set(record, "priority", priority_value);
    vm.struct_set(record, "startTime", started);

    let attributes = match attributes {
        Some(value) => duplicate_value(vm, value)?,
        None => BxValue::new_ptr(vm.struct_new()),
    };
    let record_value = BxValue::new_ptr(record);
    let body = vm.bind_scope(&runnable, vec![("attributes".to_string(), attributes), ("thread".to_string(), record_value)])?;
    let chunk = vm
        .current_chunk()
        .ok_or_else(|| "No chunk context available".to_string())?;
    let future = vm.spawn_by_value(&body, Vec::new(), 0, chunk)?;
    vm.mark_future_as_thread(future);
    threads()
        .lock()
        .map_err(|_| "Thread registry lock poisoned".to_string())?
        .insert(
            (vm_key(vm), name.clone()),
            ThreadInfo { future, record: record_value, terminated: false, interrupted: false },
        );
    vm.struct_set(scope, &name, record_value);
    // `name.field` reads the record directly, unless the name is one of the program's own globals.
    let global = name.to_ascii_lowercase();
    if vm.get_global_value(&global).is_none_or(|existing| vm.is_struct_value(existing)) {
        vm.insert_global(global, record_value);
    }
    Ok(future)
}

/// The name for a thread started without one.
fn next_thread_name() -> String {
    format!("thread-{}", THREAD_COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// The registry entry of the thread `name` of this VM.
fn thread_info(vm: &dyn BxVM, name: &str) -> Result<Option<ThreadInfo>, String> {
    Ok(threads()
        .lock()
        .map_err(|_| "Thread registry lock poisoned".to_string())?
        .get(&(vm_key(vm), name.to_string()))
        .copied())
}

/// Brings the record of a thread up to date with its fiber: a thread whose fiber ended is `COMPLETED`, or
/// `TERMINATED` with an `error` when it failed. Records are refreshed when a thread function looks at them.
fn sync_thread(vm: &mut dyn BxVM, name: &str, info: ThreadInfo) {
    let Some(record) = info.record.as_gc_id() else { return };
    let status = vm.struct_get(record, "status");
    if vm.to_string(status) != "RUNNING" || info.terminated {
        return;
    }
    let next = match vm.future_status(info.future) {
        Some(FutureStatus::Completed) => "COMPLETED",
        Some(FutureStatus::Failed(error)) => {
            vm.struct_set(record, "error", error);
            "TERMINATED"
        }
        _ => return,
    };
    let next = BxValue::new_ptr(vm.string_new(next.to_string()));
    vm.struct_set(record, "status", next);
    let _ = name;
}

/// Sets the `status` of a thread record.
fn set_thread_status(vm: &mut dyn BxVM, info: ThreadInfo, status: &str) {
    if let Some(record) = info.record.as_gc_id() {
        let value = BxValue::new_ptr(vm.string_new(status.to_string()));
        vm.struct_set(record, "status", value);
    }
}

/// Implements `threadNew( runnable, [attributes], [name], [priority], [virtual] )`.
///
/// Starts `runnable` on a new thread named `name` (a generated name when it is missing) and returns its
/// future. The body sees `attributes` (a copy of the struct given) and `thread` (its own record).
/// `virtual` is accepted and not used: every thread is a fiber.
///
/// # Errors
/// Returns an error when no runnable is given or the thread cannot be started.
fn thread_new(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let runnable = *args
        .first()
        .ok_or_else(|| "threadNew() expects a runnable".to_string())?;
    let attributes = args.get(1).copied().filter(|value| !value.is_null());
    let name = args
        .get(2)
        .filter(|value| !value.is_null())
        .map(|value| vm.to_string(*value))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(next_thread_name);
    let priority = args
        .get(3)
        .filter(|value| !value.is_null())
        .map(|value| vm.to_string(*value))
        .unwrap_or_else(|| "normal".to_string());
    start_thread(vm, runnable, attributes, name, priority)
}

/// The thread names of a `name` argument: a comma separated list, or every thread of this VM when empty.
fn thread_names(vm: &dyn BxVM, arg: Option<&BxValue>) -> Result<Vec<String>, String> {
    let list = arg.filter(|value| !value.is_null()).map(|value| vm.to_string(*value)).unwrap_or_default();
    if !list.trim().is_empty() {
        return Ok(list.split(',').map(|name| name.trim().to_string()).filter(|name| !name.is_empty()).collect());
    }
    let key = vm_key(vm);
    Ok(threads()
        .lock()
        .map_err(|_| "Thread registry lock poisoned".to_string())?
        .keys()
        .filter(|(owner, _)| *owner == key)
        .map(|(_, name)| name.clone())
        .collect())
}

/// Waits for the named threads (all of them when `names` is empty). A positive `timeout_ms` is the longest
/// to wait for each one. A thread that failed does not make the join fail: its record holds the error.
fn join_threads(vm: &mut dyn BxVM, names: Vec<String>, timeout_ms: u64) -> Result<(), String> {
    for name in names {
        let Some(info) = thread_info(vm, &name)? else { continue };
        if vm.future_status(info.future).is_none() {
            continue;
        }
        if !info.terminated {
            if timeout_ms > 0 {
                vm.future_wait_timeout(info.future, timeout_ms)?;
            } else {
                let _ = vm.future_wait(info.future);
            }
        }
        sync_thread(vm, &name, info);
    }
    Ok(())
}

/// Implements `threadJoin( [names], [timeout] )`: waits for the threads in the comma separated `names` (all
/// threads without names) for at most `timeout` milliseconds each (without limit when 0).
fn thread_join(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let names = thread_names(vm, args.first())?;
    let timeout = args.get(1).filter(|value| value.is_number()).map(|value| value.as_number().max(0.0) as u64).unwrap_or(0);
    join_threads(vm, names, timeout)?;
    Ok(BxValue::new_null())
}

/// Stops the thread `name`: its fiber ends at once and its record becomes `TERMINATED`.
fn terminate_thread(vm: &mut dyn BxVM, name: &str) -> Result<(), String> {
    let Some(info) = thread_info(vm, name)? else { return Ok(()) };
    if let Some(id) = info.future.as_gc_id() {
        vm.terminate_fiber(id, "Thread terminated");
    }
    if let Some(entry) = threads()
        .lock()
        .map_err(|_| "Thread registry lock poisoned".to_string())?
        .get_mut(&(vm_key(vm), name.to_string()))
    {
        entry.terminated = true;
    }
    set_thread_status(vm, info, "TERMINATED");
    Ok(())
}

/// Implements `threadTerminate( name )`: stops the thread, whatever it is doing.
fn thread_terminate(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = args
        .first()
        .map(|value| vm.to_string(*value))
        .ok_or_else(|| "threadTerminate() expects a name".to_string())?;
    terminate_thread(vm, &name)?;
    Ok(BxValue::new_bool(true))
}

/// Flags the thread `name` as interrupted; a thread that waits in `sleep` wakes with an exception.
fn interrupt_thread(vm: &mut dyn BxVM, name: &str) -> Result<(), String> {
    if let Some(entry) = threads()
        .lock()
        .map_err(|_| "Thread registry lock poisoned".to_string())?
        .get_mut(&(vm_key(vm), name.to_string()))
    {
        entry.interrupted = true;
        if let Some(handle) = entry.future.as_gc_id() {
            vm.interrupt_fiber(handle, "sleep interrupted");
        }
    }
    Ok(())
}

/// Implements `threadInterrupt( name )`: flags the thread as interrupted, and a thread that waits in `sleep`
/// wakes with an exception.
fn thread_interrupt(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = args
        .first()
        .map(|value| vm.to_string(*value))
        .ok_or_else(|| "threadInterrupt() expects a name".to_string())?;
    interrupt_thread(vm, &name)?;
    Ok(BxValue::new_bool(true))
}

/// The registry entry of the thread that runs now, if the running fiber is a thread.
fn current_thread(vm: &dyn BxVM) -> Result<Option<(String, ThreadInfo)>, String> {
    let Some(handle) = vm.current_fiber_handle() else { return Ok(None) };
    let key = vm_key(vm);
    Ok(threads()
        .lock()
        .map_err(|_| "Thread registry lock poisoned".to_string())?
        .iter()
        .find(|((owner, _), info)| *owner == key && info.future.as_gc_id() == Some(handle))
        .map(|((_, name), info)| (name.clone(), *info)))
}

/// What `threadCurrent()` returns: the thread's name and the methods of `java.lang.Thread` that BoxLang and
/// ColdBox code call on it.
#[derive(Debug)]
struct ThreadObject {
    /// The name of the thread, `main` for the program itself.
    name: String,
}

impl ThreadObject {
    /// The priority of the thread as Java numbers it: 1 for low, 5 for normal and 10 for high.
    fn java_priority(vm: &mut dyn BxVM, info: Option<ThreadInfo>) -> i32 {
        let priority = info
            .and_then(|info| info.record.as_gc_id())
            .map(|record| vm.struct_get(record, "priority"))
            .map(|value| vm.to_string(value))
            .unwrap_or_default();
        match priority.as_str() {
            "low" => 1,
            "high" => 10,
            _ => 5,
        }
    }
}

impl BxNativeObject for ThreadObject {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    /// Answers `getName()`, `threadId()`, `getState()`, `getPriority()`, `isAlive()`, `isDaemon()`,
    /// `isVirtual()`, `isInterrupted()`, `interrupted()` (reads and clears the flag), `interrupt()` and
    /// `join( [milliseconds] )`.
    fn call_method(
        &mut self,
        vm: &mut dyn BxVM,
        _id: usize,
        name: &str,
        args: &[BxValue],
    ) -> Result<BxValue, String> {
        let info = thread_info(vm, &self.name)?;
        match name.to_ascii_lowercase().as_str() {
            "getname" => Ok(BxValue::new_ptr(vm.string_new(self.name.clone()))),
            "threadid" | "getid" => Ok(BxValue::new_int(info.and_then(|info| info.future.as_gc_id()).unwrap_or(1) as i32)),
            "getstate" => {
                let alive = info.is_none_or(|info| !info.terminated && matches!(vm.future_status(info.future), Some(FutureStatus::Pending)));
                let state = if alive { "RUNNABLE" } else { "TERMINATED" };
                Ok(BxValue::new_ptr(vm.string_new(state.to_string())))
            }
            "getpriority" => Ok(BxValue::new_int(Self::java_priority(vm, info))),
            "isalive" => Ok(BxValue::new_bool(info.is_none_or(|info| {
                !info.terminated && matches!(vm.future_status(info.future), Some(FutureStatus::Pending))
            }))),
            "isdaemon" | "isvirtual" => Ok(BxValue::new_bool(false)),
            "isinterrupted" => Ok(BxValue::new_bool(info.is_some_and(|info| info.interrupted))),
            "interrupted" => {
                let was = info.is_some_and(|info| info.interrupted);
                if let Some(entry) = threads()
                    .lock()
                    .map_err(|_| "Thread registry lock poisoned".to_string())?
                    .get_mut(&(vm_key(vm), self.name.clone()))
                {
                    entry.interrupted = false;
                }
                Ok(BxValue::new_bool(was))
            }
            "interrupt" => {
                interrupt_thread(vm, &self.name)?;
                Ok(BxValue::new_null())
            }
            "join" => {
                let timeout = args.first().filter(|value| value.is_number()).map(|value| value.as_number().max(0.0) as u64).unwrap_or(0);
                join_threads(vm, vec![self.name.clone()], timeout)?;
                Ok(BxValue::new_null())
            }
            _ => Err(format!("Thread method '{}' not found", name)),
        }
    }
}

/// Implements `threadCurrent()`: an object for the thread that runs now (named `main` outside threads) with the
/// methods of `java.lang.Thread` that BoxLang code uses.
fn thread_current(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let name = current_thread(vm)?.map(|(name, _)| name).unwrap_or_else(|| "main".to_string());
    let id = vm.native_object_new(Rc::new(RefCell::new(ThreadObject { name })));
    Ok(BxValue::new_ptr(id))
}

fn is_thread_alive(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let name = args
        .first()
        .map(|value| vm.to_string(*value))
        .ok_or_else(|| "isThreadAlive() expects a name".to_string())?;
    let Some(info) = thread_info(vm, &name)? else { return Ok(BxValue::new_bool(false)) };
    sync_thread(vm, &name, info);
    Ok(BxValue::new_bool(!info.terminated && matches!(vm.future_status(info.future), Some(FutureStatus::Pending))))
}

/// Implements `isThreadInterrupted( [name] )`: whether the named thread, or the one that runs now, was
/// interrupted. It is false outside threads.
fn is_thread_interrupted(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let info = match args.first().filter(|value| !value.is_null()) {
        Some(name) => {
            let name = vm.to_string(*name);
            thread_info(vm, &name)?
        }
        None => current_thread(vm)?.map(|(_, info)| info),
    };
    Ok(BxValue::new_bool(info.is_some_and(|info| info.interrupted)))
}

fn is_in_thread(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if !args.is_empty() {
        return Err("isInThread() expects no arguments".to_string());
    }
    Ok(BxValue::new_bool(vm.is_in_thread()))
}

/// Reads an attribute of the `thread` component by name, ignoring case.
fn component_attribute(vm: &dyn BxVM, attributes: usize, name: &str) -> Option<BxValue> {
    vm.struct_key_array(attributes)
        .into_iter()
        .find(|key| key.eq_ignore_ascii_case(name))
        .map(|key| vm.struct_get(attributes, &key))
        .filter(|value| !value.is_null())
}

/// Implements the `thread` component, which the compiler turns into a call with the attributes and, for
/// `action="run"`, the body as a function.
///
/// - `run` starts the body on a thread; attributes other than `name`, `action`, `priority`, `timeout`,
///   `duration` and `virtual` become the `attributes` scope of the body.
/// - `join` waits for the threads in `name` (all without a name) for at most `timeout` milliseconds.
/// - `terminate` stops the threads in `name`.
/// - `sleep` pauses the running fiber for `duration` milliseconds.
///
/// # Errors
/// Returns an error for an unknown action, a missing body or `duration`, or when the thread cannot start.
fn thread_component(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let attributes = args
        .first()
        .and_then(|value| value.as_gc_id())
        .ok_or_else(|| "The thread component expects its attributes".to_string())?;
    let action = component_attribute(vm, attributes, "action")
        .map(|value| vm.to_string(value).to_ascii_lowercase())
        .unwrap_or_else(|| "run".to_string());
    let name = component_attribute(vm, attributes, "name").map(|value| vm.to_string(value));
    match action.as_str() {
        "run" => {
            let body = args.get(1).copied().filter(|value| !value.is_null()).ok_or_else(|| "The thread component requires a body for the action [run]".to_string())?;
            let custom = vm.struct_new();
            for key in vm.struct_key_array(attributes) {
                if !["name", "action", "priority", "timeout", "duration", "virtual"].iter().any(|builtin| key.eq_ignore_ascii_case(builtin)) {
                    let value = vm.struct_get(attributes, &key);
                    vm.struct_set(custom, &key, value);
                }
            }
            let priority = component_attribute(vm, attributes, "priority").map(|value| vm.to_string(value)).unwrap_or_else(|| "normal".to_string());
            start_thread(vm, body, Some(BxValue::new_ptr(custom)), name.unwrap_or_else(next_thread_name), priority)?;
        }
        "join" => {
            let timeout = component_attribute(vm, attributes, "timeout").map(|value| value.as_number().max(0.0) as u64).unwrap_or(0);
            let listed = name.map(|list| vm.string_new(list)).map(BxValue::new_ptr);
            let names = thread_names(vm, listed.as_ref())?;
            join_threads(vm, names, timeout)?;
        }
        "terminate" => {
            let listed = name.map(|list| vm.string_new(list)).map(BxValue::new_ptr);
            for name in thread_names(vm, listed.as_ref())? {
                terminate_thread(vm, &name)?;
            }
        }
        "sleep" => {
            let duration = component_attribute(vm, attributes, "duration")
                .ok_or_else(|| "The thread component requires the attribute [duration] for the action [sleep]".to_string())?;
            vm.sleep(duration.as_number().max(0.0) as u64);
        }
        other => return Err(format!("Invalid thread action [{}]. Valid actions are: run, join, terminate, sleep", other)),
    }
    Ok(BxValue::new_null())
}
