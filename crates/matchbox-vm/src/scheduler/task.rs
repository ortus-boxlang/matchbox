//! The task engine: what a `ScheduledTask` is as plain data, and the rules the DSL applies to it.
//!
//! BoxLang's task is a bag of fields that its DSL methods fill. Nothing here reads the clock or runs
//! anything: the methods take the time they need, and callbacks, the task body, metadata and
//! stats values stay in the VM glue. See `docs/design/scheduler-parity.md`, section S3.

use super::calendar::{days_in_month, parse_local_date_time, at_time, first_business_day, last_business_day, max_days_in_month, plus_months, seconds_between, with_day_of_month, with_day_of_week, with_minute};
use super::cron::{CronExpression, FireWindow};
use super::time::{TimeUnit, ZoneId, validate_time};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Timelike, Utc};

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
    /// True for a task set with `everyYearOn`.
    pub annually: bool,
    /// The month and day of an annual task, `None` for others.
    pub annual_date: Option<(u32, u32)>,
    /// The day of the month a monthly task runs on, 0 for none. A day past the end of a month means its last day.
    pub day_of_month: u32,
    /// The day of the week of a weekly task, 1 Monday to 7 Sunday, 0 for none.
    pub day_of_week: u32,
    /// True for a task that runs Monday to Friday only.
    pub weekdays: bool,
    /// True for a task that runs Saturday and Sunday only.
    pub weekends: bool,
    /// True for a task on the first business day of the month.
    pub first_business_day: bool,
    /// True for a task on the last business day of the month.
    pub last_business_day: bool,
    /// The `HH:mm` a calendar task runs at, empty when the helper does not record it.
    pub task_time: String,
    /// The task does not run before this local date and time.
    pub start_on: Option<NaiveDateTime>,
    /// The task does not run after this local date and time.
    pub end_on: Option<NaiveDateTime>,
    /// The `HH:mm` a daily window opens at, empty for none.
    pub start_time: String,
    /// The `HH:mm` a daily window closes at, empty for none.
    pub end_time: String,
    /// What decides each tick: nothing, the user's `when` predicate, or the cron gate. `cron()` and
    /// `when()` replace each other, as in BoxLang.
    pub when: WhenGate,
    /// Set by `every` and by a `delay` above zero: the next run is to be worked out again from scratch
    /// ([`TaskRecord::sync_first_run`](super::record::TaskRecord::sync_first_run) clears it).
    pub first_run_pending: bool,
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
            annually: false,
            annual_date: None,
            day_of_month: 0,
            day_of_week: 0,
            weekdays: false,
            weekends: false,
            first_business_day: false,
            last_business_day: false,
            task_time: String::new(),
            when: WhenGate::None,
            first_run_pending: false,
            start_on: None,
            end_on: None,
            start_time: String::new(),
            end_time: String::new(),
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
        self.first_run_pending = true;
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
        if self.initial_delay > 0 {
            self.first_run_pending = true;
        }
    }

    /// Gates every tick on a predicate of the script (`when`). It replaces the cron gate.
    pub fn when_user(&mut self) {
        self.when = WhenGate::User;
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
        self.when = WhenGate::Cron;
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

    /// Sets the first run `next_run` and a period of `multiplier` of `unit`, in seconds. The first run
    /// replaces a delay set before, as BoxLang's calendar helpers do.
    fn start_at(&mut self, now: NaiveDateTime, next_run: NaiveDateTime, unit: TimeUnit, multiplier: i64) {
        self.delay(seconds_between(now, next_run), TimeUnit::Seconds, true);
        self.period = unit.convert(multiplier, TimeUnit::Seconds);
        self.time_unit = TimeUnit::Seconds;
    }

    /// Runs every hour at `minutes` past. `now` is the local time of the task.
    ///
    /// # Errors
    ///
    /// Fails with Java's message when `minutes` is not 0 to 59.
    pub fn every_hour_at(&mut self, minutes: i64, now: NaiveDateTime) -> Result<(), String> {
        let mut next_run = with_minute(now, minutes)?.with_second(0).unwrap_or(now);
        if now > next_run {
            next_run += Duration::hours(1);
        }
        self.start_at(now, next_run, TimeUnit::Hours, 1);
        Ok(())
    }

    /// Runs every day at midnight.
    ///
    /// # Errors
    ///
    /// The errors of [`TaskSpec::every_day_at`].
    pub fn every_day(&mut self, now: NaiveDateTime) -> Result<(), String> {
        self.every_day_at("00:00", now)
    }

    /// Runs every day at `time` (`HH:mm`). Unlike the monthly helpers it does not record the time.
    ///
    /// # Errors
    ///
    /// Fails with BoxLang's message for a time that is not `HH:mm`.
    pub fn every_day_at(&mut self, time: &str, now: NaiveDateTime) -> Result<(), String> {
        let time = validate_time(time)?;
        let mut next_run = at_time(now, &time);
        if now > next_run {
            next_run += Duration::days(1);
        }
        self.start_at(now, next_run, TimeUnit::Days, 1);
        Ok(())
    }

    /// Runs every week on Sunday at midnight.
    ///
    /// # Errors
    ///
    /// The errors of [`TaskSpec::every_week_on`].
    pub fn every_week(&mut self, now: NaiveDateTime) -> Result<(), String> {
        self.every_week_on(7, "00:00", now)
    }

    /// Runs every week on `day_of_week` (1 Monday to 7 Sunday) at `time`. The first run is that day of
    /// the current week, or the next week when it has passed.
    ///
    /// # Errors
    ///
    /// Fails for a time that is not `HH:mm`, or a day that is not 1 to 7.
    pub fn every_week_on(&mut self, day_of_week: i64, time: &str, now: NaiveDateTime) -> Result<(), String> {
        let time = validate_time(time)?;
        let mut next_run = at_time(with_day_of_week(now, day_of_week)?, &time);
        if now > next_run {
            next_run += Duration::weeks(1);
        }
        self.start_at(now, next_run, TimeUnit::Days, 7);
        self.day_of_week = day_of_week as u32;
        Ok(())
    }

    /// Runs every month on the 1st at midnight.
    ///
    /// # Errors
    ///
    /// The errors of [`TaskSpec::every_month_on`].
    pub fn every_month(&mut self, now: NaiveDateTime) -> Result<(), String> {
        self.every_month_on(1, "00:00", now)
    }

    /// Runs every month on `day` at `time`. A day a month does not have runs on its last day.
    ///
    /// # Errors
    ///
    /// Fails for a time that is not `HH:mm`, a day outside 1 to 31, and a day the current month does
    /// not have (`Invalid date 'NOVEMBER 31'`), as BoxLang does.
    pub fn every_month_on(&mut self, day: i64, time: &str, now: NaiveDateTime) -> Result<(), String> {
        let time = validate_time(time)?;
        let mut next_run = at_time(with_day_of_month(now, day)?, &time);
        if now > next_run {
            next_run = plus_months(next_run, 1);
        }
        self.start_at(now, next_run, TimeUnit::Days, 1);
        self.day_of_month = day as u32;
        self.task_time = time;
        Ok(())
    }

    /// Runs on the first business day of every month at `time`.
    ///
    /// # Errors
    ///
    /// Fails for a time that is not `HH:mm`.
    pub fn on_first_business_day_of_the_month(&mut self, time: &str, now: NaiveDateTime) -> Result<(), String> {
        let time = validate_time(time)?;
        let mut next_run = first_business_day(&time, false, now);
        if now > next_run {
            next_run = first_business_day(&time, true, now);
        }
        self.start_at(now, next_run, TimeUnit::Days, 1);
        self.first_business_day = true;
        self.task_time = time;
        Ok(())
    }

    /// Runs on the last business day of every month at `time`.
    ///
    /// # Errors
    ///
    /// Fails for a time that is not `HH:mm`.
    pub fn on_last_business_day_of_the_month(&mut self, time: &str, now: NaiveDateTime) -> Result<(), String> {
        let time = validate_time(time)?;
        let mut next_run = last_business_day(&time, false, now);
        if now > next_run {
            next_run = last_business_day(&time, true, now);
        }
        self.start_at(now, next_run, TimeUnit::Days, 1);
        self.last_business_day = true;
        self.task_time = time;
        Ok(())
    }

    /// Runs every year on `month` and `day` at `time`, ticking daily and letting the date constraint
    /// pick the day. Feb 29 is valid and runs in leap years only.
    ///
    /// # Errors
    ///
    /// Fails for a time that is not `HH:mm`, a month outside 1 to 12 and a day the month cannot have.
    pub fn every_year_on(&mut self, month: i64, day: i64, time: &str, now: NaiveDateTime) -> Result<(), String> {
        let time = validate_time(time)?;
        if !(1..=12).contains(&month) {
            return Err(format!("Invalid month [{month}] for everyYearOn(). The month must be between 1 and 12"));
        }
        let longest = max_days_in_month(month as u32);
        if day < 1 || day > i64::from(longest) {
            return Err(format!("Invalid day [{day}] for month [{month}] in everyYearOn(). That month has at most {longest} days"));
        }
        let (hour, minute) = (time[..2].parse::<u32>().unwrap_or(0), time[3..].parse::<u32>().unwrap_or(0));
        // The first run is the next year the date exists in at that time: a leap day can be eight years away.
        let next_run = (now.year()..=now.year() + 8)
            .filter_map(|year| NaiveDate::from_ymd_opt(year, month as u32, day as u32))
            .filter_map(|date| date.and_hms_opt(hour, minute, 0))
            .find(|candidate| *candidate >= now)
            .ok_or_else(|| format!("No run found for everyYearOn( {month}, {day} )"))?;
        self.start_at(now, next_run, TimeUnit::Days, 1);
        self.annually = true;
        self.annual_date = Some((month as u32, day as u32));
        self.task_time = time;
        Ok(())
    }

    /// Runs on Saturdays and Sundays at `time`.
    ///
    /// # Errors
    ///
    /// Fails for a time that is not `HH:mm`.
    pub fn on_weekends(&mut self, time: &str, now: NaiveDateTime) -> Result<(), String> {
        self.every_day_at(time, now)?;
        self.weekends = true;
        self.weekdays = false;
        Ok(())
    }

    /// Runs Monday to Friday at `time`.
    ///
    /// # Errors
    ///
    /// Fails for a time that is not `HH:mm`.
    pub fn on_weekdays(&mut self, time: &str, now: NaiveDateTime) -> Result<(), String> {
        self.every_day_at(time, now)?;
        self.weekdays = true;
        self.weekends = false;
        Ok(())
    }

    /// Does not run before `date` (`yyyy-MM-dd`) at `time` (`HH:mm`).
    ///
    /// # Errors
    ///
    /// Fails with Java's message when the text is not a date and time.
    pub fn start_on(&mut self, date: &str, time: &str) -> Result<(), String> {
        self.start_on = Some(parse_local_date_time(&format!("{date}T{time}"))?);
        Ok(())
    }

    /// Does not run after `date` at `time`.
    ///
    /// # Errors
    ///
    /// Fails with Java's message when the text is not a date and time.
    pub fn end_on(&mut self, date: &str, time: &str) -> Result<(), String> {
        self.end_on = Some(parse_local_date_time(&format!("{date}T{time}"))?);
        Ok(())
    }

    /// Opens a daily window at `time`.
    ///
    /// # Errors
    ///
    /// Fails when `time` is not `HH:mm`, or the window would end before it starts.
    pub fn start_on_time(&mut self, time: &str) -> Result<(), String> {
        let time = validate_time(time)?;
        validate_window(&time, &self.end_time)?;
        self.start_time = time;
        Ok(())
    }

    /// Closes a daily window at `time`.
    ///
    /// # Errors
    ///
    /// Fails when `time` is not `HH:mm`, or the window would end before it starts.
    pub fn end_on_time(&mut self, time: &str) -> Result<(), String> {
        let time = validate_time(time)?;
        validate_window(&self.start_time, &time)?;
        self.end_time = time;
        Ok(())
    }

    /// Runs only between `start` and `end` (`HH:mm`) each day.
    ///
    /// # Errors
    ///
    /// The errors of [`TaskSpec::start_on_time`] and [`TaskSpec::end_on_time`].
    pub fn between(&mut self, start: &str, end: &str) -> Result<(), String> {
        self.start_on_time(start)?;
        self.end_on_time(end)
    }

    /// True when this tick must be skipped: the `when` predicate said no (`when`, `None` when there is
    /// none), or `at`, the local time of the tick, breaks a constraint of the task. A calendar
    /// constraint is judged against `at`.
    pub fn is_constrained(&self, at: NaiveDateTime, when: Option<bool>) -> bool {
        if when == Some(false) {
            return true;
        }
        let weekday = at.weekday().number_from_monday();
        if self.day_of_month > 0 && at.day() != self.day_of_month.min(days_in_month(at.date())) {
            return true;
        }
        if let Some((month, day)) = self.annual_date
            && (at.month() != month || at.day() != day)
        {
            return true;
        }
        if self.day_of_week > 0 && weekday != self.day_of_week {
            return true;
        }
        if self.first_business_day && at.day() != first_business_day("00:00", false, at).day() {
            return true;
        }
        if self.last_business_day && at.day() != last_business_day("00:00", false, at).day() {
            return true;
        }
        if (self.weekdays && weekday > 5) || (self.weekends && weekday <= 5) {
            return true;
        }
        if self.start_on.is_some_and(|start| at < start) || self.end_on.is_some_and(|end| at > end) {
            return true;
        }
        if !self.start_time.is_empty() || !self.end_time.is_empty() {
            let day = at.date();
            let open = parse_local_date_time(&format!("{day}T{}", if self.start_time.is_empty() { "00:00:00" } else { &self.start_time }));
            let close = parse_local_date_time(&format!("{day}T{}", if self.end_time.is_empty() { "23:59:59" } else { &self.end_time }));
            if let (Ok(open), Ok(close)) = (open, close)
                && (at < open || at > close)
            {
                return true;
            }
        }
        false
    }

    /// What `start()` hands the executor, at the local time `now`: the first delay and one of the
    /// three kinds of repetition, in the smaller of the delay unit and the period unit. A task with
    /// `withNoOverlaps` and no spaced delay waits one period between runs, and an interval task with
    /// a daily window and no delay starts at the next period boundary counted from the window start
    /// (cut to whole units of the period, like BoxLang: a 40 minute wait on an hourly task is 0).
    pub fn plan(&mut self, now: NaiveDateTime) -> Plan {
        if self.no_overlaps && self.spaced_delay == 0 {
            self.spaced_delay = self.period;
        }
        if self.period > 0 && self.initial_delay == 0 && !self.start_time.is_empty() {
            self.align_delay_to_start_time(now);
        }
        let delay_unit = self.initial_delay_unit.unwrap_or(self.time_unit);
        let unit = if delay_unit.nanos() <= self.time_unit.nanos() { delay_unit } else { self.time_unit };
        let delay = delay_unit.convert(self.initial_delay, unit);
        let (period, spaced) = (self.time_unit.convert(self.period, unit), self.time_unit.convert(self.spaced_delay, unit));
        let kind = if self.spaced_delay > 0 {
            PlanKind::FixedDelay { spaced }
        } else if self.period > 0 {
            PlanKind::FixedRate { period }
        } else {
            PlanKind::Once
        };
        Plan { delay, unit, kind }
    }

    /// Sets the first delay so the first run lands on the next period boundary counted from the window start.
    fn align_delay_to_start_time(&mut self, now: NaiveDateTime) {
        let mut anchor = at_time(now, &self.start_time).with_nanosecond(0).unwrap_or(now);
        let period_seconds = self.time_unit.convert(self.period, TimeUnit::Seconds);
        if period_seconds <= 0 {
            return;
        }
        let elapsed = seconds_between(anchor, now);
        if elapsed > 0 {
            anchor += Duration::seconds((elapsed / period_seconds + 1) * period_seconds);
        }
        let nanos = (anchor - now).num_nanoseconds().unwrap_or(0);
        self.initial_delay = i64::try_from(i128::from(nanos) / self.time_unit.nanos()).unwrap_or(0);
        self.initial_delay_unit = Some(self.time_unit);
    }

    /// The next run as the stats report it, the way BoxLang records it right after a DSL call: `None`
    /// for `initial_next_run` for the first time, or the previous value afterwards. `last_execution_ms` is how long
    /// the last run took, which makes an overlapping task due at once when it ran longer than its period.
    ///
    /// The glue calls this where BoxLang does: after `every`, after a `delay` above zero, and after each run.
    pub fn next_run(&self, now: NaiveDateTime, initial_next_run: Option<NaiveDateTime>, last_execution_ms: i64) -> NaiveDateTime {
        let mut next = now;
        if self.first_business_day {
            next = first_business_day(&self.task_time, true, now);
        } else if self.last_business_day {
            next = last_business_day(&self.task_time, true, now);
        } else if !self.start_time.is_empty() || !self.end_time.is_empty() {
            next = self.window_next_run(now);
        }
        if self.initial_delay > 0 && initial_next_run.is_none() {
            next = date_time_add(next, self.initial_delay, self.initial_delay_unit.unwrap_or(self.time_unit));
        } else if initial_next_run.is_some() {
            let mut amount = if self.spaced_delay != 0 { self.spaced_delay } else { self.period };
            if self.spaced_delay == 0 && last_execution_ms / 1000 > self.period {
                amount = 0;
            }
            next = date_time_add(next, amount, self.time_unit);
        }
        next
    }

    /// Where the next run falls with a daily window: the window start when it has not opened, the
    /// next day's start when it closed, otherwise now.
    fn window_next_run(&self, now: NaiveDateTime) -> NaiveDateTime {
        let opens = if self.start_time.is_empty() { at_time(now, "00:00") } else { at_time(now, &self.start_time) };
        let closes = if self.end_time.is_empty() {
            at_time(now, "23:59").with_second(59).unwrap_or(now)
        } else {
            at_time(now, &self.end_time)
        };
        if now < opens {
            opens
        } else if now > closes {
            opens + Duration::days(1)
        } else {
            now
        }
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

/// What gates a tick, besides the constraints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenGate {
    /// Nothing.
    None,
    /// The script's `when` predicate.
    User,
    /// The task's cron expression.
    Cron,
}

/// What the executor is asked to do for a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    /// How long to wait before the first run, in `unit`.
    pub delay: i64,
    /// The unit of every number in the plan.
    pub unit: TimeUnit,
    /// How the task repeats.
    pub kind: PlanKind,
}

