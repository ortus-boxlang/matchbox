//! The time core: units, `HH:mm` times of day, time zones and the clock.

use chrono::{DateTime, Duration, FixedOffset, NaiveDateTime, Offset, TimeZone, Utc};
use std::fmt;

/// A unit of time, with the names of Java's `TimeUnit` because scripts print them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimeUnit {
    /// 24 hours.
    Days,
    /// 60 minutes.
    Hours,
    /// 60 seconds.
    Minutes,
    /// One second.
    Seconds,
    /// A thousandth of a second.
    Milliseconds,
    /// A millionth of a second.
    Microseconds,
    /// A billionth of a second.
    Nanoseconds,
}

impl TimeUnit {
    /// Reads a unit name the way a scheduled task does: case insensitive, singular or plural,
    /// surrounding spaces ignored (`"second"`, `"Seconds"` and `" SECONDS "` are the same).
    ///
    /// # Errors
    ///
    /// Fails with BoxLang's message, which lists the valid names.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::scheduler::time::TimeUnit;
    /// assert_eq!(TimeUnit::parse("Minutes").unwrap(), TimeUnit::Minutes);
    /// assert_eq!(TimeUnit::parse("fortnights").unwrap_err(),
    ///     "Invalid time unit [fortnights]. Valid units are: days, hours, minutes, seconds, milliseconds, microseconds, nanoseconds");
    /// ```
    pub fn parse(unit: &str) -> Result<Self, String> {
        let lower = unit.trim().to_lowercase();
        let name = lower.strip_suffix('s').unwrap_or(&lower);
        Ok(match name {
            "day" => Self::Days,
            "hour" => Self::Hours,
            "minute" => Self::Minutes,
            "second" => Self::Seconds,
            "millisecond" => Self::Milliseconds,
            "microsecond" => Self::Microseconds,
            "nanosecond" => Self::Nanoseconds,
            _ => {
                return Err(format!(
                    "Invalid time unit [{unit}]. Valid units are: days, hours, minutes, seconds, milliseconds, microseconds, nanoseconds"
                ));
            }
        })
    }

    /// How many nanoseconds one of the unit is.
    pub fn nanos(self) -> i128 {
        match self {
            Self::Days => 86_400_000_000_000,
            Self::Hours => 3_600_000_000_000,
            Self::Minutes => 60_000_000_000,
            Self::Seconds => 1_000_000_000,
            Self::Milliseconds => 1_000_000,
            Self::Microseconds => 1_000,
            Self::Nanoseconds => 1,
        }
    }

    /// `amount` of this unit as a duration, `None` when it does not fit.
    pub fn to_duration(self, amount: i64) -> Option<Duration> {
        let nanos = i128::from(amount).checked_mul(self.nanos())?;
        let seconds = i64::try_from(nanos.div_euclid(1_000_000_000)).ok()?;
        Duration::try_seconds(seconds)?.checked_add(&Duration::nanoseconds(i64::try_from(nanos.rem_euclid(1_000_000_000)).ok()?))
    }

    /// `amount` of this unit converted to `target`, cut towards zero like Java's `TimeUnit.convert`.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::scheduler::time::TimeUnit;
    /// assert_eq!(TimeUnit::Hours.convert(2, TimeUnit::Minutes), 120);
    /// assert_eq!(TimeUnit::Seconds.convert(90, TimeUnit::Minutes), 1);
    /// ```
    pub fn convert(self, amount: i64, target: TimeUnit) -> i64 {
        let value = i128::from(amount) * self.nanos() / target.nanos();
        i64::try_from(value).unwrap_or(if value < 0 { i64::MIN } else { i64::MAX })
    }
}

impl fmt::Display for TimeUnit {
    /// The Java name: `DAYS`, `HOURS`, and so on.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Days => "DAYS",
            Self::Hours => "HOURS",
            Self::Minutes => "MINUTES",
            Self::Seconds => "SECONDS",
            Self::Milliseconds => "MILLISECONDS",
            Self::Microseconds => "MICROSECONDS",
            Self::Nanoseconds => "NANOSECONDS",
        })
    }
}

/// A time of day written `HH:mm`, or `HH` alone, which means `HH:00`.
///
/// # Errors
///
/// Fails with BoxLang's message for anything else, such as `25:00`, `9:30` or `noon`.
///
/// # Examples
///
/// ```
/// use matchbox_vm::scheduler::time::validate_time;
/// assert_eq!(validate_time("08:30").unwrap(), "08:30");
/// assert_eq!(validate_time("08").unwrap(), "08:00");
/// assert!(validate_time("8:30").is_err());
/// ```
pub fn validate_time(time: &str) -> Result<String, String> {
    if is_hh_mm(time) {
        return Ok(time.to_string());
    }
    if !time.contains(':') && is_hh_mm(&format!("{time}:00")) {
        return Ok(format!("{time}:00"));
    }
    Err(format!("Invalid time representation ({time}). Time is represented in 24 hour minute format => HH:mm"))
}

