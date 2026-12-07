//! Cron expressions, a port of BoxLang's `CronExpression` so the accepted syntax, the fire times
//! and the error messages are the same.
//!
//! Supported: 5 fields (`minute hour day-of-month month day-of-week`), 6 fields with a leading
//! `second`, and 7 fields whose last (the year) is ignored. In a field: `*` and `?` for any,
//! `a-b` ranges, `a,b` lists, `a/s` and `*/s` and `a-b/s` steps, month and day names, and `L`
//! (last day of the month) in the day-of-month field. Day-of-week is `0` to `6` from Sunday, `7`
//! also means Sunday. When both day fields are restricted a date matches if either does.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike};
use std::collections::BTreeSet;

/// The longest the search for the next fire time looks ahead, in years.
const SEARCH_YEARS: i32 = 4;
/// The longest window [`CronExpression::fire_times_between`] looks at, in days. A longer span is cut to its last day.
const MAX_FIRE_WINDOW_DAYS: i64 = 1;

/// The month names and numbers.
const MONTH_NAMES: [(&str, u32); 12] = [
    ("JAN", 1), ("FEB", 2), ("MAR", 3), ("APR", 4), ("MAY", 5), ("JUN", 6),
    ("JUL", 7), ("AUG", 8), ("SEP", 9), ("OCT", 10), ("NOV", 11), ("DEC", 12),
];
/// The day names, Sunday is 0.
const DOW_NAMES: [(&str, u32); 7] = [("SUN", 0), ("MON", 1), ("TUE", 2), ("WED", 3), ("THU", 4), ("FRI", 5), ("SAT", 6)];

/// One field of an expression: the values it allows, or any value when `values` is `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Field {
    /// The allowed values, `None` for a wildcard.
    values: Option<BTreeSet<u32>>,
    /// True for the `L` specifier of the day-of-month field.
    last_day: bool,
}

impl Field {
    /// A field that allows any value.
    fn any() -> Self {
        Self { values: None, last_day: false }
    }

    /// True when `value` is allowed.
    fn matches(&self, value: u32) -> bool {
        self.values.as_ref().is_none_or(|v| v.contains(&value))
    }

    /// Parses one field, in the way BoxLang does, including its odd corners (a trailing empty list
    /// item is dropped, a lone `,` is a field that matches nothing).
    ///
    /// # Errors
    ///
    /// Fails with BoxLang's message for a value that is not a number or a name, is out of range, or
    /// is a malformed range or step.
    fn parse(field: &str, min: u32, max: u32, names: &[(&str, u32)]) -> Result<Self, String> {
        let upper = field.to_uppercase();
        if upper == "*" || upper == "?" {
            return Ok(Self::any());
        }
        if upper == "L" {
            return Ok(Self { values: None, last_day: true });
        }
        let mut result = BTreeSet::new();
        for part in java_split(&upper, ',') {
            if part.contains('/') {
                let step_parts = java_split(&part, '/');
                if step_parts.len() != 2 {
                    return Err(format!("Invalid step expression: {part}"));
                }
                let step = parse_int(&step_parts[1])?;
                if step <= 0 {
                    return Err(format!("Step value must be greater than zero in cron field: {part}"));
                }
                let base = &step_parts[0];
                let start;
                if base == "*" {
                    start = i64::from(min);
                } else if base.contains('-') {
                    let range = java_split(base, '-');
                    let first = resolve(&range[0], names)?;
                    let last = resolve(range.get(1).ok_or("Index 1 out of bounds for length 1")?, names)?;
                    validate_range(first, last, min, max, &part)?;
                    let mut i = first;
                    while i <= last {
                        result.insert(i as u32);
                        i += step;
                    }
                    continue;
                } else {
                    start = resolve(base, names)?;
                    validate_value(start, min, max, &part)?;
                }
                let mut i = start;
                while i <= i64::from(max) {
                    result.insert(i as u32);
                    i += step;
                }
            } else if part.contains('-') {
                let range = java_split(&part, '-');
                if range.len() != 2 {
                    return Err(format!("Invalid range expression: {part}"));
                }
                let first = resolve(&range[0], names)?;
                let last = resolve(&range[1], names)?;
                validate_range(first, last, min, max, &part)?;
                for i in first..=last {
                    result.insert(i as u32);
                }
            } else {
                let mut value = resolve(&part, names)?;
                if value == 7 && max == 6 {
                    value = 0;
                }
                validate_value(value, min, max, &part)?;
                result.insert(value as u32);
            }
        }
        Ok(Self { values: Some(result), last_day: false })
    }
}

