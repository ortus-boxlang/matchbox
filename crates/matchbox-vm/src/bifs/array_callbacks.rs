//! Array higher-order BIFs. BoxLang passes `(value, index, array)` to every
//! callback, `(accumulator, value, index, array)` to `arrayReduce` and
//! `(left, right)` to the comparator of `arraySort`.

use crate::types::{NativeBif, BxVM, BxValue};
use std::cmp::Ordering;
use std::collections::HashMap;

pub fn register_array_callback_bifs(bifs: &mut HashMap<String, NativeBif>) {
    bifs.insert("arrayeach".to_string(), NativeBif { func: array_each, params: params!["array", "callback", "parallel" = Bool(false), "maxthreads", "ordered" = Bool(false), "virtual" = Bool(false)] });
    bifs.insert("arrayfilter".to_string(), NativeBif { func: array_filter, params: params!["array", "callback", "parallel" = Bool(false), "maxthreads", "virtual" = Bool(false)] });
    bifs.insert("arrayreduce".to_string(), NativeBif { func: array_reduce, params: params!["array", "callback", "initialvalue"] });
    bifs.insert("arraysome".to_string(), NativeBif { func: array_some, params: params!["array", "callback", "parallel" = Bool(false), "maxthreads", "virtual" = Bool(false)] });
    bifs.insert("arrayevery".to_string(), NativeBif { func: array_every, params: params!["array", "callback", "parallel" = Bool(false), "maxthreads", "virtual" = Bool(false)] });
    bifs.insert("arraynone".to_string(), NativeBif { func: array_none, params: params!["array", "callback", "parallel" = Bool(false), "maxthreads", "virtual" = Bool(false)] });
    bifs.insert("arraysort".to_string(), NativeBif { func: array_sort, params: params!["array", "sorttype" = Str("textnocase"), "sortorder" = Str("asc"), "localesensitive" = Bool(false), "callback"] });
}

fn array_arg(vm: &dyn BxVM, args: &[BxValue], name: &str) -> Result<usize, String> {
    if args.len() < 2 {
        return Err(format!("{}() expects an array and callback", name));
    }
    if !vm.is_array_value(args[0]) {
        return Err(format!("{}() expects an array as the first argument", name));
    }
    args[0]
        .as_gc_id()
        .ok_or_else(|| format!("{}() expects an array as the first argument", name))
}

/// Calls `callback( value, index, array )` for each element until `stop` returns true.
fn each_element(
    vm: &mut dyn BxVM,
    args: &[BxValue],
    name: &str,
    mut visit: impl FnMut(&mut dyn BxVM, BxValue, BxValue) -> bool,
) -> Result<(), String> {
    let array_id = array_arg(vm, args, name)?;
    let chunk = vm
        .current_chunk()
        .ok_or_else(|| format!("{}() requires an active execution chunk", name))?;
    for index in 0..vm.array_len(array_id) {
        let value = vm.array_get(array_id, index);
        let result = vm.call_function_by_value(
            &args[1],
            vec![value, BxValue::new_number((index + 1) as f64), args[0]],
            chunk.clone(),
        )?;
        if visit(vm, value, result) {
            break;
        }
    }
    Ok(())
}

fn array_each(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    each_element(vm, args, "arrayEach", |_, _, _| false)?;
    Ok(BxValue::new_null())
}

fn array_filter(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let result_id = vm.array_new();
    each_element(vm, args, "arrayFilter", |vm, value, keep| {
        if vm.is_truthy(keep) {
            vm.array_push(result_id, value);
        }
        false
    })?;
    Ok(BxValue::new_ptr(result_id))
}

fn array_some(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let mut found = false;
    each_element(vm, args, "arraySome", |vm, _, hit| {
        found = vm.is_truthy(hit);
        found
    })?;
    Ok(BxValue::new_bool(found))
}

fn array_every(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let mut all = true;
    each_element(vm, args, "arrayEvery", |vm, _, hit| {
        all = vm.is_truthy(hit);
        !all
    })?;
    Ok(BxValue::new_bool(all))
}

fn array_none(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let mut any = false;
    each_element(vm, args, "arrayNone", |vm, _, hit| {
        any = vm.is_truthy(hit);
        any
    })?;
    Ok(BxValue::new_bool(!any))
}

fn array_reduce(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let array_id = array_arg(vm, args, "arrayReduce")?;
    let chunk = vm
        .current_chunk()
        .ok_or_else(|| "arrayReduce() requires an active execution chunk".to_string())?;
    let mut accumulator = args.get(2).copied().unwrap_or_else(BxValue::new_null);
    for index in 0..vm.array_len(array_id) {
        let value = vm.array_get(array_id, index);
        accumulator = vm.call_function_by_value(
            &args[1],
            vec![accumulator, value, BxValue::new_number((index + 1) as f64), args[0]],
            chunk.clone(),
        )?;
    }
    Ok(accumulator)
}