/// True for exactly `HH:mm`, hours 00 to 23 and minutes 00 to 59.
fn is_hh_mm(time: &str) -> bool {
    let b = time.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[3].is_ascii_digit()
        && b[4].is_ascii_digit()
        && (b[0] <= b'1' || (b[0] == b'2' && b[1] <= b'3'))
        && b[3] <= b'5'
}

/// A time zone: UTC, a fixed offset, or (with the `timezones` feature) a region of the IANA database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneId {
    /// The id as Java prints it: `UTC`, `Z`, `+02:00`, `GMT+02:00`, `America/New_York`.
    id: String,
    /// What the id means.
    rules: Rules,
}

/// How a zone turns instants into local time.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Rules {
    /// A constant offset from UTC.
    Fixed(FixedOffset),
    /// A region with daylight saving rules.
    #[cfg(feature = "timezones")]
    Region(chrono_tz::Tz),
}

impl ZoneId {
    /// UTC.
    pub fn utc() -> Self {
        Self { id: "UTC".to_string(), rules: Rules::Fixed(FixedOffset::east_opt(0).expect("zero offset")) }
    }

    /// The zone of the machine, as Java's `ZoneId.systemDefault()` finds it: the `TZ` variable, then
    /// `/etc/timezone`, then the target of `/etc/localtime`. UTC when none of them names a zone, which
    /// is always the case in the browser and on ESP32.
    pub fn system() -> Self {
        #[cfg(not(any(target_arch = "wasm32", target_os = "espidf")))]
        {
            let from_env = std::env::var("TZ").ok().map(|tz| tz.trim_start_matches(':').to_string());
            let from_file = || std::fs::read_to_string("/etc/timezone").ok().map(|t| t.trim().to_string());
            let from_link = || {
                let target = std::fs::read_link("/etc/localtime").ok()?;
                let text = target.to_string_lossy().into_owned();
                text.split_once("zoneinfo/").map(|(_, zone)| zone.to_string())
            };
            for candidate in [from_env, from_file(), from_link()].into_iter().flatten() {
                if !candidate.is_empty()
                    && let Ok(zone) = Self::parse(&candidate)
                {
                    return zone;
                }
            }
        }
        Self::utc()
    }

    /// Reads a zone id like Java's `ZoneId.of`: `Z`, an offset (`+02:00`, `+2`, `-0530`),
    /// `UTC`, `GMT` or `UT` with an optional offset, or a region name (`America/New_York`).
    ///
    /// # Errors
    ///
    /// Fails with Java's messages: `Unknown time-zone ID`, `Invalid ID for region-based ZoneId, invalid
    /// format` and `Invalid ID for ZoneOffset, invalid format`. Without the `timezones` feature a
    /// region name fails with a message that says the database is missing.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::scheduler::time::ZoneId;
    /// assert_eq!(ZoneId::parse("+2").unwrap().id(), "+02:00");
    /// assert_eq!(ZoneId::parse("GMT+2").unwrap().id(), "GMT+02:00");
    /// assert_eq!(ZoneId::parse("1x").unwrap_err(), "Invalid ID for region-based ZoneId, invalid format: 1x");
    /// ```
    pub fn parse(id: &str) -> Result<Self, String> {
        if id == "Z" {
            return Ok(Self { id: "Z".into(), rules: Rules::Fixed(FixedOffset::east_opt(0).expect("zero offset")) });
        }
        if id.starts_with(['+', '-']) || id.is_empty() {
            let offset = parse_offset(id)?;
            return Ok(Self { id: format_offset(offset), rules: Rules::Fixed(offset) });
        }
        for prefix in ["UTC", "GMT", "UT"] {
            if let Some(rest) = id.strip_prefix(prefix) {
                if rest.is_empty() {
                    return Ok(Self { id: id.to_string(), rules: Rules::Fixed(FixedOffset::east_opt(0).expect("zero offset")) });
                }
                if rest.starts_with(['+', '-']) {
                    let offset = parse_offset(rest)?;
                    let shown = if offset.local_minus_utc() == 0 { prefix.to_string() } else { format!("{prefix}{}", format_offset(offset)) };
                    return Ok(Self { id: shown, rules: Rules::Fixed(offset) });
                }
            }
        }
        let valid_region = id.len() >= 2
            && id.starts_with(|c: char| c.is_ascii_alphabetic())
            && id.chars().all(|c| c.is_ascii_alphanumeric() || "~/._+-".contains(c));
        if !valid_region {
            return Err(format!("Invalid ID for region-based ZoneId, invalid format: {id}"));
        }
        Self::region(id)
    }

