//! A task as a scheduler holds it: its spec, its statistics, and the protocol of one run.
//!
//! The run protocol is two calls. [`TaskRecord::begin_run`] decides whether a tick runs, and
//! [`TaskRecord::finish_run`] records how it went. What happens in between (the hooks, the task
//! body, the cluster claim) belongs to the VM glue, which is why the record is generic over the
//! payload `T` the glue keeps with each task.

use super::task::{TaskSpec, WhenGate};
use chrono::{DateTime, NaiveDateTime, Utc};

/// How a run ended, which decides which counter it adds to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// The body returned.
    Success,
    /// The body threw. The failure handlers are the glue's.
    Failure,
    /// The body ended with `abort`, which BoxLang counts as a success.
    Abort,
}

/// Why a tick did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// The scheduler is shutting down and the task takes no more work.
    NotAccepting,
    /// The task is disabled.
    Disabled,
    /// A constraint, the `when` predicate or the cron gate said no.
    Constrained,
}

/// The decision of [`TaskRecord::begin_run`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStart {
    /// Do not run.
    Skip(SkipReason),
    /// Run. `fire_time` is the cron fire time that matched, which a cluster claim uses as the
    /// occurrence instead of the tick that found it.
    Run {
        /// The matched cron fire time, in the task's zone.
        fire_time: Option<NaiveDateTime>,
    },
}

/// The numbers a task reports in its stats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskState {
    /// When the task was created, local time.
    pub created: NaiveDateTime,
    /// When it last finished a run.
    pub last_run: Option<NaiveDateTime>,
    /// When it runs next, as BoxLang reports it.
    pub next_run: Option<NaiveDateTime>,
    /// Runs finished, successful or not.
    pub total_runs: u64,
    /// Runs that failed.
    pub total_failures: u64,
    /// Runs that succeeded (an `abort` counts).
    pub total_success: u64,
    /// How long the last run took, in milliseconds.
    pub last_execution_ms: i64,
    /// False once a run has started.
    pub never_run: bool,
}

/// A task registered in a scheduler.
#[derive(Debug, Clone)]
pub struct TaskRecord<T> {
    /// The task's name, unique in its scheduler.
    pub name: String,
    /// The task's group.
    pub group: String,
    /// What the task is.
    pub spec: TaskSpec,
    /// What the glue keeps for the task: the body, the hooks, the metadata.
    pub payload: T,
    /// Its statistics.
    pub state: TaskState,
    /// When the task was registered, local time.
    pub registered_at: NaiveDateTime,
    /// When the task was handed to the executor, `None` until then.
    pub scheduled_at: Option<NaiveDateTime>,
    /// True once startup found the task disabled.
    pub disabled: bool,
    /// True when startup could not schedule the task.
    pub error: bool,
    /// What went wrong when `error` is set.
    pub error_message: String,
    /// False once a shutdown begins: the task takes no more scheduled runs.
    pub accepting_submissions: bool,
    /// True when the glue holds something to call (`call()` was used).
    pub callable: bool,
    /// Runs in progress.
    pub running: usize,
}

impl<T> TaskRecord<T> {
    /// A new record, created at the local time `now`.
    pub fn new(name: &str, group: &str, spec: TaskSpec, payload: T, now: NaiveDateTime) -> Self {
        Self {
            name: name.to_string(),
            group: group.to_string(),
            spec,
            payload,
            state: TaskState {
                created: now,
                last_run: None,
                next_run: None,
                total_runs: 0,
                total_failures: 0,
                total_success: 0,
                last_execution_ms: 0,
                never_run: true,
            },
            registered_at: now,
            scheduled_at: None,
            disabled: false,
            error: false,
            error_message: String::new(),
            accepting_submissions: true,
            callable: false,
            running: 0,
        }
    }

