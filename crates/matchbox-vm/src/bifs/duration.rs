//! `createTimeSpan()` and the duration it returns: BoxLang's `java.time.Duration`, backed by a
//! [`chrono::TimeDelta`].
//!
//! A duration behaves as BoxLang's does. As a number it is a count of days rounded to seven significant digits, so
//! `createTimeSpan( 0, 1, 0, 0 ) + 1` is `1.041667`. Printed it is those days with 15 decimals. It has the
//! methods of `java.time.Duration` scripts use (`toSeconds()`, `toMillis()`, `plus()`, `toString()` as ISO 8601 and
//! the rest). Options that take a time (`cacheTimeout`, `sessionTimeout`, `applicationTimeout`, the timeouts of the
//! cache functions) accept one, and still accept a plain number of seconds. Code that receives a value that may be
//! either asks [`seconds_of`].

use crate::types::{BxNativeObject, BxVM, BxValue};
use chrono::TimeDelta;
use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;

/// The brand [`BxNativeObject::native_data`] answers to for a duration: a pointer to its [`TimeDelta`].
pub const BRAND: &str = "matchbox.duration";

/// Nanoseconds in a second.
const NANOS: i128 = 1_000_000_000;

/// Nanoseconds in a day.
const DAY_NANOS: i128 = 86_400 * NANOS;

/// A span of time with nanosecond precision, which may be negative.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DurationObject {
    /// The span.
    delta: TimeDelta,
}

impl DurationObject {
    /// A duration of that many nanoseconds.
    ///
    /// # Errors
    ///
    /// Fails when the span is longer than a `TimeDelta` holds (about 292 billion years).
    pub fn from_nanos(nanos: i128) -> Result<Self, String> {
        let seconds = i64::try_from(nanos.div_euclid(NANOS)).map_err(|_| "The duration is too long".to_string())?;
        // `rem_euclid` is below one billion, so it fits.
        let delta = TimeDelta::new(seconds, nanos.rem_euclid(NANOS) as u32).ok_or("The duration is too long")?;
        Ok(Self { delta })
    }

    /// A duration of days, hours, minutes, seconds and milliseconds, any of which may be fractional.
    ///
    /// # Errors
    ///
    /// Fails when a part is not finite or the span is too long.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::bifs::duration::DurationObject;
    /// let span = DurationObject::from_parts(1.0, 2.0, 3.0, 4.0, 0.0).unwrap();
    /// assert_eq!(span.to_iso_string(), "PT26H3M4S");
    /// assert_eq!(span.numeric_days(), 1.085463);
    /// assert_eq!(DurationObject::from_parts(0.0, -1.0, 0.0, 0.0, 0.0).unwrap().numeric_days(), -0.04166667);
    /// ```
    pub fn from_parts(days: f64, hours: f64, minutes: f64, seconds: f64, millis: f64) -> Result<Self, String> {
        let total_millis = days * 86_400_000.0 + hours * 3_600_000.0 + minutes * 60_000.0 + seconds * 1_000.0 + millis;
        if !total_millis.is_finite() {
            return Err("The duration must be a finite number".to_string());
        }
        Self::from_nanos((total_millis * 1_000_000.0).round() as i128)
    }

    /// The span in nanoseconds.
    fn total_nanos(&self) -> i128 {
        i128::from(self.delta.num_seconds()) * NANOS + i128::from(self.delta.subsec_nanos())
    }

    /// The span in seconds.
    pub fn seconds(&self) -> f64 {
        self.total_nanos() as f64 / NANOS as f64
    }

    /// The span in days rounded to seven significant digits, which is what the duration is as a number
    /// (`1.085463` for one day, two hours, three minutes and four seconds).
    pub fn numeric_days(&self) -> f64 {
        let days = self.total_nanos() as f64 / DAY_NANOS as f64;
        if days == 0.0 {
            return 0.0;
        }
        let scale = 10f64.powi(6 - days.abs().log10().floor() as i32);
        (days * scale).round() / scale
    }

