//! Date arithmetic of the calendar helpers (`everyDayAt`, `everyMonthOn`, business days, ...), a
//! port of what BoxLang's `ScheduledTask` and `DateTimeHelper` do, error messages included.
//!
//! All times are local date times without a zone: the caller converts. Like Java, setting the
//! hour, minute or second keeps the fraction of a second.

use chrono::{Datelike, Duration, Months, NaiveDate, NaiveDateTime, Timelike, Weekday};

/// The days of each month in a leap year, which Java's `Month.maxLength()` reports.
const MAX_DAYS: [u32; 12] = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
/// Upper case month names, as Java prints them in `Invalid date 'APRIL 31'`.
const MONTH_NAMES: [&str; 12] = [
    "JANUARY", "FEBRUARY", "MARCH", "APRIL", "MAY", "JUNE", "JULY", "AUGUST", "SEPTEMBER", "OCTOBER", "NOVEMBER", "DECEMBER",
];

/// The most days month `month` (1 to 12) can have, February counting 29.
pub fn max_days_in_month(month: u32) -> u32 {
    MAX_DAYS[(month - 1) as usize]
}

/// The real number of days of `date`'s month.
pub fn days_in_month(date: NaiveDate) -> u32 {
    let (y, m) = if date.month() == 12 { (date.year() + 1, 1) } else { (date.year(), date.month() + 1) };
    NaiveDate::from_ymd_opt(y, m, 1).and_then(|d| d.pred_opt()).map_or(31, |d| d.day())
}

/// The whole seconds from `from` to `to`, rounded down like Java's `Duration.between( a, b ).getSeconds()`.
///
/// # Examples
///
/// ```
/// use matchbox_vm::scheduler::calendar::seconds_between;
/// use chrono::NaiveDate;
/// let a = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap().and_hms_opt(0, 0, 0).unwrap();
/// let b = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap().and_hms_opt(1, 0, 0).unwrap();
/// assert_eq!(seconds_between(a, b), 3600);
/// assert_eq!(seconds_between(b, a), -3600);
/// ```
pub fn seconds_between(from: NaiveDateTime, to: NaiveDateTime) -> i64 {
    let nanos = (to - from).num_nanoseconds().map_or_else(|| i128::from((to - from).num_seconds()) * 1_000_000_000, i128::from);
    nanos.div_euclid(1_000_000_000) as i64
}

/// `dt` with the time of day `HH:mm` and second 0, keeping the fraction of a second.
///
/// # Panics
///
/// Never, for a time already checked by `validate_time`.
pub fn at_time(dt: NaiveDateTime, time: &str) -> NaiveDateTime {
    let (h, m) = time.split_once(':').unwrap_or((time, "0"));
    dt.with_hour(h.parse().unwrap_or(0)).and_then(|d| d.with_minute(m.parse().unwrap_or(0))).and_then(|d| d.with_second(0)).unwrap_or(dt)
}

/// `dt` moved to ISO day of week `day` (1 Monday to 7 Sunday) of the same week, like `with( DAY_OF_WEEK, day )`.
///
/// # Errors
///
/// Fails with Java's message when `day` is not 1 to 7.
pub fn with_day_of_week(dt: NaiveDateTime, day: i64) -> Result<NaiveDateTime, String> {
    if !(1..=7).contains(&day) {
        return Err(format!("Invalid value for DayOfWeek (valid values 1 - 7): {day}"));
    }
    Ok(dt + Duration::days(day - i64::from(dt.weekday().number_from_monday())))
}

/// `dt` moved to day `day` of its month, like `with( DAY_OF_MONTH, day )`.
///
/// # Errors
///
/// Fails with Java's messages: a day outside 1 to 31, and a day the month does not have
/// (`Invalid date 'APRIL 31'`, `Invalid date 'February 29' as '2026' is not a leap year`).
pub fn with_day_of_month(dt: NaiveDateTime, day: i64) -> Result<NaiveDateTime, String> {
    if !(1..=31).contains(&day) {
        return Err(format!("Invalid value for DayOfMonth (valid values 1 - 28/31): {day}"));
    }
    dt.with_day(day as u32).ok_or_else(|| {
        let month = dt.month();
        if month == 2 && day == 29 {
            format!("Invalid date 'February 29' as '{}' is not a leap year", dt.year())
        } else {
            format!("Invalid date '{} {day}'", MONTH_NAMES[(month - 1) as usize])
        }
    })
}

