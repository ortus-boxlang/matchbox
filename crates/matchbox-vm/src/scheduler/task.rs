//! The task engine: what a `ScheduledTask` is as plain data, and the rules the DSL applies to it.
//!
//! BoxLang's task is a bag of fields that its DSL methods fill. Nothing here reads the clock or runs
//! anything: the methods take the time they need, and callbacks, the task body, metadata and
//! stats values stay in the VM glue. See `docs/design/scheduler-parity.md`, section S3.

use super::cron::{CronExpression, FireWindow};
use super::time::{TimeUnit, ZoneId};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};

/// A cron task polls once a second when its expression has a seconds field.
const SECONDS_POLL: i64 = 1;
/// And once a minute (60 seconds) otherwise.
const MINUTES_POLL: i64 = 60;

/// The cron part of a task: BoxLang polls on a fixed period and asks the expression whether a fire
/// time fell in the window since the last poll, so a late poll still fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronGate {
    /// The parsed expression.
    pub expression: CronExpression,
    /// How many seconds apart the polls are.
    pub poll_seconds: i64,
    /// When the gate was last evaluated. Fire times after it are due. `None` until the task starts.
    pub checkpoint: Option<DateTime<Utc>>,
}

/// Everything a task's DSL sets, as data. The defaults are BoxLang's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSpec {
    /// The task's name.
    pub name: String,
    /// The group the task belongs to, empty for none.
    pub group: String,
    /// The method called on a task object, `run` unless set.
    pub method: String,
    /// How long to wait before the first run, in `initial_delay_unit`.
    pub initial_delay: i64,
    /// The unit of `initial_delay`, `None` until a delay is set.
    pub initial_delay_unit: Option<TimeUnit>,
    /// The time between runs, in `time_unit`. 0 runs the task once.
    pub period: i64,
    /// The time from the end of a run to the start of the next, in `time_unit`. 0 means a fixed rate.
    pub spaced_delay: i64,
    /// The unit of `period` and `spaced_delay`.
    pub time_unit: TimeUnit,
    /// The cron gate, for a task scheduled with `cron()`.
    pub cron: Option<CronGate>,
    /// True when the task is disabled: it stays scheduled but does not run.
    pub disabled: bool,
    /// Whether the task takes part in cluster coordination, `None` until `onOneServer` or `setCluster`.
    pub cluster: Option<bool>,
    /// The overlap policy text, `None` unless set.
    pub overlap: Option<String>,
    /// True when a run must not start while the previous one is still running.
    pub no_overlaps: bool,
    /// The time zone the task judges its times in.
    pub timezone: ZoneId,
}

impl TaskSpec {
    /// A task with BoxLang's defaults.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::scheduler::task::TaskSpec;
    /// use matchbox_vm::scheduler::time::{TimeUnit, ZoneId};
    /// let mut task = TaskSpec::new("report", "", ZoneId::utc());
    /// task.every(5, TimeUnit::Minutes).unwrap();
    /// assert_eq!((task.period, task.time_unit), (5, TimeUnit::Minutes));
    /// ```
    pub fn new(name: &str, group: &str, timezone: ZoneId) -> Self {
        Self {
            name: name.to_string(),
            group: group.to_string(),
            method: "run".to_string(),
            initial_delay: 0,
            initial_delay_unit: None,
            period: 0,
            spaced_delay: 0,
            time_unit: TimeUnit::Milliseconds,
            cron: None,
            disabled: false,
            cluster: None,
            overlap: None,
            no_overlaps: false,
            timezone,
        }
    }

    /// Runs the task every `period` of `unit`.
    ///
    /// # Errors
    ///
    /// Fails with BoxLang's message when the period is not greater than zero.
    pub fn every(&mut self, period: i64, unit: TimeUnit) -> Result<(), String> {
        if period <= 0 {
            return Err(format!("every() needs a period greater than zero, but was given [{period}]"));
        }
        self.period = period;
        self.time_unit = unit;
        Ok(())
    }

    /// `every` with the period as a number and the unit as text. A fraction is cut off, so `0.5`
    /// fails as a period of 0.
    ///
    /// # Errors
    ///
    /// Fails for an unknown unit or a period that is not greater than zero.
    pub fn every_text(&mut self, period: f64, unit: &str) -> Result<(), String> {
        self.every(period as i64, TimeUnit::parse(unit)?)
    }

    /// Runs the task every second.
    pub fn every_second(&mut self) -> Result<(), String> {
        self.every(1, TimeUnit::Seconds)
    }