    /// The span in days as text with exactly 15 decimals, rounded down (towards minus infinity), which is how
    /// BoxLang prints it. A span too short to show is `0E-15`, as BoxLang writes a zero of that scale.
    fn days_text(&self) -> String {
        let scaled = (self.total_nanos() * 1_000_000_000_000_000).div_euclid(DAY_NANOS);
        if scaled == 0 {
            return "0E-15".to_string();
        }
        let sign = if scaled < 0 { "-" } else { "" };
        let magnitude = scaled.unsigned_abs();
        format!("{sign}{}.{:015}", magnitude / 1_000_000_000_000_000, magnitude % 1_000_000_000_000_000)
    }

    /// The span as `java.time.Duration.toString()` writes it: `PT26H3M4S`, `PT0S`, `PT-1.5S`.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::bifs::duration::DurationObject;
    /// assert_eq!(DurationObject::from_parts(0.0, 0.0, 0.0, 0.0, 0.0).unwrap().to_iso_string(), "PT0S");
    /// assert_eq!(DurationObject::from_parts(0.0, 0.0, 1.0, 30.5, 0.0).unwrap().to_iso_string(), "PT1M30.5S");
    /// assert_eq!(DurationObject::from_parts(0.0, 0.0, 0.0, -1.5, 0.0).unwrap().to_iso_string(), "PT-1.5S");
    /// ```
    pub fn to_iso_string(&self) -> String {
        let total = self.total_nanos();
        if total == 0 {
            return "PT0S".to_string();
        }
        let whole_seconds = total / NANOS;
        let fraction = total % NANOS;
        let hours = whole_seconds / 3600;
        let minutes = (whole_seconds % 3600) / 60;
        let seconds = whole_seconds % 60;
        let mut text = String::from("PT");
        if hours != 0 {
            text.push_str(&format!("{hours}H"));
        }
        if minutes != 0 {
            text.push_str(&format!("{minutes}M"));
        }
        if seconds != 0 || fraction != 0 {
            let sign = if seconds == 0 && fraction < 0 { "-" } else { "" };
            let digits = format!("{:09}", fraction.abs());
            let digits = digits.trim_end_matches('0');
            if digits.is_empty() {
                text.push_str(&format!("{seconds}S"));
            } else {
                text.push_str(&format!("{sign}{seconds}.{digits}S"));
            }
        }
        text
    }

    /// The duration an argument is.
    fn argument(vm: &dyn BxVM, value: BxValue) -> Result<Self, String> {
        if let Some(duration) = of(vm, value) {
            return Ok(duration);
        }
        Err("The argument must be a duration".to_string())
    }
}

impl BxNativeObject for DurationObject {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn native_data(&self, kind: &str) -> Option<*mut c_void> {
        (kind == BRAND).then(|| &self.delta as *const TimeDelta as *mut c_void)
    }

    fn display_string(&self) -> Option<String> {
        Some(self.days_text())
    }

    fn numeric_value(&self) -> Option<f64> {
        Some(self.numeric_days())
    }