/// Java's `String.split( regex )` for a single character: trailing empty strings are dropped, and
/// an empty input gives one empty string.
fn java_split(text: &str, separator: char) -> Vec<String> {
    let mut parts: Vec<String> = text.split(separator).map(String::from).collect();
    while parts.len() > 1 && parts.last().is_some_and(String::is_empty) {
        parts.pop();
    }
    if text.is_empty() {
        return vec![String::new()];
    }
    // `split` of text made only of separators gives nothing in Java, once the empties are dropped.
    if parts.len() == 1 && parts[0].is_empty() {
        return Vec::new();
    }
    parts
}

/// Java's `Integer.parseInt`: an optional sign and digits that fit in 32 bits.
fn parse_int(token: &str) -> Result<i64, String> {
    let digits = token.strip_prefix(['+', '-']).unwrap_or(token);
    let valid = !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit());
    match token.parse::<i32>() {
        Ok(n) if valid => Ok(i64::from(n)),
        _ => Err(format!("For input string: \"{token}\"")),
    }
}

/// A month or day name, or a number.
fn resolve(token: &str, names: &[(&str, u32)]) -> Result<i64, String> {
    let upper = token.to_uppercase();
    match names.iter().find(|(name, _)| *name == upper) {
        Some((_, value)) => Ok(i64::from(*value)),
        None => parse_int(token),
    }
}

/// Fails when `value` is outside `min..=max`.
fn validate_value(value: i64, min: u32, max: u32, context: &str) -> Result<(), String> {
    if value < i64::from(min) || value > i64::from(max) {
        return Err(format!("Value {value} is out of range [{min},{max}] in cron field: {context}"));
    }
    Ok(())
}

/// Fails when a range runs backwards or leaves `min..=max`.
fn validate_range(first: i64, last: i64, min: u32, max: u32, context: &str) -> Result<(), String> {
    if first > last {
        return Err(format!("Range start {first} is greater than end {last} in cron field: {context}"));
    }
    validate_value(first, min, max, context)?;
    validate_value(last, min, max, context)
}

/// A parsed cron expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpression {
    /// The expression as written.
    expression: String,
    /// True for 6 and 7 field expressions, whose first field is the second.
    has_seconds: bool,
    seconds: Field,
    minutes: Field,
    hours: Field,
    day_of_month: Field,
    months: Field,
    day_of_week: Field,
    /// True when the day-of-month field names days.
    dom_restricted: bool,
    /// True when the day-of-week field names days.
    dow_restricted: bool,
}

/// The fire times found in a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FireWindow {
    /// The earliest fire time in the window.
    pub first: NaiveDateTime,
    /// The latest fire time in the window.
    pub last: NaiveDateTime,
    /// How many fire times the window holds.
    pub count: usize,
}

