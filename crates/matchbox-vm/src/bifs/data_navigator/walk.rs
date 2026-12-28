//! Evaluates parsed path [`Segment`]s against BoxLang values, the way BoxLang's `DataNavigator` does.
//!
//! [`get`] follows one value and gives up at a wildcard, slice or filter. [`query`] fans out at every segment and
//! collects all matches. Filter comparisons copy BoxLang: `==` is Java's `Objects.equals` or a comparison of zero, and
//! `!=` is its opposite.

use super::cast;
use super::path::{Condition, Filter, FilterOp, FilterValue, Segment};
use crate::types::{BxVM, BxValue};
use std::cmp::Ordering;

/// The struct id a value points at, or `None` when it is not a struct.
pub(super) fn struct_id(vm: &dyn BxVM, value: BxValue) -> Option<usize> {
    if vm.is_struct_value(value) { value.as_gc_id() } else { None }
}

/// The array id a value points at, or `None` when it is not an array.
fn array_id(vm: &dyn BxVM, value: BxValue) -> Option<usize> {
    if vm.is_array_value(value) { value.as_gc_id() } else { None }
}

/// The value under `key` in a struct, or `None` when the key is absent. A key that holds null gives `Some(null)`.
pub(super) fn struct_entry(vm: &dyn BxVM, id: usize, key: &str) -> Option<BxValue> {
    vm.struct_key_exists(id, key).then(|| vm.struct_get(id, key))
}

/// The values of a struct, in key order.
fn struct_values(vm: &dyn BxVM, id: usize) -> Vec<BxValue> {
    vm.struct_key_array(id).iter().map(|key| vm.struct_get(id, key)).collect()
}

/// The element at a 1-based index, or `None` when the index is outside the array.
fn array_at(vm: &dyn BxVM, id: usize, index: i32) -> Option<BxValue> {
    (index >= 1 && index as usize <= vm.array_len(id)).then(|| vm.array_get(id, index as usize - 1))
}

/// Follows `segments` from `start` to one value. Null when a step is missing, or when a segment can match more than
/// one value (wildcard, slice, filter).
pub(super) fn get(vm: &dyn BxVM, start: BxValue, segments: &[Segment]) -> BxValue {
    let mut current = start;
    for segment in segments {
        if current.is_null() {
            return current;
        }
        let next = match segment {
            Segment::Key(key) => struct_id(vm, current).and_then(|id| struct_entry(vm, id, key)),
            Segment::Index(index) => array_id(vm, current).and_then(|id| array_at(vm, id, *index)),
            Segment::Recursive(key) => Some(find_first(vm, current, key)),
            Segment::Wildcard | Segment::Slice { .. } | Segment::Filter(_) => None,
        };
        current = next.unwrap_or_else(BxValue::new_null);
    }
    current
}

/// The first value under `key` in a depth-first walk of `node`, or null when there is none. A key that holds null
/// ends the search with null.
fn find_first(vm: &dyn BxVM, node: BxValue, key: &str) -> BxValue {
    if let Some(id) = struct_id(vm, node) {
        if let Some(value) = struct_entry(vm, id, key) {
            return value;
        }
        for value in struct_values(vm, id) {
            let found = find_first(vm, value, key);
            if !found.is_null() {
                return found;
            }
        }
    } else if let Some(id) = array_id(vm, node) {
        for index in 0..vm.array_len(id) {
            let found = find_first(vm, vm.array_get(id, index), key);
            if !found.is_null() {
                return found;
            }
        }
    }
    BxValue::new_null()
}

/// Every value under `key` anywhere in `node`, depth first, a struct's own match before its children's.
fn collect_all(vm: &dyn BxVM, node: BxValue, key: &str, results: &mut Vec<BxValue>) {
    if let Some(id) = struct_id(vm, node) {
        if let Some(value) = struct_entry(vm, id, key) {
            results.push(value);
        }
        for value in struct_values(vm, id) {
            collect_all(vm, value, key, results);
        }
    } else if let Some(id) = array_id(vm, node) {
        for index in 0..vm.array_len(id) {
            collect_all(vm, vm.array_get(id, index), key, results);
        }
    }
}

/// Every value `segments` reach from `start`. A null reached in the middle is dropped; one reached by the last
/// segment is kept.
///
/// # Errors
///
/// Fails when a filter has to compare a struct or an array as text, as BoxLang's string caster does.
pub(super) fn query(vm: &mut dyn BxVM, start: BxValue, segments: &[Segment]) -> Result<Vec<BxValue>, String> {
    let mut working = vec![start];
    for segment in segments {
        let mut next = Vec::new();
        for current in working.into_iter().filter(|value| !value.is_null()) {
            match segment {
                Segment::Key(key) => next.extend(struct_id(vm, current).and_then(|id| struct_entry(vm, id, key))),
                Segment::Index(index) => next.extend(array_id(vm, current).and_then(|id| array_at(vm, id, *index))),
                Segment::Recursive(key) => collect_all(vm, current, key, &mut next),
                Segment::Wildcard => {
                    if let Some(id) = struct_id(vm, current) {
                        next.extend(struct_values(vm, id));
                    } else if let Some(id) = array_id(vm, current) {
                        next.extend((0..vm.array_len(id)).map(|index| vm.array_get(id, index)));
                    }
                }
                Segment::Slice { start, end } => {
                    if let Some(id) = array_id(vm, current) {
                        let len = vm.array_len(id) as i64;
                        let first = i64::from(start.unwrap_or(1)).max(1);
                        let last = end.map_or(len, i64::from).min(len);
                        next.extend((first..=last).map(|index| vm.array_get(id, index as usize - 1)));
                    }
                }
                Segment::Filter(filter) => {
                    if let Some(id) = array_id(vm, current) {
                        for index in 0..vm.array_len(id) {
                            let element = vm.array_get(id, index);
                            if let Some(element_id) = struct_id(vm, element)
                                && matches(vm, element_id, filter)?
                            {
                                next.push(element);
                            }
                        }
                    }
                }
            }
        }
        working = next;
    }
    Ok(working)
}

