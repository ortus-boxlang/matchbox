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

/// Reads a date and time like Java's `LocalDateTime.parse`: `yyyy-MM-dd'T'HH:mm`, optionally with
/// `:ss` and a fraction, strictly (February 30 and hour 24 are errors).
///
/// # Errors
///
/// Fails with Java's messages: `Text '...' could not be parsed at index N`, `... could not be
/// parsed: Invalid value for MonthOfYear (valid values 1 - 12): 13`, `Invalid date 'FEBRUARY 30'` and
/// `... unparsed text found at index N`.
///
/// # Examples
///
/// ```
/// use matchbox_vm::scheduler::calendar::parse_local_date_time;
/// assert!(parse_local_date_time("2026-12-31T23:59").is_ok());
/// assert_eq!(parse_local_date_time("2026-12-31T9:05").unwrap_err(), "Text '2026-12-31T9:05' could not be parsed at index 11");
/// ```
pub fn parse_local_date_time(text: &str) -> Result<NaiveDateTime, String> {
    let bytes = text.as_bytes();
    let at_index = |i: usize| format!("Text '{text}' could not be parsed at index {i}");
    let mut pos = 0;
    // The year: four to ten digits.
    let year_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() && pos - year_start < 10 {
        pos += 1;
    }
    if pos - year_start < 4 {
        return Err(at_index(year_start));
    }
    let year: i32 = text[year_start..pos].parse().map_err(|_| at_index(year_start))?;
    // Reads a separator, then a two digit number.
    let mut field = |separator: u8, pos: &mut usize| -> Result<u32, String> {
        if bytes.get(*pos) != Some(&separator) {
            return Err(at_index(*pos));
        }
        let start = *pos + 1;
        match (bytes.get(start), bytes.get(start + 1)) {
            (Some(a), Some(b)) if a.is_ascii_digit() && b.is_ascii_digit() => {
                *pos = start + 2;
                Ok(u32::from(a - b'0') * 10 + u32::from(b - b'0'))
            }
            _ => Err(at_index(start)),
        }
    };
    let month = field(b'-', &mut pos)?;
    let day = field(b'-', &mut pos)?;
    let hour = field(b'T', &mut pos)?;
    let minute = field(b':', &mut pos)?;
    let mut second = 0;
    let mut nanos = 0u32;
    if bytes.get(pos) == Some(&b':') {
        second = field(b':', &mut pos)?;
        if bytes.get(pos) == Some(&b'.') {
            let start = pos + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() && end - start < 9 {
                end += 1;
            }
            if end == start {
                return Err(at_index(start));
            }
            nanos = format!("{:0<9}", &text[start..end]).parse().unwrap_or(0);
            pos = end;
        }
    }
    if pos < bytes.len() {
        return Err(format!("Text '{text}' could not be parsed, unparsed text found at index {pos}"));
    }
    let range = |name: &str, value: u32, low: u32, high: &str, max: u32| -> Result<(), String> {
        if value < low || value > max {
            return Err(format!("Text '{text}' could not be parsed: Invalid value for {name} (valid values {low} - {high}): {value}"));
        }
        Ok(())
    };
    range("MonthOfYear", month, 1, "12", 12)?;
    range("DayOfMonth", day, 1, "28/31", 31)?;
    range("HourOfDay", hour, 0, "23", 23)?;
    range("MinuteOfHour", minute, 0, "59", 59)?;
    range("SecondOfMinute", second, 0, "59", 59)?;
    let date = NaiveDate::from_ymd_opt(year, month, day).ok_or_else(|| {
        if month == 2 && day == 29 {
            format!("Text '{text}' could not be parsed: Invalid date 'February 29' as '{year}' is not a leap year")
        } else {
            format!("Text '{text}' could not be parsed: Invalid date '{} {day}'", MONTH_NAMES[(month - 1) as usize])
        }
    })?;
    date.and_hms_nano_opt(hour, minute, second, nanos).ok_or_else(|| at_index(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, mo, d).unwrap().and_hms_opt(h, mi, 0).unwrap()
    }

    #[test]
    fn parses_like_localdatetime() {
        assert_eq!(parse_local_date_time("2026-12-31T23:59:59").unwrap(), at(2026, 12, 31, 23, 59) + Duration::seconds(59));
        assert_eq!(parse_local_date_time("2026-12-31T00:00:00.5").unwrap().nanosecond(), 500_000_000);
        for (text, error) in [
            ("2026-12-31T9:05", "Text '2026-12-31T9:05' could not be parsed at index 11"),
            ("2026-13-01T00:00", "Text '2026-13-01T00:00' could not be parsed: Invalid value for MonthOfYear (valid values 1 - 12): 13"),
            ("2026-02-30T00:00", "Text '2026-02-30T00:00' could not be parsed: Invalid date 'FEBRUARY 30'"),
            ("2026-12-31T25:00", "Text '2026-12-31T25:00' could not be parsed: Invalid value for HourOfDay (valid values 0 - 23): 25"),
            ("12/31/2026T00:00", "Text '12/31/2026T00:00' could not be parsed at index 0"),
            ("tomorrowT00:00", "Text 'tomorrowT00:00' could not be parsed at index 0"),
            ("T00:00", "Text 'T00:00' could not be parsed at index 0"),
            ("2026-12-31T10:00T00:00", "Text '2026-12-31T10:00T00:00' could not be parsed, unparsed text found at index 16"),
        ] {
            assert_eq!(parse_local_date_time(text).unwrap_err(), error);
        }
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