impl CronExpression {
    /// Parses an expression.
    ///
    /// # Errors
    ///
    /// Fails with BoxLang's messages: an empty expression, a field count other than 5, 6 or 7, and
    /// a bad field, which is reported as `Invalid cron expression [expr]: <reason>`.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::scheduler::cron::CronExpression;
    /// let every_five = CronExpression::parse("*/5 * * * *").unwrap();
    /// assert!(every_five.is_seconds_level() == false);
    /// assert_eq!(CronExpression::parse("61 * * * *").unwrap_err(),
    ///     "Invalid cron expression [61 * * * *]: Value 61 is out of range [0,59] in cron field: 61");
    /// ```
    pub fn parse(expression: &str) -> Result<Self, String> {
        if expression.trim().is_empty() {
            return Err("Cron expression cannot be null or empty".to_string());
        }
        let parts: Vec<&str> = expression.split_whitespace().collect();
        let has_seconds = match parts.len() {
            5 => false,
            6 | 7 => true,
            n => return Err(format!("Invalid cron expression [{expression}]: expected 5, 6, or 7 fields, got {n}")),
        };
        let wrap = |reason: String| format!("Invalid cron expression [{expression}]: {reason}");
        let (seconds, rest) = if has_seconds {
            (Field::parse(parts[0], 0, 59, &[]).map_err(wrap)?, &parts[1..])
        } else {
            (Field::parse("0", 0, 59, &[]).map_err(wrap)?, &parts[..])
        };
        let minutes = Field::parse(rest[0], 0, 59, &[]).map_err(wrap)?;
        let hours = Field::parse(rest[1], 0, 23, &[]).map_err(wrap)?;
        let day_of_month = Field::parse(rest[2], 1, 31, &[]).map_err(wrap)?;
        let months = Field::parse(rest[3], 1, 12, &MONTH_NAMES).map_err(wrap)?;
        let day_of_week = Field::parse(rest[4], 0, 6, &DOW_NAMES).map_err(wrap)?;
        let dom_restricted = day_of_month.values.is_some() && !day_of_month.last_day;
        let dow_restricted = day_of_week.values.is_some();
        Ok(Self {
            expression: expression.to_string(),
            has_seconds,
            seconds,
            minutes,
            hours,
            day_of_month,
            months,
            day_of_week,
            dom_restricted,
            dow_restricted,
        })
    }

    /// The expression as written.
    pub fn expression(&self) -> &str {
        &self.expression
    }

    /// True for a 6 or 7 field expression, which can fire between whole minutes.
    pub fn is_seconds_level(&self) -> bool {
        self.has_seconds
    }

    /// True when the date part of `dt` is allowed, by the month, day-of-month and day-of-week fields.
    fn date_matches(&self, date: NaiveDate) -> bool {
        if !self.months.matches(date.month()) {
            return false;
        }
        let dom_match = if self.day_of_month.last_day {
            date.day() == last_day_of_month(date)
        } else {
            self.day_of_month.matches(date.day())
        };
        let dow_match = self.day_of_week.matches(date.weekday().num_days_from_sunday());
        if self.dom_restricted && self.dow_restricted {
            dom_match || dow_match
        } else if self.dom_restricted || self.day_of_month.last_day {
            dom_match
        } else if self.dow_restricted {
            dow_match
        } else {
            true
        }
    }

    /// True when `dt` matches. Seconds count for 6 and 7 field expressions; a 5 field expression
    /// matches only at second 0. Fractions of a second are ignored.
    pub fn matches(&self, dt: NaiveDateTime) -> bool {
        let second_ok = if self.has_seconds { self.seconds.matches(dt.second()) } else { dt.second() == 0 };
        second_ok && self.minutes.matches(dt.minute()) && self.hours.matches(dt.hour()) && self.date_matches(dt.date())
    }

    /// The first fire time strictly after `from`, or `None` when there is none within 4 years.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::scheduler::cron::CronExpression;
    /// use chrono::NaiveDate;
    /// let cron = CronExpression::parse("30 8 * * MON-FRI").unwrap();
    /// let friday_noon = NaiveDate::from_ymd_opt(2026, 12, 4).unwrap().and_hms_opt(12, 0, 0).unwrap();
    /// let monday = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap().and_hms_opt(8, 30, 0).unwrap();
    /// assert_eq!(cron.next_fire_time(friday_noon), Some(monday));
    /// ```
    pub fn next_fire_time(&self, from: NaiveDateTime) -> Option<NaiveDateTime> {
        let candidate = self.step_up(from);
        let limit = add_years(from, SEARCH_YEARS);
        self.first_match_from(candidate, limit)
    }

    /// The first whole second (or minute) after `from`, with the fraction cut off.
    fn step_up(&self, from: NaiveDateTime) -> NaiveDateTime {
        let whole = from.with_nanosecond(0).unwrap_or(from);
        if self.has_seconds {
            whole + Duration::seconds(1)
        } else {
            whole.with_second(0).unwrap_or(whole) + Duration::minutes(1)
        }
    }