    /// Runs the task every minute.
    pub fn every_minute(&mut self) -> Result<(), String> {
        self.every(1, TimeUnit::Minutes)
    }

    /// Runs the task every hour.
    pub fn every_hour(&mut self) -> Result<(), String> {
        self.every(1, TimeUnit::Hours)
    }

    /// Sets the unit of the period without changing it (`inSeconds`, `inDays`, ...).
    pub fn in_unit(&mut self, unit: TimeUnit) {
        self.time_unit = unit;
    }

    /// Waits `delay` of `unit` before the first run. The delay is kept when one is already set,
    /// unless `overwrites`: `delay()` of a user does not replace what `everyDayAt` computed.
    pub fn delay(&mut self, delay: i64, unit: TimeUnit, overwrites: bool) {
        if overwrites || self.initial_delay == 0 {
            self.initial_delay = delay;
            self.initial_delay_unit = Some(unit);
        }
    }

    /// `delay` with the unit as text.
    ///
    /// # Errors
    ///
    /// Fails for an unknown unit.
    pub fn delay_text(&mut self, delay: i64, unit: &str) -> Result<(), String> {
        self.delay(delay, TimeUnit::parse(unit)?, false);
        Ok(())
    }

    /// Waits `spaced` of `unit` between the end of a run and the start of the next, which also
    /// sets the unit of the period.
    pub fn spaced_delay(&mut self, spaced: i64, unit: TimeUnit) {
        self.spaced_delay = spaced;
        self.time_unit = unit;
    }

    /// Does not start a run while the previous one runs.
    pub fn with_no_overlaps(&mut self) {
        self.no_overlaps = true;
    }

    /// Schedules the task with a cron expression, which BoxLang runs as a poll every second (a
    /// seconds field) or minute whose gate asks the expression. The first poll waits until the
    /// next fire time, in milliseconds, unless a delay is set already.
    ///
    /// # Errors
    ///
    /// Fails with the parse error of the expression.
    pub fn cron(&mut self, expression: &str, now: DateTime<Utc>) -> Result<(), String> {
        let parsed = CronExpression::parse(expression)?;
        let poll_seconds = if parsed.is_seconds_level() { SECONDS_POLL } else { MINUTES_POLL };
        let local_now = self.timezone.to_local(now);
        let initial_ms = parsed.next_fire_time(local_now).map_or(0, |next| (next - local_now).num_milliseconds());
        self.delay(initial_ms, TimeUnit::Milliseconds, false);
        self.every(poll_seconds, TimeUnit::Seconds)?;
        self.cron = Some(CronGate { expression: parsed, poll_seconds, checkpoint: Some(now) });
        Ok(())
    }

    /// Starts a fresh cron window at `now`, so a pause or the time before the task started is never
    /// replayed as missed fire times. Does nothing for a task without a cron.
    pub fn reset_cron_checkpoint(&mut self, now: DateTime<Utc>) {
        if let Some(gate) = &mut self.cron {
            gate.checkpoint = Some(now);
        }
    }

    /// The cron gate of one poll: the fire times that fell between the last poll and `now`, or `None`
    /// when the task has no cron or nothing was due. The window ends at `now`, which becomes the new
    /// checkpoint. The last fire time of the window is the time the task's calendar constraints are
    /// judged against.
    pub fn cron_due(&mut self, now: DateTime<Utc>) -> Option<FireWindow> {
        let local_now = self.timezone.to_local(now);
        let zone = self.timezone.clone();
        let gate = self.cron.as_mut()?;
        let mut start = zone.to_local(gate.checkpoint.unwrap_or(now));
        gate.checkpoint = Some(now);
        // The wall clock moved backwards: look at the last poll period only.
        if start >= local_now {
            start = local_now - Duration::seconds(gate.poll_seconds);
        }
        gate.expression.fire_times_between(start, local_now)
    }

    /// Stops the task from running without unscheduling it.
    pub fn disable(&mut self) {
        self.disabled = true;
    }

    /// Lets a disabled task run again.
    pub fn enable(&mut self) {
        self.disabled = false;
    }

    /// Takes part in cluster coordination: one server runs each occurrence.
    pub fn on_one_server(&mut self) {
        self.cluster = Some(true);
    }

    /// Sets the time zone from its id.
    ///
    /// # Errors
    ///
    /// Fails with Java's message when the id is not a zone.
    pub fn set_timezone(&mut self, id: &str) -> Result<(), String> {
        self.timezone = ZoneId::parse(id)?;
        Ok(())
    }