/// The error BoxLang gives for a sort type and order it does not know.
const UNKNOWN_SORT: &str = "You must supply either a sortOrder or callback";

/// `arraySort( array, sortType, sortOrder, localeSensitive, callback )`: sorts the
/// array in place and returns it. `sortType` is `text`, `textnocase` or `numeric`,
/// or a comparator; `callback` is used when `sortType` is not a comparator. The
/// sort is stable, as in BoxLang. `localeSensitive` is accepted and ignored.
fn array_sort(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let array = *args
        .first()
        .filter(|value| vm.is_array_value(**value))
        .ok_or("arraySort() expects an array as the first argument")?;
    let array_id = array.as_gc_id().ok_or("arraySort() expects an array as the first argument")?;
    let sort_type = argument(args, 1);
    let callback = argument(args, 4);
    let mut values: Vec<BxValue> = (0..vm.array_len(array_id)).map(|index| vm.array_get(array_id, index)).collect();

    if vm.value_matches_type_name(sort_type, "function") {
        sort_by_comparator(vm, &mut values, sort_type)?;
    } else if !callback.is_null() {
        sort_by_comparator(vm, &mut values, callback)?;
    } else {
        let descending = match text_argument(vm, args, 2, "asc").as_str() {
            "asc" => false,
            "desc" => true,
            _ => return Err(UNKNOWN_SORT.to_string()),
        };
        let directed = |ordering: Ordering| if descending { ordering.reverse() } else { ordering };
        match text_argument(vm, args, 1, "textnocase").as_str() {
            "text" => sort_by_text(vm, &mut values, |text| text, directed),
            "textnocase" => sort_by_text(vm, &mut values, |text| text.to_lowercase(), directed),
            "numeric" => values.sort_by(|left, right| directed(vm.compare_values(*left, *right))),
            _ => return Err(UNKNOWN_SORT.to_string()),
        }
    }

    for (index, value) in values.into_iter().enumerate() {
        vm.array_set(array_id, index, value)?;
    }
    Ok(array)
}

/// The argument at `index`, or null when it was not passed.
fn argument(args: &[BxValue], index: usize) -> BxValue {
    args.get(index).copied().unwrap_or_else(BxValue::new_null)
}

/// The argument at `index` as lowercase text, or `default` when it was not passed.
/// Positional calls leave trailing parameters out, so their defaults apply here.
fn text_argument(vm: &dyn BxVM, args: &[BxValue], index: usize, default: &str) -> String {
    let value = argument(args, index);
    if value.is_null() {
        return default.to_string();
    }
    vm.to_string(value).to_ascii_lowercase()
}

/// Sorts by the text of each value, turned once into a key by `key`.
fn sort_by_text(
    vm: &dyn BxVM,
    values: &mut Vec<BxValue>,
    key: impl Fn(String) -> String,
    directed: impl Fn(Ordering) -> Ordering,
) {
    let mut keyed: Vec<(String, BxValue)> = values.iter().map(|value| (key(vm.to_string(*value)), *value)).collect();
    keyed.sort_by(|left, right| directed(left.0.cmp(&right.0)));
    *values = keyed.into_iter().map(|(_, value)| value).collect();
}

/// Sorts with a BoxLang comparator. Its result is read as a number, whose sign
/// gives the order. The first error the comparator raises ends the sort.
fn sort_by_comparator(vm: &mut dyn BxVM, values: &mut [BxValue], comparator: BxValue) -> Result<(), String> {
    let chunk = vm
        .current_chunk()
        .ok_or("arraySort() requires an active execution chunk")?;
    let mut failure: Option<String> = None;
    values.sort_by(|left, right| {
        if failure.is_some() {
            return Ordering::Equal;
        }
        match vm
            .call_function_by_value(&comparator, vec![*left, *right], chunk.clone())
            .and_then(|result| comparison_number(vm, result))
        {
            Ok(number) => number.partial_cmp(&0.0).unwrap_or(Ordering::Equal),
            Err(error) => {
                failure = Some(error);
                Ordering::Equal
            }
        }
    });
    failure.map_or(Ok(()), Err)
}

/// The number a comparator returned: a number, a boolean or numeric text.
fn comparison_number(vm: &dyn BxVM, result: BxValue) -> Result<f64, String> {
    if result.is_number() {
        return Ok(result.as_number());
    }
    if result.is_bool() {
        return Ok(if result.as_bool() { 1.0 } else { 0.0 });
    }
    let text = vm.to_string(result);
    text.trim()
        .parse::<f64>()
        .map_err(|_| format!("The comparator of arraySort() returned [{}], which is not a number", text))
}