    /// The first matching time at or after `candidate` and before `limit`, jumping over whole
    /// months, days, hours and minutes that cannot match. The result is the one a step by step
    /// search finds.
    fn first_match_from(&self, mut candidate: NaiveDateTime, limit: NaiveDateTime) -> Option<NaiveDateTime> {
        while candidate < limit {
            if !self.date_matches(candidate.date()) {
                candidate = candidate.date().succ_opt()?.and_hms_opt(0, 0, 0)?;
            } else if !self.hours.matches(candidate.hour()) {
                candidate = candidate.with_minute(0)?.with_second(0)? + Duration::hours(1);
            } else if !self.minutes.matches(candidate.minute()) {
                candidate = candidate.with_second(0)? + Duration::minutes(1);
            } else if self.matches(candidate) {
                return Some(candidate);
            } else {
                candidate += if self.has_seconds { Duration::seconds(1) } else { Duration::minutes(1) };
            }
        }
        None
    }

    /// The fire times in the window `(after, until]`, so a late evaluation still sees a fire time it
    /// has passed. A window longer than a day is cut to the last day before `until`.
    pub fn fire_times_between(&self, after: NaiveDateTime, until: NaiveDateTime) -> Option<FireWindow> {
        let mut start = after;
        if until - start > Duration::days(MAX_FIRE_WINDOW_DAYS) {
            start = until - Duration::days(MAX_FIRE_WINDOW_DAYS);
        }
        let mut candidate = if self.has_seconds {
            start.with_nanosecond(0).unwrap_or(start) + Duration::seconds(1)
        } else {
            start.with_nanosecond(0).and_then(|d| d.with_second(0)).unwrap_or(start) + Duration::minutes(1)
        };
        let (mut first, mut last, mut count) = (None, None, 0);
        while candidate <= until {
            match self.first_match_from(candidate, until + Duration::nanoseconds(1)) {
                Some(hit) => {
                    first.get_or_insert(hit);
                    last = Some(hit);
                    count += 1;
                    candidate = hit + if self.has_seconds { Duration::seconds(1) } else { Duration::minutes(1) };
                }
                None => break,
            }
        }
        Some(FireWindow { first: first?, last: last?, count })
    }
}

/// The last day number of the month of `date`.
fn last_day_of_month(date: NaiveDate) -> u32 {
    let (y, m) = if date.month() == 12 { (date.year() + 1, 1) } else { (date.year(), date.month() + 1) };
    NaiveDate::from_ymd_opt(y, m, 1).and_then(|d| d.pred_opt()).map_or(31, |d| d.day())
}