/// How a planned task repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanKind {
    /// Runs once.
    Once,
    /// Runs every `period` from the start of the previous run.
    FixedRate {
        /// The time between starts.
        period: i64,
    },
    /// Runs `spaced` after the end of the previous run.
    FixedDelay {
        /// The time between an end and the next start.
        spaced: i64,
    },
}

/// `target` plus `amount` of `unit`, as BoxLang's `dateTimeAdd`: milliseconds are added as whole seconds.
/// A sum past the last date a [`NaiveDateTime`] holds is that last date, so a task that runs once (its
/// period is `bx:schedule`'s "once": half of `i64::MAX` milliseconds) has a next run and no panic.
fn date_time_add(target: NaiveDateTime, amount: i64, unit: TimeUnit) -> NaiveDateTime {
    let delta = match unit {
        TimeUnit::Days => Duration::try_days(amount),
        TimeUnit::Hours => Duration::try_hours(amount),
        TimeUnit::Minutes => Duration::try_minutes(amount),
        TimeUnit::Milliseconds => Duration::try_seconds(amount / 1000),
        TimeUnit::Microseconds => Some(Duration::nanoseconds(amount.saturating_mul(1000))),
        TimeUnit::Nanoseconds => Some(Duration::nanoseconds(amount)),
        TimeUnit::Seconds => Duration::try_seconds(amount),
    };
    delta.and_then(|d| target.checked_add_signed(d)).unwrap_or(NaiveDateTime::MAX)
}