/// `dt` with its minute set, like `withMinute( minute )`.
///
/// # Errors
///
/// Fails with Java's message when `minute` is not 0 to 59.
pub fn with_minute(dt: NaiveDateTime, minute: i64) -> Result<NaiveDateTime, String> {
    if !(0..=59).contains(&minute) {
        return Err(format!("Invalid value for MinuteOfHour (valid values 0 - 59): {minute}"));
    }
    Ok(dt.with_minute(minute as u32).unwrap_or(dt))
}

/// `dt` plus `months`, the day clamped to the end of a shorter month like Java's `plusMonths`.
pub fn plus_months(dt: NaiveDateTime, months: u32) -> NaiveDateTime {
    dt.checked_add_months(Months::new(months)).unwrap_or(dt)
}

/// The first business day (Monday to Friday) of the month of `now`, or of the next month, at `time`.
pub fn first_business_day(time: &str, add_month: bool, now: NaiveDateTime) -> NaiveDateTime {
    let base = if add_month { plus_months(now, 1) } else { now };
    let first = base.with_day(1).unwrap_or(base);
    let shift = match first.weekday() {
        Weekday::Sat => 2,
        Weekday::Sun => 1,
        _ => 0,
    };
    at_time(first + Duration::days(shift), time)
}

/// The last business day (Monday to Friday) of the month of `now`, or of the next month, at `time`.
pub fn last_business_day(time: &str, add_month: bool, now: NaiveDateTime) -> NaiveDateTime {
    let base = if add_month { plus_months(now, 1) } else { now };
    let last = base.with_day(days_in_month(base.date())).unwrap_or(base);
    let back = match last.weekday() {
        Weekday::Sun => 2,
        Weekday::Sat => 1,
        _ => 0,
    };
    at_time(last - Duration::days(back), time)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, mo, d).unwrap().and_hms_opt(h, mi, 0).unwrap()
    }

    #[test]
    fn java_errors() {
        let now = at(2026, 11, 10, 9, 0);
        assert_eq!(with_day_of_month(now, 31).unwrap_err(), "Invalid date 'NOVEMBER 31'");
        assert_eq!(with_day_of_month(at(2026, 2, 3, 0, 0), 29).unwrap_err(), "Invalid date 'February 29' as '2026' is not a leap year");
        assert_eq!(with_day_of_month(now, 32).unwrap_err(), "Invalid value for DayOfMonth (valid values 1 - 28/31): 32");
        assert_eq!(with_day_of_week(now, 8).unwrap_err(), "Invalid value for DayOfWeek (valid values 1 - 7): 8");
        assert_eq!(with_minute(now, 61).unwrap_err(), "Invalid value for MinuteOfHour (valid values 0 - 59): 61");
    }

    #[test]
    fn week_and_month_moves() {
        // 2026-12-09 is a Wednesday: Monday is the 7th, Sunday the 13th
        let wed = at(2026, 12, 9, 12, 0);
        assert_eq!(with_day_of_week(wed, 1).unwrap(), at(2026, 12, 7, 12, 0));
        assert_eq!(with_day_of_week(wed, 7).unwrap(), at(2026, 12, 13, 12, 0));
        assert_eq!(plus_months(at(2026, 1, 31, 0, 0), 1), at(2026, 2, 28, 0, 0));
        assert_eq!(seconds_between(wed, at(2026, 12, 9, 12, 0) + Duration::milliseconds(1500)), 1);
        assert_eq!(seconds_between(wed + Duration::milliseconds(1500), wed), -2);
    }

    #[test]
    fn business_days() {
        // Dec 2026 starts on a Tuesday and ends on a Thursday
        assert_eq!(first_business_day("08:30", false, at(2026, 12, 15, 0, 0)), at(2026, 12, 1, 8, 30));
        assert_eq!(last_business_day("17:00", false, at(2026, 12, 15, 0, 0)), at(2026, 12, 31, 17, 0));
        // Aug 2026 starts on a Saturday: the first business day is Monday the 3rd; ends on a Monday
        assert_eq!(first_business_day("00:00", false, at(2026, 8, 15, 0, 0)), at(2026, 8, 3, 0, 0));
        // Feb 2026 starts on a Sunday: Monday the 2nd; ends Saturday the 28th: Friday the 27th
        assert_eq!(first_business_day("00:00", false, at(2026, 2, 15, 0, 0)), at(2026, 2, 2, 0, 0));
        assert_eq!(last_business_day("00:00", false, at(2026, 2, 15, 0, 0)), at(2026, 2, 27, 0, 0));
        // next month
        assert_eq!(first_business_day("00:00", true, at(2026, 7, 20, 0, 0)), at(2026, 8, 3, 0, 0));
    }
}