/// Whether a struct passes a filter: every condition of at least one `||` group passes.
///
/// # Errors
///
/// Fails when a comparison has to read a struct or an array as text.
fn matches(vm: &mut dyn BxVM, id: usize, filter: &Filter) -> Result<bool, String> {
    for all_of in &filter.any_of {
        let mut passes = true;
        for condition in all_of {
            if !condition_passes(vm, id, condition)? {
                passes = false;
                break;
            }
        }
        if passes {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a struct passes one condition. A missing key never passes a comparison; `Exists` asks only whether the key
/// is there (or not, when negated).
///
/// # Errors
///
/// Fails when the comparison has to read a struct or an array as text.
fn condition_passes(vm: &mut dyn BxVM, id: usize, condition: &Condition) -> Result<bool, String> {
    let entry = struct_entry(vm, id, &condition.key);
    if condition.op == FilterOp::Exists {
        return Ok(entry.is_some() != condition.negated);
    }
    let Some(actual) = entry else { return Ok(false) };
    let expected = &condition.value;
    Ok(match condition.op {
        FilterOp::Exists => unreachable!("handled above"),
        FilterOp::Eq => is_equal(vm, actual, expected)?,
        FilterOp::Ne => !is_equal(vm, actual, expected)?,
        FilterOp::Gt => compare(vm, actual, expected)? == Ordering::Greater,
        FilterOp::Ge => compare(vm, actual, expected)? != Ordering::Less,
        FilterOp::Lt => compare(vm, actual, expected)? == Ordering::Less,
        FilterOp::Le => compare(vm, actual, expected)? != Ordering::Greater,
    })
}

/// BoxLang's filter equality: Java's `Objects.equals`, or values that compare equal.
///
/// # Errors
///
/// Fails when the comparison has to read a struct or an array as text.
fn is_equal(vm: &mut dyn BxVM, actual: BxValue, expected: &FilterValue) -> Result<bool, String> {
    Ok(java_equals(vm, actual, expected) || compare(vm, actual, expected)? == Ordering::Equal)
}

/// Java's `Objects.equals( actual, expected )`. A filter number is a `Double`, which never equals the `Integer` or
/// `BigDecimal` that BoxLang data holds, so a number never equals a number here.
fn java_equals(vm: &dyn BxVM, actual: BxValue, expected: &FilterValue) -> bool {
    match expected {
        FilterValue::Null => actual.is_null(),
        FilterValue::Bool(flag) => actual.is_bool() && actual.as_bool() == *flag,
        FilterValue::Text(text) => vm.is_string_value(actual) && vm.to_string(actual) == *text,
        FilterValue::Number(_) => false,
    }
}

/// BoxLang's filter comparison: null sorts first, numbers compare as doubles, and anything that is not a number
/// compares as case-sensitive text.
///
/// # Errors
///
/// Fails when a struct or an array has to be read as text.
fn compare(vm: &mut dyn BxVM, actual: BxValue, expected: &FilterValue) -> Result<Ordering, String> {
    match (actual.is_null(), matches!(expected, FilterValue::Null)) {
        (true, true) => return Ok(Ordering::Equal),
        (true, false) => return Ok(Ordering::Less),
        (false, true) => return Ok(Ordering::Greater),
        _ => {}
    }
    let right = match expected {
        FilterValue::Number(number) => Ok(*number),
        FilterValue::Bool(flag) => Ok(if *flag { 1.0 } else { 0.0 }),
        FilterValue::Text(text) => cast::text_to_double(text).ok_or(()),
        FilterValue::Null => unreachable!("null is handled above"),
    };
    if let (Ok(left), Ok(right)) = (cast::to_double(vm, actual), right) {
        return Ok(left.total_cmp(&right));
    }
    let left = cast::to_string(vm, actual)?;
    let right = match expected {
        FilterValue::Text(text) => text.clone(),
        FilterValue::Bool(flag) => flag.to_string(),
        FilterValue::Number(number) => java_double_text(*number),
        FilterValue::Null => unreachable!("null is handled above"),
    };
    Ok(left.cmp(&right))
}

/// How Java's `Double.toString` writes an ordinary number: a whole number keeps `.0`.
fn java_double_text(number: f64) -> String {
    if number.fract() == 0.0 && number.abs() < 1e7 { format!("{number:.1}") } else { number.to_string() }
}