    /// The methods of `java.time.Duration` that scripts use: `toDays()`, `toHours()`, `toMinutes()`,
    /// `toSeconds()`, `toMillis()`, `toNanos()`, `getSeconds()`, `getNano()`, `isZero()`, `isNegative()`,
    /// `plus( duration )`, `minus( duration )`, `multipliedBy( n )`, `negated()`, `abs()`, `compareTo( duration )`,
    /// `equals( duration )` and `toString()` (ISO 8601).
    ///
    /// # Errors
    ///
    /// Fails for any other method, and for an argument that is not a duration or a number of seconds.
    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        let total = self.total_nanos();
        let number = |value: i128| Ok(BxValue::new_number(value as f64));
        let duration = |vm: &mut dyn BxVM, nanos: i128| -> Result<BxValue, String> { Ok(object(vm, Self::from_nanos(nanos)?)) };
        let other = |vm: &dyn BxVM| -> Result<i128, String> {
            Ok(Self::argument(vm, *args.first().ok_or("The method needs a duration")?)?.total_nanos())
        };
        match name.to_ascii_lowercase().as_str() {
            "todays" => number(total / DAY_NANOS),
            "tohours" => number(total / (3600 * NANOS)),
            "tominutes" => number(total / (60 * NANOS)),
            "toseconds" => number(total / NANOS),
            "getseconds" => number(total.div_euclid(NANOS)),
            "tomillis" => number(total / 1_000_000),
            "tonanos" => number(total),
            "getnano" => number(total.rem_euclid(NANOS)),
            "iszero" => Ok(BxValue::new_bool(total == 0)),
            "isnegative" => Ok(BxValue::new_bool(total < 0)),
            "plus" => {
                let nanos = total + other(vm)?;
                duration(vm, nanos)
            }
            "minus" => {
                let nanos = total - other(vm)?;
                duration(vm, nanos)
            }
            "multipliedby" => {
                let factor = args.first().filter(|v| v.is_number() || v.is_int()).ok_or("multipliedBy needs a number")?.as_number();
                duration(vm, (total as f64 * factor).round() as i128)
            }
            "negated" => duration(vm, -total),
            "abs" => duration(vm, total.abs()),
            "compareto" => Ok(BxValue::new_int(match total.cmp(&other(vm)?) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            })),
            "equals" => Ok(BxValue::new_bool(of(vm, *args.first().ok_or("equals needs a duration")?).is_some_and(|d| d.total_nanos() == total))),
            "tostring" => Ok(BxValue::new_ptr(vm.string_new(self.to_iso_string()))),
            _ => Err(format!("The duration has no method {name}")),
        }
    }
}

/// Wraps a duration as a script value.
fn object(vm: &mut dyn BxVM, duration: DurationObject) -> BxValue {
    BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(duration))))
}

/// A new duration value of `days`, `hours`, `minutes` and `seconds`, as `createTimeSpan()` makes one.
///
/// # Panics
///
/// When the parts are out of range for a duration (the callers pass small constants).
pub fn time_span(vm: &mut dyn BxVM, days: f64, hours: f64, minutes: f64, seconds: f64) -> BxValue {
    let span = DurationObject::from_parts(days, hours, minutes, seconds, 0.0).expect("a small span is in range");
    object(vm, span)
}

/// The duration a value is, `None` when it is not one.
pub fn of(vm: &dyn BxVM, value: BxValue) -> Option<DurationObject> {
    let pointer = vm.native_object_data(value, BRAND)?;
    // SAFETY: only `DurationObject::native_data` hands out a pointer for this brand, and it points at the
    // `TimeDelta` of an object that is alive inside the VM for the duration of this call.
    let delta = unsafe { *(pointer as *const TimeDelta) };
    Some(DurationObject { delta })
}

/// A time option as a number of seconds: a duration is its length, and a plain number is taken as seconds, as
/// MatchBox always has. `None` for anything else.
pub fn seconds_of(vm: &dyn BxVM, value: BxValue) -> Option<f64> {
    if value.is_number() || value.is_int() {
        return Some(value.as_number());
    }
    of(vm, value).map(|duration| duration.seconds())
}

/// A duration of that many seconds, as a script value.
///
/// # Errors
///
/// Fails when the seconds are not finite or too many.
pub fn from_seconds(vm: &mut dyn BxVM, seconds: f64) -> Result<BxValue, String> {
    if !seconds.is_finite() {
        return Err("The duration must be a finite number".to_string());
    }
    Ok(object(vm, DurationObject::from_nanos((seconds * NANOS as f64).round() as i128)?))
}

/// `createTimeSpan( days, hours, minutes, seconds [, milliseconds] )`.
///
/// # Errors
///
/// Fails with fewer than four arguments, or when a part is not a finite number.
pub fn create_time_span(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 4 {
        return Err("createTimeSpan() expects at least 4 arguments: (days, hours, minutes, seconds)".to_string());
    }
    // Each part is a number, or text that reads as one.
    let part = |index: usize| -> Result<f64, String> {
        let Some(value) = args.get(index) else { return Ok(0.0) };
        if value.is_number() || value.is_int() {
            return Ok(value.as_number());
        }
        let text = vm.to_string(*value);
        text.trim().parse().map_err(|_| format!("Can't cast [{text}] to a number."))
    };
    let span = DurationObject::from_parts(part(0)?, part(1)?, part(2)?, part(3)?, part(4)?)?;
    Ok(object(vm, span))
}
