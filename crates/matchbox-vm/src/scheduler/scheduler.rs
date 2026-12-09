//! The scheduler: a named set of tasks with a lifecycle (startup, shutdown, restart).
//!
//! Like the rest of this module it holds no clocks, threads or callbacks. The glue asks it what to
//! do, does it (calling the hooks, handing plans to the driver) and tells it how it went.

use super::record::TaskRecord;
use super::task::{Plan, TaskSpec};
use super::time::ZoneId;
use chrono::{DateTime, Utc};

/// What happened to one task at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskStart {
    /// Hand this plan to the driver.
    Scheduled {
        /// The task's name.
        name: String,
        /// What to schedule.
        plan: Plan,
    },
    /// The task is not scheduled, for this reason.
    Skipped {
        /// The task's name.
        name: String,
        /// Why.
        reason: StartSkip,
    },
}

/// Why startup did not schedule a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartSkip {
    /// The scheduler is shutting down.
    ShuttingDown,
    /// The task is disabled.
    Disabled,
    /// The task was scheduled already.
    AlreadyScheduled,
    /// The task has nothing to call. The record's error is set.
    NoCallable(String),
}

/// What `task()` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Registered {
    /// Where the task is in the scheduler's list.
    pub index: usize,
    /// True when a task of the same name was replaced. The glue cancels the old one and warns.
    pub replaced: bool,
}

/// A scheduler's tasks and lifecycle, with a payload `T` the glue keeps per task.
#[derive(Debug)]
pub struct SchedulerCore<T> {
    /// The scheduler's name.
    name: String,
    /// The zone its tasks start in.
    timezone: ZoneId,
    /// The registered tasks in registration order.
    tasks: Vec<TaskRecord<T>>,
    /// True between startup and shutdown.
    started: bool,
    /// When it started.
    started_at: Option<DateTime<Utc>>,
    /// True from the first moment of a shutdown until it ends or restarts.
    shutting_down: bool,
}

impl<T> SchedulerCore<T> {
    /// A scheduler that has not started.
    pub fn new(name: &str, timezone: ZoneId) -> Self {
        Self { name: name.to_string(), timezone, tasks: Vec::new(), started: false, started_at: None, shutting_down: false }
    }

    /// The scheduler's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Renames the scheduler.
    pub fn set_name(&mut self, name: &str) {
        self.name = name.to_string();
    }

    /// The zone new tasks start in.
    pub fn timezone(&self) -> &ZoneId {
        &self.timezone
    }

    /// Sets the zone new tasks start in. Tasks that exist keep theirs.
    pub fn set_timezone(&mut self, timezone: ZoneId) {
        self.timezone = timezone;
    }

    /// True between startup and shutdown.
    pub fn has_started(&self) -> bool {
        self.started
    }