    /// The local date and time of the task in its zone at `now`.
    pub fn local(&self, now: DateTime<Utc>) -> NaiveDateTime {
        self.timezone.to_local(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn task() -> TaskSpec {
        TaskSpec::new("t", "", ZoneId::utc())
    }

    fn at(h: u32, m: u32, s: u32) -> DateTime<Utc> {
        NaiveDate::from_ymd_opt(2026, 12, 7).unwrap().and_hms_opt(h, m, s).unwrap().and_utc()
    }

    /// The values oracle case 01 records from BoxLang for the plain frequency methods.
    #[test]
    fn plain_frequency_values_of_the_oracle() {
        let mut t = task();
        t.every_text(5.0, "minutes").unwrap();
        assert_eq!((t.period, t.time_unit.to_string()), (5, "MINUTES".to_string()));
        let mut t = task();
        t.every_second().unwrap();
        assert_eq!((t.period, t.time_unit), (1, TimeUnit::Seconds));
        let mut t = task();
        t.every_hour().unwrap();
        assert_eq!((t.period, t.time_unit), (1, TimeUnit::Hours));
        let mut t = task();
        t.delay_text(10, "seconds").unwrap();
        t.every_minute().unwrap();
        assert_eq!((t.initial_delay, t.initial_delay_unit, t.period, t.time_unit), (10, Some(TimeUnit::Seconds), 1, TimeUnit::Minutes));
        let mut t = task();
        t.spaced_delay(30, TimeUnit::Milliseconds);
        assert_eq!(t.spaced_delay, 30);
    }

    #[test]
    fn periods_are_checked_like_boxlang() {
        assert_eq!(task().every_text(0.0, "seconds").unwrap_err(), "every() needs a period greater than zero, but was given [0]");
        assert_eq!(task().every_text(-5.0, "seconds").unwrap_err(), "every() needs a period greater than zero, but was given [-5]");
        assert_eq!(task().every_text(0.9, "seconds").unwrap_err(), "every() needs a period greater than zero, but was given [0]");
        assert!(task().every_text(5.0, "fortnights").unwrap_err().starts_with("Invalid time unit [fortnights]"));
    }

    #[test]
    fn an_earlier_delay_is_kept_unless_overwritten() {
        let mut t = task();
        t.delay(5, TimeUnit::Seconds, false);
        t.delay(9, TimeUnit::Hours, false);
        assert_eq!((t.initial_delay, t.initial_delay_unit), (5, Some(TimeUnit::Seconds)));
        t.delay(9, TimeUnit::Hours, true);
        assert_eq!((t.initial_delay, t.initial_delay_unit), (9, Some(TimeUnit::Hours)));
    }

    #[test]
    fn cron_sets_a_poll_and_waits_for_the_first_fire_time() {
        let mut t = task();
        t.cron("*/5 * * * *", at(9, 7, 30)).unwrap();
        assert_eq!((t.period, t.time_unit), (60, TimeUnit::Seconds));
        // the next fire is 09:10:00, 150 s after 09:07:30
        assert_eq!((t.initial_delay, t.initial_delay_unit), (150_000, Some(TimeUnit::Milliseconds)));
        let mut seconds = task();
        seconds.cron("*/10 * * * * *", at(9, 7, 30)).unwrap();
        assert_eq!((seconds.period, seconds.time_unit), (1, TimeUnit::Seconds));
        assert!(task().cron("not a cron", at(9, 0, 0)).unwrap_err().starts_with("Invalid cron expression"));
    }

    #[test]
    fn a_late_poll_still_sees_the_fire_time_it_passed() {
        let mut t = task();
        t.cron("*/5 * * * *", at(9, 7, 30)).unwrap();
        // polled at 09:10:20: the 09:10:00 fire is inside the window since the checkpoint (09:07:30)
        let window = t.cron_due(at(9, 10, 20)).unwrap();
        assert_eq!(window.count, 1);
        assert_eq!(window.last, at(9, 10, 0).naive_utc());
        // the next poll has nothing: the checkpoint moved
        assert!(t.cron_due(at(9, 11, 20)).is_none());
        // a pause is not replayed
        t.reset_cron_checkpoint(at(9, 29, 0));
        assert!(t.cron_due(at(9, 29, 30)).is_none());
    }

    #[test]
    fn flags() {
        let mut t = task();
        assert!(!t.disabled && t.cluster.is_none() && !t.no_overlaps);
        t.disable();
        assert!(t.disabled);
        t.enable();
        t.on_one_server();
        t.with_no_overlaps();
        assert!(!t.disabled && t.cluster == Some(true) && t.no_overlaps);
        assert!(t.set_timezone("Foo").unwrap_err().contains("Foo"));
    }
}