    /// Works out the first run again if a DSL call asked for it (`every`, a delay above zero), as
    /// BoxLang does by calling `setFirstRunTime` from those methods.
    pub fn sync_first_run(&mut self, now: NaiveDateTime) {
        if std::mem::take(&mut self.spec.first_run_pending) {
            self.state.next_run = None;
            self.state.next_run = Some(self.spec.next_run(now, None, self.state.last_execution_ms));
        }
    }

    /// Moves the reported next run forward, as after a skipped tick or a finished run.
    fn advance_next_run(&mut self, now: NaiveDateTime) {
        self.state.next_run = Some(self.spec.next_run(now, self.state.next_run, self.state.last_execution_ms));
    }

    /// Decides whether a tick runs. `due` is the local time the tick was due, `None` for a manual
    /// run. A forced run skips every check, including the cron gate, so it does not move the cron
    /// window. `user_when` runs the script's `when` predicate and is only called when the task has one.
    pub fn begin_run(&mut self, now: DateTime<Utc>, due: Option<NaiveDateTime>, force: bool, user_when: &mut dyn FnMut() -> bool) -> RunStart {
        let start = self.check_run(now, due, force, user_when);
        if matches!(start, RunStart::Run { .. }) {
            self.commit_run();
        }
        start
    }

    /// The decision of [`TaskRecord::begin_run`] without its effect on the counters: a clustered task
    /// is checked, then claims the occurrence, and only commits when it won the claim.
    pub fn check_run(&mut self, now: DateTime<Utc>, due: Option<NaiveDateTime>, force: bool, user_when: &mut dyn FnMut() -> bool) -> RunStart {
        if !force && !self.accepting_submissions {
            return RunStart::Skip(SkipReason::NotAccepting);
        }
        let local_now = self.spec.timezone.to_local(now);
        if !force && self.spec.disabled {
            // A disabled task is paused, not delayed: its cron fires are not replayed when it is enabled again.
            self.spec.reset_cron_checkpoint(now);
            self.advance_next_run(local_now);
            return RunStart::Skip(SkipReason::Disabled);
        }
        let mut constraint_time = due.unwrap_or(local_now);
        let mut fire_time = None;
        if !force {
            let when = match self.spec.when {
                WhenGate::None => None,
                WhenGate::User => Some(user_when()),
                WhenGate::Cron => match self.spec.cron_due(now) {
                    Some(window) => {
                        constraint_time = window.last;
                        fire_time = Some(window.last);
                        Some(true)
                    }
                    None => Some(false),
                },
            };
            if self.spec.is_constrained(constraint_time, when) {
                self.advance_next_run(local_now);
                return RunStart::Skip(SkipReason::Constrained);
            }
        }
        RunStart::Run { fire_time }
    }

    /// Counts a run that [`TaskRecord::check_run`] allowed as started.
    pub fn commit_run(&mut self) {
        self.state.never_run = false;
        self.running += 1;
    }