/// Fails when a daily window ends before it starts (both `HH:mm`, either may be empty).
fn validate_window(start: &str, end: &str) -> Result<(), String> {
    if !start.is_empty() && !end.is_empty() && end < start {
        return Err(format!("The start time [{start}] must be before the end time [{end}]. Overnight windows are not supported; use two tasks or cron()"));
    }
    Ok(())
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

    /// A period past the last date (`bx:schedule`'s "once") saturates instead of panicking.
    #[test]
    fn a_huge_period_does_not_overflow() {
        let from = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap().and_hms_opt(9, 0, 0).unwrap();
        for unit in [TimeUnit::Days, TimeUnit::Hours, TimeUnit::Minutes, TimeUnit::Seconds, TimeUnit::Milliseconds, TimeUnit::Microseconds, TimeUnit::Nanoseconds] {
            let later = date_time_add(from, i64::MAX / 2, unit);
            assert!(later > from, "{unit:?}");
        }
        assert_eq!(date_time_add(from, i64::MAX / 2, TimeUnit::Days), NaiveDateTime::MAX);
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

    /// Builds the task the fixture row `label` describes, with the calendar helper BoxLang's generator called.
    fn build(label: &str, now: NaiveDateTime) -> Result<TaskSpec, String> {
        let mut t = task();
        match label {
            "hourAt15" => t.every_hour_at(15, now)?,
            "hourAt0" => t.every_hour_at(0, now)?,
            "day" => t.every_day(now)?,
            "dayAt0330" => t.every_day_at("03:30", now)?,
            "dayAt23" => t.every_day_at("23", now)?,
            "week" => t.every_week(now)?,
            "weekOn1" => t.every_week_on(1, "08:00", now)?,
            "weekOn3" => t.every_week_on(3, "00:00", now)?,
            "month" => t.every_month(now)?,
            "monthOn15" => t.every_month_on(15, "09:15", now)?,
            "monthOn28" => t.every_month_on(28, "00:00", now)?,
            "lastBusiness" => t.on_last_business_day_of_the_month("17:00", now)?,
            "lastBusinessMidnight" => t.on_last_business_day_of_the_month("00:00", now)?,
            "year" => t.every_year_on(1, 1, "00:00", now)?,
            "yearOnXmas" => t.every_year_on(12, 25, "00:00", now)?,
            "yearOnLeap" => t.every_year_on(2, 29, "12:00", now)?,
            "weekdays" => t.on_weekdays("08:00", now)?,
            "weekends" => t.on_weekends("00:00", now)?,
            "mondays" | "tuesdays" | "wednesdays" | "thursdays" | "fridays" | "saturdays" | "sundays" => {
                let day = ["mondays", "tuesdays", "wednesdays", "thursdays", "fridays", "saturdays", "sundays"].iter().position(|d| *d == label).unwrap();
                // the generator gave onTuesdays no time
                t.every_week_on(day as i64 + 1, if label == "tuesdays" { "00:00" } else { "07:00" }, now)?
            }
            other => panic!("unknown fixture row {other}"),
        }
        Ok(t)
    }

    /// Replays the rows BoxLang's own calendar helpers wrote (`gen_calendar_fixture.bxs`): every field the helper sets, and
    /// the first-run delay, which depends on the clock, so it must fall between the delays computed from the two clock
    /// readings around the call.
    #[test]
    fn calendar_helpers_match_boxlang() {
        let fixture = include_str!("../../../../tests/scheduler_oracle/calendar_fixture.txt");
        let parse_time = |text: &str| NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f").unwrap();
        let mut rows = 0;
        for line in fixture.lines() {
            let c: Vec<&str> = line.split(" | ").collect();
            assert_eq!(c.len(), 16, "{line}");
            let (before, after) = (parse_time(c[14]), parse_time(c[15]));
            let (low, high) = (build(c[0], before).unwrap(), build(c[0], after).unwrap());
            let t = low.clone();
            let flag = |text: &str| text == "true";
            assert_eq!((t.period.to_string(), t.time_unit.to_string()), (c[1].to_string(), c[2].to_string()), "{}", c[0]);
            assert_eq!(format!("[{}]", t.task_time), c[3], "{} task time", c[0]);
            assert_eq!((t.day_of_week.to_string(), t.day_of_month.to_string()), (c[4].to_string(), c[5].to_string()), "{} days", c[0]);
            assert_eq!((t.weekdays, t.weekends, t.first_business_day, t.last_business_day, t.annually), (flag(c[6]), flag(c[7]), flag(c[8]), flag(c[9]), flag(c[10])), "{} flags", c[0]);
            let annual = t.annual_date.map_or("none".to_string(), |(m, d)| format!("--{m:02}-{d:02}"));
            assert_eq!(annual, c[11], "{} annual date", c[0]);
            assert_eq!(c[13], "SECONDS");
            assert_eq!(t.initial_delay_unit, Some(TimeUnit::Seconds));
            let delay: i64 = c[12].parse().unwrap();
            let (a, b) = (low.initial_delay, high.initial_delay);
            assert!((a.min(b) - 1..=a.max(b) + 1).contains(&delay), "{} delay {delay} not in [{a}, {b}]", c[0]);
            rows += 1;
        }
        assert!(rows >= 20, "the fixture was read: {rows} rows");
    }

    #[test]
    fn calendar_helper_values_and_errors() {
        let now = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap().and_hms_opt(10, 0, 0).unwrap();
        let mut t = task();
        t.every_day_at("09:00", now).unwrap();
        // 09:00 passed today: tomorrow, 23 h away
        assert_eq!((t.initial_delay, t.period), (23 * 3600, 86_400));
        assert_eq!(t.every_day_at("9:00", now).unwrap_err(), "Invalid time representation (9:00). Time is represented in 24 hour minute format => HH:mm");
        // Nov has no 31st: BoxLang fails while the date is in November
        let november = NaiveDate::from_ymd_opt(2026, 11, 10).unwrap().and_hms_opt(0, 0, 0).unwrap();
        assert_eq!(task().every_month_on(31, "00:00", november).unwrap_err(), "Invalid date 'NOVEMBER 31'");
        assert_eq!(task().every_week_on(8, "00:00", now).unwrap_err(), "Invalid value for DayOfWeek (valid values 1 - 7): 8");
        assert_eq!(task().every_year_on(13, 1, "00:00", now).unwrap_err(), "Invalid month [13] for everyYearOn(). The month must be between 1 and 12");
        assert_eq!(task().every_year_on(2, 30, "00:00", now).unwrap_err(), "Invalid day [30] for month [2] in everyYearOn(). That month has at most 29 days");
        // a leap day waits for a leap year: 2026-12-09 to 2028-02-29 12:00
        let mut leap = task();
        leap.every_year_on(2, 29, "12:00", now).unwrap();
        let target = NaiveDate::from_ymd_opt(2028, 2, 29).unwrap().and_hms_opt(12, 0, 0).unwrap();
        assert_eq!(leap.initial_delay, (target - now).num_seconds());
        // first business day of Jan 2027 (a Friday) from 2026-12-09 is Jan 1: the month starts on a weekday
        let mut first = task();
        first.on_first_business_day_of_the_month("08:00", now).unwrap();
        assert_eq!(first.initial_delay, (NaiveDate::from_ymd_opt(2027, 1, 1).unwrap().and_hms_opt(8, 0, 0).unwrap() - now).num_seconds());
        assert!(first.first_business_day);
    }

    /// Builds the task the constraint fixture names, set as the generator set it.
    fn constrained(name: &str) -> TaskSpec {
        let mut t = task();
        match name {
            "dom15" => t.day_of_month = 15,
            "dom31" => t.day_of_month = 31,
            "dow3" => t.day_of_week = 3,
            "dow7" => t.day_of_week = 7,
            "weekdays" => t.weekdays = true,
            "weekends" => t.weekends = true,
            "xmas" => t.annual_date = Some((12, 25)),
            "leap" => t.annual_date = Some((2, 29)),
            "lastBusiness" => t.last_business_day = true,
            "startOn" => t.start_on("2026-06-01", "08:00").unwrap(),
            "endOn" => t.end_on("2026-06-30", "17:30").unwrap(),
            "endOnDate" => t.end_on("2026-06-30", "00:00").unwrap(),
            "between" => t.between("08:00", "17:00").unwrap(),
            "startTime" => t.start_on_time("09:30").unwrap(),
            "endTime" => t.end_on_time("12:00").unwrap(),
            "combo" => {
                t.weekdays = true;
                t.between("09:00", "17:00").unwrap();
                t.start_on("2026-01-01", "00:00").unwrap();
                t.end_on("2026-12-31", "23:59").unwrap();
            }
            other => panic!("unknown fixture task {other}"),
        }
        t
    }

    /// Every answer BoxLang's `isConstrained( at )` gave (`gen_constraint_fixture.bxs`).
    #[test]
    fn constraints_match_boxlang() {
        let fixture = include_str!("../../../../tests/scheduler_oracle/constraint_fixture.txt");
        let mut checked = 0;
        for line in fixture.lines() {
            let c: Vec<&str> = line.split(" | ").collect();
            let at = parse_local_date_time(c[1]).unwrap();
            assert_eq!(constrained(c[0]).is_constrained(at, None), c[2] == "true", "{} at {}", c[0], c[1]);
            checked += 1;
        }
        assert!(checked > 500, "the fixture was read: {checked}");
    }

    #[test]
    fn windows_and_the_when_gate() {
        assert_eq!(
            task().between("17:00", "08:00").unwrap_err(),
            "The start time [17:00] must be before the end time [08:00]. Overnight windows are not supported; use two tasks or cron()"
        );
        let mut t = task();
        t.start_on_time("10:00").unwrap();
        assert!(t.end_on_time("09:00").unwrap_err().starts_with("The start time [10:00] must be before"));
        let now = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap().and_hms_opt(12, 0, 0).unwrap();
        assert!(!task().is_constrained(now, Some(true)));
        assert!(task().is_constrained(now, Some(false)));
        assert_eq!(task().start_on("2026-02-30", "00:00").unwrap_err(), "Text '2026-02-30T00:00' could not be parsed: Invalid date 'FEBRUARY 30'");
    }

    fn local(h: u32, m: u32, sec: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, 9).unwrap().and_hms_opt(h, m, sec).unwrap()
    }

    #[test]
    fn plans() {
        let mut once = task();
        assert_eq!(once.plan(local(10, 0, 0)), Plan { delay: 0, unit: TimeUnit::Milliseconds, kind: PlanKind::Once });
        let mut rate = task();
        rate.every(5, TimeUnit::Minutes).unwrap();
        assert_eq!(rate.plan(local(10, 0, 0)), Plan { delay: 0, unit: TimeUnit::Minutes, kind: PlanKind::FixedRate { period: 5 } });
        // a delay in a smaller unit than the period sets the unit of the plan
        let mut mixed = task();
        mixed.every(2, TimeUnit::Hours).unwrap();
        mixed.delay(30, TimeUnit::Seconds, false);
        assert_eq!(mixed.plan(local(10, 0, 0)), Plan { delay: 30, unit: TimeUnit::Seconds, kind: PlanKind::FixedRate { period: 7200 } });
        let mut spaced = task();
        spaced.spaced_delay(30, TimeUnit::Seconds);
        assert_eq!(spaced.plan(local(10, 0, 0)).kind, PlanKind::FixedDelay { spaced: 30 });
        // no overlaps turns the period into a spaced delay
        let mut sequential = task();
        sequential.every(10, TimeUnit::Seconds).unwrap();
        sequential.with_no_overlaps();
        assert_eq!(sequential.plan(local(10, 0, 0)).kind, PlanKind::FixedDelay { spaced: 10 });
        // a cron task polls every minute and waits in milliseconds
        let mut cron = task();
        cron.cron("*/5 * * * *", local(9, 7, 30).and_utc()).unwrap();
        assert_eq!(cron.plan(local(9, 7, 30)), Plan { delay: 150_000, unit: TimeUnit::Milliseconds, kind: PlanKind::FixedRate { period: 60_000 } });
    }

    #[test]
    fn a_window_aligns_the_first_run_to_a_period_boundary() {
        // every 30 minutes from 08:00: at 10:20 the next boundary is 10:30, ten minutes away
        let mut t = task();
        t.every(30, TimeUnit::Minutes).unwrap();
        t.between("08:00", "17:00").unwrap();
        let plan = t.plan(local(10, 20, 0));
        assert_eq!((plan.delay, plan.unit), (10, TimeUnit::Minutes));
        // before the window opens the anchor is still ahead: the delay runs to it
        let mut early = task();
        early.every(30, TimeUnit::Minutes).unwrap();
        early.between("08:00", "17:00").unwrap();
        assert_eq!(early.plan(local(7, 0, 0)).delay, 60);
        // BoxLang cuts the wait to whole units of the period: 40 minutes on an hourly task is 0
        let mut hourly = task();
        hourly.every(1, TimeUnit::Hours).unwrap();
        hourly.between("08:00", "17:00").unwrap();
        assert_eq!(hourly.plan(local(10, 20, 0)).delay, 0);
    }

    #[test]
    fn next_runs() {
        let now = local(10, 0, 0);
        let mut t = task();
        t.every(5, TimeUnit::Minutes).unwrap();
        // first time: no delay, so now
        assert_eq!(t.next_run(now, None, 0), now);
        // after a run: one period later; a run longer than the period is due at once
        assert_eq!(t.next_run(now, Some(now), 0), local(10, 5, 0));
        assert_eq!(t.next_run(now, Some(now), 600_000), now);
        t.delay(90, TimeUnit::Seconds, false);
        assert_eq!(t.next_run(now, None, 0), local(10, 1, 30));
        // milliseconds are added as whole seconds
        let mut ms = task();
        ms.delay(2_500, TimeUnit::Milliseconds, false);
        assert_eq!(ms.next_run(now, None, 0), local(10, 0, 2));
        // a window: before it opens, after it closes, inside it
        let mut window = task();
        window.between("08:00", "17:00").unwrap();
        assert_eq!(window.next_run(local(7, 0, 0), None, 0), local(8, 0, 0));
        assert_eq!(window.next_run(local(18, 0, 0), None, 0), local(8, 0, 0) + Duration::days(1));
        assert_eq!(window.next_run(now, None, 0), now);
    }

    /// The messages of oracle case 02 that the engine owns. The two `Error invoking method everyDayAt() ... Due to:`
    /// wrappers are added by the script glue for the methods BoxLang declares with a checked exception; the engine
    /// gives the message inside. `empty name` is the scheduler's.
    #[test]
    fn oracle_case_02_messages() {
        let expected = include_str!("../../../../tests/scheduler_oracle/expected/02_validation_errors.out");
        let wednesday = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap().and_hms_opt(10, 0, 0).unwrap();
        let result = |label: &str| -> Option<Result<(), String>> {
            let mut t = task();
            Some(match label {
                "every 0" => t.every_text(0.0, "seconds"),
                "every negative" => t.every_text(-5.0, "seconds"),
                "bad unit" => t.every_text(5.0, "fortnights"),
                "bad time" => t.every_day_at("25:00", wednesday),
                "bad time format" => t.every_day_at("noon", wednesday),
                "between bad" => t.between("25:00", "26:00"),
                "month day 0" => t.every_month_on(0, "00:00", wednesday),
                "month day 32" => t.every_month_on(32, "00:00", wednesday),
                "week day 8" => t.every_week_on(8, "00:00", wednesday),
                "year feb 30" => t.every_year_on(2, 30, "00:00", wednesday),
                "year feb 29" => t.every_year_on(2, 29, "00:00", wednesday),
                _ => return None,
            })
        };
        let mut checked = 0;
        for line in expected.lines() {
            let (label, outcome) = line.split_once(" = ").unwrap();
            let Some(got) = result(label) else { continue };
            let want = match outcome.split_once(": ") {
                _ if outcome == "accepted" => Ok(()),
                Some((_, message)) => Err(message.rsplit("Due to: ").next().unwrap().to_string()),
                None => panic!("{line}"),
            };
            assert_eq!(got, want, "{label}");
            checked += 1;
        }
        assert_eq!(checked, 11);
    }
}