    /// A region of the time zone database.
    #[cfg(feature = "timezones")]
    fn region(id: &str) -> Result<Self, String> {
        // Java has no short ids like EST without an alias map, so they are unknown.
        if ["EST", "MST", "HST"].contains(&id) {
            return Err(format!("Unknown time-zone ID: {id}"));
        }
        match id.parse::<chrono_tz::Tz>() {
            Ok(tz) if tz.name() == id => Ok(Self { id: id.to_string(), rules: Rules::Region(tz) }),
            _ => Err(format!("Unknown time-zone ID: {id}")),
        }
    }

    /// Without the database a region cannot be resolved.
    #[cfg(not(feature = "timezones"))]
    fn region(id: &str) -> Result<Self, String> {
        Err(format!("The time zone database is not part of this build of MatchBox, so the zone [{id}] cannot be used. UTC and offsets such as +02:00 still work."))
    }

    /// The id as Java prints it.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The local date and time in this zone at the instant `utc`.
    pub fn to_local(&self, utc: DateTime<Utc>) -> NaiveDateTime {
        match &self.rules {
            Rules::Fixed(offset) => utc.with_timezone(offset).naive_local(),
            #[cfg(feature = "timezones")]
            Rules::Region(tz) => utc.with_timezone(tz).naive_local(),
        }
    }

    /// The instant a local date and time is, in this zone. In the hour that does not exist when
    /// clocks go forward the time moves ahead by the gap, and in the hour that happens twice the
    /// earlier instant wins, as in Java's `ZonedDateTime.ofLocal`.
    pub fn to_utc(&self, local: NaiveDateTime) -> DateTime<Utc> {
        match &self.rules {
            Rules::Fixed(offset) => offset.from_local_datetime(&local).single().map_or_else(|| local.and_utc(), |d| d.with_timezone(&Utc)),
            #[cfg(feature = "timezones")]
            Rules::Region(tz) => match tz.from_local_datetime(&local) {
                chrono::LocalResult::Single(d) => d.with_timezone(&Utc),
                chrono::LocalResult::Ambiguous(earlier, _) => earlier.with_timezone(&Utc),
                chrono::LocalResult::None => {
                    let before = tz.offset_from_utc_datetime(&(local - Duration::days(1))).fix().local_minus_utc();
                    let after = tz.offset_from_utc_datetime(&(local + Duration::days(1))).fix().local_minus_utc();
                    let shifted = local + Duration::seconds(i64::from(after - before));
                    tz.from_local_datetime(&shifted).earliest().map_or_else(|| local.and_utc(), |d| d.with_timezone(&Utc))
                }
            },
        }
    }
}

impl fmt::Display for ZoneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.id)
    }
}

/// An offset such as `+2`, `+02`, `+02:00`, `+0200` or `+02:00:30`.
fn parse_offset(text: &str) -> Result<FixedOffset, String> {
    let invalid = || format!("Invalid ID for ZoneOffset, invalid format: {text}");
    let sign = match text.chars().next() {
        Some('+') => 1,
        Some('-') => -1,
        _ => return Err(invalid()),
    };
    let body = &text[1..];
    let digits: Vec<&str> = if body.contains(':') { body.split(':').collect() } else { vec![body] };
    let (hours, minutes, seconds) = if digits.len() > 1 {
        if digits.len() > 3 || digits.iter().any(|d| d.len() != 2) {
            return Err(invalid());
        }
        let n = |i: usize| digits.get(i).map_or(Ok(0), |d| d.parse::<i32>().map_err(|_| invalid()));
        (n(0)?, n(1)?, n(2)?)
    } else {
        let d = digits[0];
        if !d.chars().all(|c| c.is_ascii_digit()) {
            return Err(invalid());
        }
        let n = |s: &str| s.parse::<i32>().map_err(|_| invalid());
        match d.len() {
            1 | 2 => (n(d)?, 0, 0),
            4 => (n(&d[..2])?, n(&d[2..])?, 0),
            6 => (n(&d[..2])?, n(&d[2..4])?, n(&d[4..])?),
            _ => return Err(invalid()),
        }
    };
    if hours > 18 {
        return Err(format!("Zone offset hours not in valid range: value {hours} is not in the range -18 to 18"));
    }
    if minutes > 59 {
        return Err(format!("Zone offset minutes not in valid range: value {minutes} is not in the range -59 to 59"));
    }
    if seconds > 59 {
        return Err(format!("Zone offset seconds not in valid range: value {seconds} is not in the range -59 to 59"));
    }
    let total = sign * (hours * 3600 + minutes * 60 + seconds);
    if total.abs() > 18 * 3600 {
        return Err("Zone offset not in valid range: -18:00 to +18:00".to_string());
    }
    FixedOffset::east_opt(total).ok_or_else(invalid)
}