/// `dt` plus whole years, Feb 29 becoming Feb 28 in a common year, as Java's `plusYears`.
fn add_years(dt: NaiveDateTime, years: i32) -> NaiveDateTime {
    let date = dt.date();
    let year = date.year() + years;
    let day = date.day().min(NaiveDate::from_ymd_opt(year, date.month(), 1).map_or(28, |d| last_day_of_month(d)));
    NaiveDate::from_ymd_opt(year, date.month(), day).map_or(dt, |d| d.and_time(dt.time()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, mo, d).unwrap().and_hms_opt(h, mi, s).unwrap()
    }

    #[test]
    fn field_count_and_blank() {
        assert_eq!(CronExpression::parse("  ").unwrap_err(), "Cron expression cannot be null or empty");
        assert_eq!(
            CronExpression::parse("* * *").unwrap_err(),
            "Invalid cron expression [* * *]: expected 5, 6, or 7 fields, got 3"
        );
        assert!(CronExpression::parse("0 0 12 * * ? 2030").is_ok());
        assert!(CronExpression::parse("0 0 12 * * ?").unwrap().is_seconds_level());
    }

    #[test]
    fn java_split_drops_trailing_empties() {
        assert_eq!(java_split("1,2,,", ','), ["1", "2"]);
        assert_eq!(java_split("1,,2", ','), ["1", "", "2"]);
        assert!(java_split(",", ',').is_empty());
        assert_eq!(java_split("", ','), [""]);
    }

    #[test]
    fn errors_match_boxlang_wording() {
        let err = |e: &str| CronExpression::parse(e).unwrap_err();
        assert_eq!(err("*/0 * * * *"), "Invalid cron expression [*/0 * * * *]: Step value must be greater than zero in cron field: */0");
        assert_eq!(err("5-1 * * * *"), "Invalid cron expression [5-1 * * * *]: Range start 5 is greater than end 1 in cron field: 5-1");
        assert_eq!(err("a * * * *"), "Invalid cron expression [a * * * *]: For input string: \"A\"");
        assert_eq!(err("1-2-3 * * * *"), "Invalid cron expression [1-2-3 * * * *]: Invalid range expression: 1-2-3");
        assert_eq!(err("* * * * 8"), "Invalid cron expression [* * * * 8]: Value 8 is out of range [0,6] in cron field: 8");
    }

    #[test]
    fn next_fire_times() {
        let c = |e: &str| CronExpression::parse(e).unwrap();
        assert_eq!(c("*/15 * * * *").next_fire_time(at(2026, 12, 7, 9, 7, 30)), Some(at(2026, 12, 7, 9, 15, 0)));
        assert_eq!(c("0 0 1 1 *").next_fire_time(at(2026, 12, 7, 9, 0, 0)), Some(at(2027, 1, 1, 0, 0, 0)));
        assert_eq!(c("*/20 * * * * *").next_fire_time(at(2026, 12, 7, 9, 0, 40)), Some(at(2026, 12, 7, 9, 1, 0)));
        assert_eq!(c("0 0 L * *").next_fire_time(at(2026, 2, 10, 0, 0, 0)), Some(at(2026, 2, 28, 0, 0, 0)));
        // Feb 30 never exists
        assert_eq!(c("0 0 30 2 *").next_fire_time(at(2026, 1, 1, 0, 0, 0)), None);
        // day of month and day of week both restricted: either matches
        assert_eq!(c("0 0 13 * FRI").next_fire_time(at(2026, 12, 8, 0, 0, 0)), Some(at(2026, 12, 11, 0, 0, 0)));
        // 7 is Sunday
        assert_eq!(c("0 0 * * 7").next_fire_time(at(2026, 12, 7, 0, 0, 0)), Some(at(2026, 12, 13, 0, 0, 0)));
    }

    #[test]
    fn fire_window() {
        let c = CronExpression::parse("*/5 * * * *").unwrap();
        let w = c.fire_times_between(at(2026, 12, 7, 9, 0, 0), at(2026, 12, 7, 9, 22, 0)).unwrap();
        assert_eq!((w.first, w.last, w.count), (at(2026, 12, 7, 9, 5, 0), at(2026, 12, 7, 9, 20, 0), 4));
        assert!(c.fire_times_between(at(2026, 12, 7, 9, 1, 0), at(2026, 12, 7, 9, 4, 0)).is_none());
    }

    /// A Java `LocalDateTime.toString()`: seconds only when not zero.
    fn java_text(dt: NaiveDateTime) -> String {
        if dt.second() == 0 { dt.format("%Y-%m-%dT%H:%M").to_string() } else { dt.format("%Y-%m-%dT%H:%M:%S").to_string() }
    }

    /// Reads a Java `LocalDateTime.toString()`.
    fn from_java_text(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S").or_else(|_| NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M")).unwrap()
    }

    /// Every line of the fixture BoxLang's own `CronExpression` wrote (`gen_cron_fixture.bxs`): the
    /// next fire time of each expression after each start time, or the error it fails with.
    #[test]
    fn matches_boxlangs_cron_expression() {
        let fixture = include_str!("../../../../tests/scheduler_oracle/cron_fixture.txt");
        let mut checked = 0;
        for line in fixture.lines() {
            let mut cells = line.splitn(3, " | ");
            let (expression, from, expected) = (cells.next().unwrap(), cells.next().unwrap(), cells.next().unwrap());
            if from == "error" {
                assert_eq!(CronExpression::parse(expression).unwrap_err(), expected, "error for [{expression}]");
            } else {
                let cron = CronExpression::parse(expression).unwrap_or_else(|e| panic!("[{expression}] should parse: {e}"));
                let next = cron.next_fire_time(from_java_text(from)).map_or("none".to_string(), java_text);
                assert_eq!(next, expected, "[{expression}] after {from}");
            }
            checked += 1;
        }
        assert!(checked > 150, "the fixture was read: {checked} lines");
    }
}
