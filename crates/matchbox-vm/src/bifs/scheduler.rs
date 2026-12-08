//! The script side of the scheduler: `schedulerNew()` and the other `scheduler*` BIFs, the scheduler
//! object, and the task object with BoxLang's `ScheduledTask` DSL.
//!
//! The rules live in [`crate::scheduler`]. This module turns script values into calls on them,
//! keeps the script's callbacks rooted, runs a task (hooks, body, statistics) and wraps errors the
//! way BoxLang does.

use crate::scheduler::record::{RunOutcome, RunStart};
use crate::scheduler::scheduler::{SchedulerCore, StartSkip, TaskStart};
use crate::scheduler::task::{PlanKind, TaskSpec, WhenGate};
use crate::scheduler::time::{Clock, SystemClock, TimeUnit, ZoneId};
use crate::types::{BxNativeObject, BxVM, BxValue, NativeBif};
use crate::vm::gc::RootedValue;
use chrono::{DateTime, NaiveDateTime, Utc};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::cache::{attempt_of, object, string, typed_error};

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
                let (delay, unit) = (number_arg(vm, args, 0, 0.0) as i64, args.get(1).map(|u| vm.to_string(*u)));
                let unit = match unit.map(|u| TimeUnit::parse(&u)).transpose() {
                    Ok(unit) => unit.unwrap_or(TimeUnit::Milliseconds),
                    Err(message) => return fail(vm, message),
                };
                Some(self.with_spec(|s, _, _| {
                    s.spaced_delay(delay, unit);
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
                run_task(vm, &self.scheduler, &self.name, force)?;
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

/// Runs one task once, as the executor or `task.run()` does: decides whether it runs, calls the
/// hooks and the body, and records the outcome. A forced run skips the checks.
///
/// # Errors
///
/// Fails when the task is not found. An error of the task body is a failed run, not an error here.
pub(super) fn run_task(vm: &mut dyn BxVM, scheduler: &Shared, name: &str, force: bool) -> Result<(), String> {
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
        core.record_mut(name)?.begin_run(started, None, force, &mut || when_value)
    };
    if matches!(start, RunStart::Skip(_)) {
        return Ok(());
    }
    let (payload_hooks, method) = {
        let core = scheduler.borrow();
        let p = &core.record(name)?.payload;
        ((p.body.clone(), p.before.clone(), p.after.clone(), p.on_success.clone(), p.on_failure.clone()), p.method.clone())
    };
    let (body, before, after, on_success, on_failure) = payload_hooks;
    let tick = std::time::Instant::now();
    let outcome = (|| -> Result<(), String> {
        call_hook(vm, &before, vec![task])?;
        let chunk = vm.current_chunk().ok_or("No chunk context available")?;
        let result = match &body {
            Some(b) => {
                let value = vm.read_retained_value(b)?;
                if vm.instance_class_name(value).is_ok() { vm.call_method_by_value(value, &method, vec![], chunk)? } else { vm.call_function_by_value(&value, vec![], chunk)? }
            }
            None => BxValue::new_null(),
        };
        let rooted = if result.is_null() { None } else { Some(vm.retain_value(result)?) };
        scheduler.borrow_mut().record_mut(name)?.payload.last_result = rooted;
        let attempt = attempt_of(vm, Some(result))?;
        call_hook(vm, &after, vec![task, attempt])?;
        call_hook(vm, &on_success, vec![task, attempt])?;
        Ok(())
    })();
    let outcome_kind = match outcome {
        Ok(()) => RunOutcome::Success,
        Err(message) => {
            if vm.is_native_abort(&message) {
                RunOutcome::Abort
            } else {
                // The failure handlers get the error as a struct with its message.
                let exception = vm.struct_new();
                let text = string(vm, message.clone());
                vm.struct_set(exception, "message", text);
                let value = BxValue::new_ptr(exception);
                let _ = call_hook(vm, &on_failure, vec![task, value]);
                if let Ok(attempt) = attempt_of(vm, Some(value)) {
                    let _ = call_hook(vm, &after, vec![task, attempt]);
                }
                RunOutcome::Failure
            }
        }
    };
    let elapsed = i64::try_from(tick.elapsed().as_millis()).unwrap_or(i64::MAX);
    scheduler.borrow_mut().record_mut(name)?.finish_run(outcome_kind, now(), elapsed);
    Ok(())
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
                self.core.borrow_mut().set_name(&text_arg(vm, args, 0, ""));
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
                start_scheduler(vm, &self.core)?;
                Ok(this)
            }
            "shutdown" => {
                shutdown_scheduler(vm, &self.core, flag(0))?;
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

/// Starts a scheduler: plans its tasks. The tasks are handed to the executor by the driver.
fn start_scheduler(vm: &mut dyn BxVM, core: &Shared) -> Result<(), String> {
    let report = core.borrow_mut().startup(now());
    if let Some(report) = report {
        for entry in report {
            match entry {
                TaskStart::Scheduled { name, plan } => {
                    let _ = (name, plan.kind == PlanKind::Once);
                }
                TaskStart::Skipped { reason: StartSkip::NoCallable(_), .. } => {}
                TaskStart::Skipped { .. } => {}
            }
        }
    }
    let _ = vm;
    Ok(())
}

/// Shuts a scheduler down.
fn shutdown_scheduler(_vm: &mut dyn BxVM, core: &Shared, _force: bool) -> Result<(), String> {
    if core.borrow_mut().begin_shutdown() {
        core.borrow_mut().complete_shutdown();
    }
    Ok(())
}

/// Restarts a scheduler: shuts it down if it runs, reopens it, forgets its tasks (a scheduler class
/// registers them again in `configure()`) and starts it.
fn restart_scheduler(vm: &mut dyn BxVM, core: &Shared, force: bool) -> Result<(), String> {
    shutdown_scheduler(vm, core, force)?;
    {
        let mut scheduler = core.borrow_mut();
        scheduler.reopen();
        scheduler.clear_tasks();
    }
    start_scheduler(vm, core)
}

/// `schedulerNew( name [, timezone [, force]] )`.
fn scheduler_new(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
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
        shutdown_scheduler(vm, &core, force)?;
    }
    Ok(object(vm, SchedulerObject { core }))
}

/// Registers the `scheduler*` BIFs.
pub fn register_scheduler_bifs(bifs: &mut HashMap<String, NativeBif>) {
    bifs.insert("schedulernew".to_string(), NativeBif::positional(scheduler_new));
    bifs.insert("schedulerget".to_string(), NativeBif::positional(scheduler_get));
    bifs.insert("schedulerlist".to_string(), NativeBif::positional(scheduler_list));
    bifs.insert("schedulergetall".to_string(), NativeBif::positional(scheduler_get_all));
    bifs.insert("schedulerstats".to_string(), NativeBif::positional(scheduler_stats));
    bifs.insert("schedulershutdown".to_string(), NativeBif::positional(|vm, args| scheduler_lifecycle(vm, args, false)));
    bifs.insert("schedulerrestart".to_string(), NativeBif::positional(|vm, args| scheduler_lifecycle(vm, args, true)));
}