/// An offset as Java prints a zone id: `+02:00`, `-05:30`, `+02:00:30`.
fn format_offset(offset: FixedOffset) -> String {
    let total = offset.local_minus_utc();
    if total == 0 {
        return "Z".to_string();
    }
    let sign = if total < 0 { '-' } else { '+' };
    let a = total.abs();
    let (h, m, s) = (a / 3600, a % 3600 / 60, a % 60);
    if s == 0 { format!("{sign}{h:02}:{m:02}") } else { format!("{sign}{h:02}:{m:02}:{s:02}") }
}

/// Where the scheduler reads the time. Tests use a fake one.
pub trait Clock {
    /// The current instant.
    fn now(&self) -> DateTime<Utc>;
}

/// The system clock. It reads `web_time`, so it also works in WebAssembly.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        let since_epoch = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).unwrap_or_default();
        DateTime::from_timestamp(since_epoch.as_secs() as i64, since_epoch.subsec_nanos()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    #[test]
    fn units_parse_like_boxlang() {
        for (text, unit) in [("day", TimeUnit::Days), ("HOURS", TimeUnit::Hours), (" Minute ", TimeUnit::Minutes), ("nanoseconds", TimeUnit::Nanoseconds)] {
            assert_eq!(TimeUnit::parse(text).unwrap(), unit);
        }
        assert_eq!(TimeUnit::Seconds.to_string(), "SECONDS");
        assert_eq!(TimeUnit::Days.to_duration(2), Some(Duration::days(2)));
        assert_eq!(TimeUnit::Milliseconds.to_duration(1500), Some(Duration::milliseconds(1500)));
        assert_eq!(TimeUnit::Minutes.convert(-90, TimeUnit::Hours), -1);
    }

    #[test]
    fn times_of_day() {
        for ok in ["00:00", "09:05", "23:59"] {
            assert_eq!(validate_time(ok).unwrap(), ok);
        }
        assert_eq!(validate_time("07").unwrap(), "07:00");
        for bad in ["24:00", "9:00", "12:60", "noon", "12:3", "", "12:00:00"] {
            assert!(validate_time(bad).unwrap_err().starts_with("Invalid time representation"), "{bad}");
        }
    }

    #[test]
    fn zone_ids_like_java() {
        for (id, shown) in [("UTC", "UTC"), ("Z", "Z"), ("+02:00", "+02:00"), ("+2", "+02:00"), ("GMT+2", "GMT+02:00"), ("UTC-05:30", "UTC-05:30"), ("UT", "UT")] {
            assert_eq!(ZoneId::parse(id).unwrap().id(), shown, "{id}");
        }
        assert_eq!(ZoneId::parse("1x").unwrap_err(), "Invalid ID for region-based ZoneId, invalid format: 1x");
        assert_eq!(ZoneId::parse("").unwrap_err(), "Invalid ID for ZoneOffset, invalid format: ");
        assert_eq!(ZoneId::parse("+25:00").unwrap_err(), "Zone offset hours not in valid range: value 25 is not in the range -18 to 18");
    }

    #[cfg(feature = "timezones")]
    #[test]
    fn regions_and_daylight_saving() {
        assert_eq!(ZoneId::parse("Foo").unwrap_err(), "Unknown time-zone ID: Foo");
        assert_eq!(ZoneId::parse("europe/paris").unwrap_err(), "Unknown time-zone ID: europe/paris");
        assert_eq!(ZoneId::parse("EST").unwrap_err(), "Unknown time-zone ID: EST");
        let ny = ZoneId::parse("America/New_York").unwrap();
        let local = |y, m, d, h, mi| NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(h, mi, 0).unwrap();
        // 2026-03-08 02:30 does not exist in New York: it becomes 03:30
        let gap = ny.to_utc(local(2026, 3, 8, 2, 30));
        assert_eq!(ny.to_local(gap), local(2026, 3, 8, 3, 30));
        // 2026-11-01 01:30 happens twice: the earlier one (EDT, UTC-4) wins
        let overlap = ny.to_utc(local(2026, 11, 1, 1, 30));
        assert_eq!(overlap, local(2026, 11, 1, 5, 30).and_utc());
        assert_eq!(ny.to_local(local(2026, 7, 1, 12, 0).and_utc()), local(2026, 7, 1, 8, 0));
    }
}
