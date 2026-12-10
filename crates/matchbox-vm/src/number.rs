//! How MatchBox shows and compares floating point numbers, so everyday decimal arithmetic gives the answers
//! BoxLang's `BigDecimal` does.
//!
//! BoxLang adds decimals exactly: `0.1 + 0.2` is `0.3`. MatchBox adds in binary floating point, which gives
//! `0.30000000000000004`. Instead of paying for exact decimals in every operation, numbers are read at 15
//! significant digits (a `double` is exact to 15 or 16): a result that is a short decimal plus noise prints as the
//! short decimal, two numbers that agree to that precision are equal, and the functions that cut a number to a
//! whole one (`int()`, `floor()`, `ceiling()`, `round()`) look at the number as printed. The arithmetic itself is
//! untouched, so it stays fast.

use std::cmp::Ordering;

/// Two numbers closer than this, as a fraction of the larger one, are equal. It is a little more than half a unit
/// of the 15th significant digit.
pub const TOLERANCE: f64 = 5e-15;

/// The number as text. A result that is a short decimal plus the noise of binary arithmetic prints as the short
/// decimal (`0.30000000000000004` prints `0.3`), and any other number prints with every digit it has
/// (`1 / 3` prints `0.3333333333333333`).
///
/// A number is a short decimal when cutting it to 15 significant digits leaves at most 13, that is when the
/// 15 digit form ends in at least two zeros.
///
/// # Examples
///
/// ```
/// use matchbox_vm::number::format_number;
/// assert_eq!(format_number(0.1 + 0.2), "0.3");
/// assert_eq!(format_number(4.35 * 100.0), "435");
/// assert_eq!(format_number(0.7 + 0.1), "0.8");
/// assert_eq!(format_number(1.0 / 3.0), "0.3333333333333333");
/// assert_eq!(format_number(std::f64::consts::PI), "3.141592653589793");
/// assert_eq!(format_number(2.5), "2.5");
/// assert_eq!(format_number(100.0), "100");
/// assert_eq!(format_number(-0.000125), "-0.000125");
/// ```
pub fn format_number(n: f64) -> String {
    if !n.is_finite() || n.fract() == 0.0 {
        return n.to_string();
    }
    let scientific = format!("{n:.14e}");
    let Some((mantissa, exponent)) = scientific.split_once('e') else { return n.to_string() };
    let Ok(exponent) = exponent.parse::<i32>() else { return n.to_string() };
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    if digits.trim_end_matches('0').len() > 13 {
        return n.to_string();
    }
    let mut text = String::new();
    if mantissa.starts_with('-') {
        text.push('-');
    }
    if exponent >= 0 {
        let point = exponent as usize + 1;
        if point >= digits.len() {
            text.push_str(&digits);
            text.push_str(&"0".repeat(point - digits.len()));
        } else {
            text.push_str(&digits[..point]);
            text.push('.');
            text.push_str(&digits[point..]);
        }
    } else {
        text.push_str("0.");
        text.push_str(&"0".repeat((-exponent - 1) as usize));
        text.push_str(&digits);
    }
    if text.contains('.') {
        text.truncate(text.trim_end_matches('0').len());
        if text.ends_with('.') {
            text.pop();
        }
    }
    text
}

/// The number as it prints, read back as a number: the short decimal a result such as `0.30000000000000004` stands for.
///
/// # Examples
///
/// ```
/// use matchbox_vm::number::snap;
/// assert_eq!(snap(0.1 + 0.2), 0.3);
/// assert_eq!(snap(0.29 * 100.0).floor(), 29.0);
/// assert_eq!(snap(5.0), 5.0);
/// ```
pub fn snap(n: f64) -> f64 {
    if !n.is_finite() || n.fract() == 0.0 {
        return n;
    }
    format_number(n).parse().unwrap_or(n)
}

/// Whether two numbers agree to 15 significant digits.
///
/// # Examples
///
/// ```
/// use matchbox_vm::number::near;
/// assert!(near(0.1 + 0.2, 0.3));
/// assert!(near(1.0, 1.0));
/// assert!(!near(1.0, 1.000001));
/// assert!(!near(0.0, 1e-20));
/// assert!(!near(f64::NAN, f64::NAN));
/// assert!(!near(f64::INFINITY, 1e308));
/// ```
pub fn near(a: f64, b: f64) -> bool {
    a == b || (a.is_finite() && b.is_finite() && (a - b).abs() <= a.abs().max(b.abs()) * TOLERANCE)
}

/// Orders two numbers, `Equal` when they are [`near`] each other. `None` when either is not a number.
///
/// # Examples
///
/// ```
/// use matchbox_vm::number::compare;
/// use std::cmp::Ordering;
/// assert_eq!(compare(0.1 + 0.2, 0.3), Some(Ordering::Equal));
/// assert_eq!(compare(1.0, 2.0), Some(Ordering::Less));
/// assert_eq!(compare(f64::NAN, 1.0), None);
/// ```
pub fn compare(a: f64, b: f64) -> Option<Ordering> {
    if near(a, b) { Some(Ordering::Equal) } else { a.partial_cmp(&b) }
}

/// Whether `a` is less than `b` and not [`near`] it: the comparison of a loop condition such as `x < 1`.
///
/// # Examples
///
/// ```
/// use matchbox_vm::number::less;
/// assert!(less(0.5, 1.0));
/// assert!(!less(0.1 * 10.0 - 1e-16, 1.0));
/// assert!(!less(1.0, 0.5));
/// ```
pub fn less(a: f64, b: f64) -> bool {
    a < b && !near(a, b)
}