    /// True while a shutdown is in progress.
    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down
    }

    /// When the scheduler started, `None` when it has not.
    pub fn started_at(&self) -> Option<DateTime<Utc>> {
        self.started_at
    }

    /// Registers a task. A task with the name of an existing one replaces it in the same place.
    ///
    /// # Errors
    ///
    /// Fails with BoxLang's messages for a blank name and for a scheduler that is shutting down.
    pub fn task(&mut self, name: &str, group: &str, payload: T, now: DateTime<Utc>) -> Result<Registered, String> {
        if name.trim().is_empty() {
            return Err(format!("A scheduled task needs a name, but scheduler [{}] was given an empty one", self.name));
        }
        if self.shutting_down {
            return Err(format!("Scheduler [{}] is shutting down and cannot register task [{name}]", self.name));
        }
        let spec = TaskSpec::new(name, group, self.timezone.clone());
        let record = TaskRecord::new(name, group, spec, payload, self.timezone.to_local(now));
        match self.tasks.iter().position(|t| t.name == name) {
            Some(index) => {
                self.tasks[index] = record;
                Ok(Registered { index, replaced: true })
            }
            None => {
                self.tasks.push(record);
                Ok(Registered { index: self.tasks.len() - 1, replaced: false })
            }
        }
    }

    /// Registers a task that is disabled from the start (`xtask`).
    ///
    /// # Errors
    ///
    /// The errors of [`SchedulerCore::task`].
    pub fn xtask(&mut self, name: &str, group: &str, payload: T, now: DateTime<Utc>) -> Result<Registered, String> {
        let registered = self.task(name, group, payload, now)?;
        self.tasks[registered.index].spec.disable();
        Ok(registered)
    }

    /// True when a task has this name.
    pub fn has_task(&self, name: &str) -> bool {
        self.tasks.iter().any(|t| t.name == name)
    }

    /// The names of the tasks, sorted.
    pub fn registered_tasks(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tasks.iter().map(|t| t.name.clone()).collect();
        names.sort();
        names
    }

    /// The tasks in registration order.
    pub fn records(&self) -> &[TaskRecord<T>] {
        &self.tasks
    }

    /// The tasks in registration order, to change.
    pub fn records_mut(&mut self) -> &mut [TaskRecord<T>] {
        &mut self.tasks
    }

    /// The error of a name no task has, listing the names that exist.
    fn missing(&self, name: &str) -> String {
        format!("No task found with the name: ({name}). Registered tasks are ([{}])", self.registered_tasks().join(", "))
    }

    /// The record of a task.
    ///
    /// # Errors
    ///
    /// Fails with BoxLang's message when there is no such task.
    pub fn record(&self, name: &str) -> Result<&TaskRecord<T>, String> {
        self.tasks.iter().find(|t| t.name == name).ok_or_else(|| self.missing(name))
    }

    /// The record of a task, to change.
    ///
    /// # Errors
    ///
    /// Fails with BoxLang's message when there is no such task.
    pub fn record_mut(&mut self, name: &str) -> Result<&mut TaskRecord<T>, String> {
        match self.tasks.iter().position(|t| t.name == name) {
            Some(index) => Ok(&mut self.tasks[index]),
            None => Err(self.missing(name)),
        }
    }

    /// Takes a task out. The glue cancels it if it was scheduled.
    ///
    /// # Errors
    ///
    /// Fails with BoxLang's message when there is no such task.
    pub fn remove_task(&mut self, name: &str) -> Result<TaskRecord<T>, String> {
        match self.tasks.iter().position(|t| t.name == name) {
            Some(index) => Ok(self.tasks.remove(index)),
            None => Err(self.missing(name)),
        }
    }

    /// Empties the task list.
    pub fn clear_tasks(&mut self) {
        self.tasks.clear();
    }

    /// Starts the scheduler: works out what each task asks of the executor, in registration order.
    /// `None` when it has started already, which does nothing. The glue hands each
    /// [`TaskStart::Scheduled`] plan to the driver, reports a driver failure with
    /// [`TaskRecord`]'s `error` fields, and then runs the script's `onStartup`.
    pub fn startup(&mut self, now: DateTime<Utc>) -> Option<Vec<TaskStart>> {
        if self.started {
            return None;
        }
        self.shutting_down = false;
        for task in &mut self.tasks {
            task.accepting_submissions = true;
        }
        let mut report = Vec::new();
        for task in &mut self.tasks {
            let name = task.name.clone();
            let local = task.spec.timezone.to_local(now);
            if task.spec.disabled {
                task.disabled = true;
                report.push(TaskStart::Skipped { name, reason: StartSkip::Disabled });
            } else if task.scheduled_at.is_some() {
                report.push(TaskStart::Skipped { name, reason: StartSkip::AlreadyScheduled });
            } else if !task.callable {
                task.error = true;
                task.error_message = format!("Task [{name}] has no callable. Register a closure, function or object with call() before starting it");
                report.push(TaskStart::Skipped { name, reason: StartSkip::NoCallable(task.error_message.clone()) });
            } else {
                let plan = task.spec.plan(local);
                task.scheduled_at = Some(local);
                report.push(TaskStart::Scheduled { name, plan });
            }
        }
        self.started = true;
        self.started_at = Some(now);
        Some(report)
    }

    /// Starts one task of a scheduler that has started, as [`SchedulerCore::startup`] does for each task:
    /// a task added after the startup, or one that has not been scheduled yet.
    ///
    /// # Errors
    ///
    /// Fails when the task does not exist.
    pub fn startup_task(&mut self, name: &str, now: DateTime<Utc>) -> Result<TaskStart, String> {
        let task = self.tasks.iter_mut().find(|t| t.name == name).ok_or_else(|| format!("Task [{name}] does not exist"))?;
        task.accepting_submissions = true;
        let local = task.spec.timezone.to_local(now);
        Ok(if task.spec.disabled {
            task.disabled = true;
            TaskStart::Skipped { name: name.to_string(), reason: StartSkip::Disabled }
        } else if task.scheduled_at.is_some() {
            TaskStart::Skipped { name: name.to_string(), reason: StartSkip::AlreadyScheduled }
        } else if !task.callable {
            task.error = true;
            task.error_message = format!("Task [{name}] has no callable. Register a closure, function or object with call() before starting it");
            TaskStart::Skipped { name: name.to_string(), reason: StartSkip::NoCallable(task.error_message.clone()) }
        } else {
            let plan = task.spec.plan(local);
            task.scheduled_at = Some(local);
            TaskStart::Scheduled { name: name.to_string(), plan }
        })
    }

    /// Begins a shutdown: nothing may be registered or run from this moment. False when the
    /// scheduler has not started, which does nothing. The glue then runs `onShutdown`, cancels the
    /// scheduled tasks, waits for the running ones and calls [`SchedulerCore::complete_shutdown`].
    pub fn begin_shutdown(&mut self) -> bool {
        if !self.started {
            return false;
        }
        self.shutting_down = true;
        for task in &mut self.tasks {
            task.accepting_submissions = false;
        }
        true
    }

    /// Ends a shutdown: the tasks are gone and the scheduler has stopped.
    pub fn complete_shutdown(&mut self) {
        self.tasks.clear();
        self.started = false;
        self.started_at = None;
    }

    /// Lets a scheduler that finished a shutdown take tasks again, which a restart needs before it
    /// configures its tasks anew.
    pub fn reopen(&mut self) {
        self.shutting_down = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::time::TimeUnit;
    use chrono::NaiveDate;

    fn now() -> DateTime<Utc> {
        NaiveDate::from_ymd_opt(2026, 12, 9).unwrap().and_hms_opt(9, 0, 0).unwrap().and_utc()
    }

    fn scheduler() -> SchedulerCore<u32> {
        SchedulerCore::new("main", ZoneId::utc())
    }

    #[test]
    fn registering_tasks() {
        let mut s = scheduler();
        assert_eq!(s.task("", "", 0, now()).unwrap_err(), "A scheduled task needs a name, but scheduler [main] was given an empty one");
        assert_eq!(s.task("  ", "", 0, now()).unwrap_err(), "A scheduled task needs a name, but scheduler [main] was given an empty one");
        assert_eq!(s.task("b", "", 1, now()).unwrap(), Registered { index: 0, replaced: false });
        assert_eq!(s.task("a", "", 2, now()).unwrap(), Registered { index: 1, replaced: false });
        // a second task of the same name replaces the first, in the same place
        assert_eq!(s.task("b", "", 3, now()).unwrap(), Registered { index: 0, replaced: true });
        assert_eq!(s.records()[0].payload, 3);
        assert_eq!(s.registered_tasks(), ["a", "b"]);
        assert_eq!(s.record("zz").unwrap_err(), "No task found with the name: (zz). Registered tasks are ([a, b])");
        s.xtask("x", "", 0, now()).unwrap();
        assert!(s.record("x").unwrap().spec.disabled);
        assert_eq!(s.remove_task("x").unwrap().name, "x");
        assert!(!s.has_task("x"));
    }

    #[test]
    fn startup_plans_what_can_run() {
        let mut s = scheduler();
        s.task("ok", "", 0, now()).unwrap();
        s.task("off", "", 0, now()).unwrap();
        s.task("empty", "", 0, now()).unwrap();
        for (name, callable) in [("ok", true), ("off", true), ("empty", false)] {
            s.record_mut(name).unwrap().callable = callable;
        }
        s.record_mut("ok").unwrap().spec.every(5, TimeUnit::Minutes).unwrap();
        s.record_mut("off").unwrap().spec.disable();
        let report = s.startup(now()).unwrap();
        assert!(s.has_started() && s.started_at() == Some(now()));
        assert_eq!(report.len(), 3);
        assert!(matches!(&report[0], TaskStart::Scheduled { name, plan } if name == "ok" && plan.unit == TimeUnit::Minutes));
        assert_eq!(report[1], TaskStart::Skipped { name: "off".into(), reason: StartSkip::Disabled });
        assert!(matches!(&report[2], TaskStart::Skipped { reason: StartSkip::NoCallable(m), .. } if m == "Task [empty] has no callable. Register a closure, function or object with call() before starting it"));
        assert!(s.record("empty").unwrap().error && s.record("off").unwrap().disabled);
        // starting again does nothing
        assert!(s.startup(now()).is_none());
    }

    #[test]
    fn shutdown_and_restart() {
        let mut s = scheduler();
        assert!(!s.begin_shutdown(), "a scheduler that has not started has nothing to shut down");
        s.task("a", "", 0, now()).unwrap();
        s.record_mut("a").unwrap().callable = true;
        s.startup(now()).unwrap();
        assert!(s.begin_shutdown());
        assert!(s.is_shutting_down() && !s.records()[0].accepting_submissions);
        assert_eq!(s.task("b", "", 0, now()).unwrap_err(), "Scheduler [main] is shutting down and cannot register task [b]");
        s.complete_shutdown();
        assert!(!s.has_started() && s.records().is_empty() && s.started_at().is_none());
        // a restart reopens, registers again and starts
        s.reopen();
        s.task("a", "", 0, now()).unwrap();
        s.record_mut("a").unwrap().callable = true;
        assert!(s.startup(now()).is_some());
        assert!(!s.is_shutting_down());
    }
}