    /// Records the end of a run that [`TaskRecord::begin_run`] allowed: the counters, the time it took and the next run.
    pub fn finish_run(&mut self, outcome: RunOutcome, now: DateTime<Utc>, duration_ms: i64) {
        let local_now = self.spec.timezone.to_local(now);
        match outcome {
            RunOutcome::Success | RunOutcome::Abort => self.state.total_success += 1,
            RunOutcome::Failure => self.state.total_failures += 1,
        }
        self.state.last_run = Some(local_now);
        self.state.last_execution_ms = duration_ms;
        self.state.total_runs += 1;
        self.running = self.running.saturating_sub(1);
        self.advance_next_run(local_now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::time::{TimeUnit, ZoneId};
    use chrono::NaiveDate;

    fn at(h: u32, m: u32, s: u32) -> DateTime<Utc> {
        NaiveDate::from_ymd_opt(2026, 12, 9).unwrap().and_hms_opt(h, m, s).unwrap().and_utc()
    }

    fn record(spec: impl FnOnce(&mut TaskSpec)) -> TaskRecord<()> {
        let mut spec_value = TaskSpec::new("t", "", ZoneId::utc());
        spec(&mut spec_value);
        TaskRecord::new("t", "", spec_value, (), at(9, 0, 0).naive_utc())
    }

    #[test]
    fn a_run_updates_the_counters_and_the_next_run() {
        let mut r = record(|s| s.every(5, TimeUnit::Minutes).unwrap());
        r.sync_first_run(at(9, 0, 0).naive_utc());
        assert_eq!(r.state.next_run, Some(at(9, 0, 0).naive_utc()));
        assert_eq!(r.begin_run(at(9, 0, 0), None, false, &mut || true), RunStart::Run { fire_time: None });
        assert!(!r.state.never_run);
        r.finish_run(RunOutcome::Success, at(9, 0, 1), 1200);
        assert_eq!((r.state.total_runs, r.state.total_success, r.state.last_execution_ms), (1, 1, 1200));
        assert_eq!(r.state.last_run, Some(at(9, 0, 1).naive_utc()));
        // BoxLang adds the period to the time the run finished, not to the planned time
        assert_eq!(r.state.next_run, Some(at(9, 5, 1).naive_utc()));
        r.begin_run(at(9, 5, 0), None, false, &mut || true);
        r.finish_run(RunOutcome::Failure, at(9, 5, 1), 5);
        r.begin_run(at(9, 10, 0), None, false, &mut || true);
        r.finish_run(RunOutcome::Abort, at(9, 10, 1), 5);
        assert_eq!((r.state.total_runs, r.state.total_success, r.state.total_failures), (3, 2, 1));
    }

    #[test]
    fn a_tick_is_skipped_when_disabled_constrained_or_gated() {
        let mut r = record(|s| s.every(1, TimeUnit::Minutes).unwrap());
        r.spec.disable();
        assert_eq!(r.begin_run(at(9, 0, 0), None, false, &mut || true), RunStart::Skip(SkipReason::Disabled));
        // a manual run ignores it
        assert!(matches!(r.begin_run(at(9, 0, 0), None, true, &mut || true), RunStart::Run { .. }));
        r.spec.enable();
        r.spec.weekends = true; // 2026-12-09 is a Wednesday
        assert_eq!(r.begin_run(at(9, 0, 0), None, false, &mut || true), RunStart::Skip(SkipReason::Constrained));
        r.spec.weekends = false;
        r.spec.when_user();
        assert_eq!(r.begin_run(at(9, 0, 0), None, false, &mut || false), RunStart::Skip(SkipReason::Constrained));
        assert!(matches!(r.begin_run(at(9, 0, 0), None, false, &mut || true), RunStart::Run { .. }));
        r.accepting_submissions = false;
        assert_eq!(r.begin_run(at(9, 0, 0), None, false, &mut || true), RunStart::Skip(SkipReason::NotAccepting));
    }

    #[test]
    fn the_cron_gate_decides_and_gives_the_fire_time() {
        let mut r = record(|s| s.cron("*/5 * * * *", at(9, 7, 30)).unwrap());
        // 09:08 poll: nothing was due since 09:07:30
        assert_eq!(r.begin_run(at(9, 8, 30), None, false, &mut || unreachable!()), RunStart::Skip(SkipReason::Constrained));
        // 09:10:20 poll: the 09:10 fire is due
        assert_eq!(r.begin_run(at(9, 10, 20), None, false, &mut || unreachable!()), RunStart::Run { fire_time: Some(at(9, 10, 0).naive_utc()) });
        // a user when() replaces the cron gate
        let mut replaced = record(|s| s.cron("0 0 1 1 *", at(9, 7, 30)).unwrap());
        replaced.spec.when_user();
        assert!(matches!(replaced.begin_run(at(9, 8, 30), None, false, &mut || true), RunStart::Run { fire_time: None }));
    }
}
