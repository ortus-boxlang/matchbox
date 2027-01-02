use crate::types::{NativeBif, BxVM, BxValue};
use std::collections::HashMap;
use std::cell::RefCell;

#[derive(Clone, Copy)]
struct SetMetadata {
    case_sensitive: bool,
    synchronized: bool,
}

// Heap ids are only unique per VM, and a VM never leaves its thread, so the table is per thread.
thread_local! {
    static SET_METADATA: RefCell<HashMap<usize, SetMetadata>> = RefCell::new(HashMap::new());
}

fn register_set_metadata(id: usize, case_sensitive: bool, synchronized: bool) {
    SET_METADATA.with(|m| m.borrow_mut().insert(id, SetMetadata { case_sensitive, synchronized }));
}

/// True when `id` was created as a Set (sets and arrays share one representation).
pub fn is_set(id: usize) -> bool {
    SET_METADATA.with(|m| m.borrow().contains_key(&id))
}

fn get_set_metadata(id: usize) -> SetMetadata {
    SET_METADATA.with(|m| {
        m.borrow()
            .get(&id)
            .copied()
            .unwrap_or(SetMetadata { case_sensitive: false, synchronized: true })
    })
}

pub fn register_set_bifs(bifs: &mut super::BifMap) {
    bifs.insert("setnew".to_string(), NativeBif { func: set_new, params: params!["type" = Str("default"), "values", "casesensitive" = Bool(false), "issynchronized" = Bool(true)] });
    bifs.insert("setof".to_string(), NativeBif { func: set_of, params: params![] });
    bifs.insert("listtoset".to_string(), NativeBif { func: list_to_set, params: params!["list", "delimiter" = Str(","), "type", "casesensitive" = Bool(false)] });
    bifs.insert("objecttoset".to_string(), NativeBif { func: object_to_set, params: params!["value", "type", "delimiter" = Str(",")] });
    bifs.insert("toset".to_string(), NativeBif { func: to_set, params: params!["value", "type", "delimiter" = Str(",")] });
    bifs.insert("structkeyset".to_string(), NativeBif { func: struct_key_set, params: params!["struct", "type" = Str("default")] });
    bifs.insert("structvalueset".to_string(), NativeBif { func: struct_value_set, params: params!["struct", "type" = Str("default")] });

    bifs.insert("boxsetadd".to_string(), NativeBif { func: box_set_add, params: params!["set", "value"] });
    bifs.insert("boxsetaddall".to_string(), NativeBif { func: box_set_add_all, params: params!["set", "values"] });
    bifs.insert("boxsetclear".to_string(), NativeBif { func: box_set_clear, params: params!["set"] });
    bifs.insert("boxsetremove".to_string(), NativeBif { func: box_set_remove, params: params!["set", "value"] });
    bifs.insert("boxsetremoveall".to_string(), NativeBif { func: box_set_remove_all, params: params!["set", "values"] });
    bifs.insert("boxsetretainall".to_string(), NativeBif { func: box_set_retain_all, params: params!["set", "values"] });

    bifs.insert("boxsetcontains".to_string(), NativeBif { func: box_set_contains, params: params!["set", "value"] });
    bifs.insert("boxsetiscasesensitive".to_string(), NativeBif::positional(box_set_is_case_sensitive));
    bifs.insert("boxsetissynchronized".to_string(), NativeBif::positional(box_set_is_synchronized));
    bifs.insert("boxsetcontainsall".to_string(), NativeBif { func: box_set_contains_all, params: params!["set", "values"] });
    bifs.insert("arraycontains".to_string(), NativeBif { func: array_contains, params: params!["array", "value", "substringmatch" = Bool(false)] });
    bifs.insert("arraycontainsnocase".to_string(), NativeBif { func: array_contains_nocase, params: params!["array", "value", "substringmatch" = Bool(false)] });
    bifs.insert("__bxequalswithcase".to_string(), NativeBif { func: equals_with_case, params: params!["left", "right"] });
    bifs.insert("boxsetisempty".to_string(), NativeBif { func: box_set_is_empty, params: params!["set"] });
    bifs.insert("boxsetequals".to_string(), NativeBif { func: box_set_equals, params: params!["set", "otherset"] });
    bifs.insert("boxsetissubsetof".to_string(), NativeBif { func: box_set_is_subset_of, params: params!["set", "otherset"] });
    bifs.insert("boxsetissupersetof".to_string(), NativeBif { func: box_set_is_superset_of, params: params!["set", "otherset"] });
    bifs.insert("boxsetisdisjointfrom".to_string(), NativeBif { func: box_set_is_disjoint_from, params: params!["set", "otherset"] });
    bifs.insert("boxsetfind".to_string(), NativeBif { func: box_set_find, params: params!["set", "callback"] });

    bifs.insert("boxsetunion".to_string(), NativeBif { func: box_set_union, params: params!["set", "otherset"] });
    bifs.insert("boxsetintersection".to_string(), NativeBif { func: box_set_intersection, params: params!["set", "otherset"] });
    bifs.insert("boxsetdifference".to_string(), NativeBif { func: box_set_difference, params: params!["set", "otherset"] });
    bifs.insert("boxsetsymmetricdifference".to_string(), NativeBif { func: box_set_symmetric_difference, params: params!["set", "otherset"] });

    bifs.insert("boxseteach".to_string(), NativeBif { func: box_set_each, params: params!["set", "callback"] });
    bifs.insert("boxsetevery".to_string(), NativeBif { func: box_set_every, params: params!["set", "callback"] });
    bifs.insert("boxsetsome".to_string(), NativeBif { func: box_set_some, params: params!["set", "callback"] });
    bifs.insert("boxsetnone".to_string(), NativeBif { func: box_set_none, params: params!["set", "callback"] });
    bifs.insert("boxsetfilter".to_string(), NativeBif { func: box_set_filter, params: params!["set", "callback"] });
    bifs.insert("boxsetmap".to_string(), NativeBif { func: box_set_map, params: params!["set", "callback"] });
    bifs.insert("boxsetreject".to_string(), NativeBif { func: box_set_reject, params: params!["set", "callback"] });
    bifs.insert("boxsetreduce".to_string(), NativeBif { func: box_set_reduce, params: params!["set", "callback", "initialvalue"] });

    bifs.insert("boxsettoarray".to_string(), NativeBif { func: box_set_to_array, params: params!["set"] });
    bifs.insert("boxsettolist".to_string(), NativeBif { func: box_set_to_list, params: params!["set", "delimiter" = Str(",")] });
}

fn values_equal(vm: &dyn BxVM, a: BxValue, b: BxValue) -> bool {
    if a.to_bits() == b.to_bits() {
        return true;
    }
    vm.to_string(a) == vm.to_string(b)
}

fn set_contains(vm: &dyn BxVM, set_id: usize, value: BxValue) -> bool {
    let case_sensitive = get_set_metadata(set_id).case_sensitive;
    let len = vm.array_len(set_id);
    for i in 0..len {
        let elem = vm.array_get(set_id, i);
        if if case_sensitive {
            values_equal(vm, elem, value)
        } else {
            vm.to_string(elem).eq_ignore_ascii_case(&vm.to_string(value))
        } {
            return true;
        }
    }
    false
}

fn set_values_match(vm: &dyn BxVM, set_id: usize, left: BxValue, right: BxValue) -> bool {
    if get_set_metadata(set_id).case_sensitive {
        values_equal(vm, left, right)
    } else {
        vm.to_string(left).eq_ignore_ascii_case(&vm.to_string(right))
    }
}

fn array_contains(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("arrayContains() expects 2 arguments".to_string());
    }
    let array_id = get_set_id(args, 0, "arrayContains")?;
    if is_set(array_id) {
        return Ok(BxValue::new_bool(set_contains(vm, array_id, args[1])));
    }
    // Plain arrays compare case-sensitively, like BoxLang's arrayContains.
    Ok(BxValue::new_bool(
        (0..vm.array_len(array_id)).any(|index| vm.values_equal(vm.array_get(array_id, index), args[1], true)),
    ))
}

fn array_contains_nocase(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("arrayContainsNoCase() expects 2 arguments".to_string());
    }
    let array_id = get_set_id(args, 0, "arrayContainsNoCase")?;
    Ok(BxValue::new_bool(
        (0..vm.array_len(array_id)).any(|index| vm.values_equal(vm.array_get(array_id, index), args[1], false)),
    ))
}

/// `__bxequalswithcase( left, right )`: the equality the prelude's case-sensitive searches use, see
/// [`BxVM::values_equal`].
///
/// # Errors
///
/// Fails when it is not given two arguments.
fn equals_with_case(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let [left, right] = args else {
        return Err("__bxequalswithcase() expects 2 arguments".to_string());
    };
    Ok(BxValue::new_bool(vm.values_equal(*left, *right, true)))
}

fn set_add_unique(vm: &mut dyn BxVM, set_id: usize, value: BxValue) {
    if !set_contains(vm, set_id, value) {
        vm.array_push(set_id, value);
    }
}

fn get_set_id(args: &[BxValue], idx: usize, name: &str) -> Result<usize, String> {
    args.get(idx)
        .and_then(|v| v.as_gc_id())
        .ok_or_else(|| format!("{}() expects a set (array) as argument {}", name, idx + 1))
}

fn set_new(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let id = vm.array_new();
    let case_sensitive = args.get(2).map(|value| value.as_bool()).unwrap_or(false);
    let synchronized = args.get(3).map(|value| value.as_bool()).unwrap_or(true);
    register_set_metadata(id, case_sensitive, synchronized);
    let values = args.get(1).and_then(|value| value.as_gc_id()).map(|values_id| {
        if let Some(values) = vm.range_values(values_id) {
            values
        } else {
            (0..vm.array_len(values_id))
                .map(|index| vm.array_get(values_id, index))
                .collect()
        }
    });
    if let Some(values) = values {
        for value in values {
            let already_present = (0..vm.array_len(id)).any(|existing_index| {
                let existing = vm.array_get(id, existing_index);
                if case_sensitive {
                    values_equal(vm, existing, value)
                } else {
                    vm.to_string(existing).eq_ignore_ascii_case(&vm.to_string(value))
                }
            });
            if !already_present {
                vm.array_push(id, value);
            }
        }
    }
    if args
        .first()
        .is_some_and(|value| vm.to_string(*value).eq_ignore_ascii_case("sorted"))
    {
        let mut values = (0..vm.array_len(id)).map(|index| vm.array_get(id, index)).collect::<Vec<_>>();
        values.sort_by(|left, right| {
            if left.is_number() && right.is_number() {
                left.as_number().partial_cmp(&right.as_number()).unwrap_or(std::cmp::Ordering::Equal)
            } else {
                vm.to_string(*left).cmp(&vm.to_string(*right))
            }
        });
        vm.array_clear(id)?;
        for value in values {
            vm.array_push(id, value);
        }
    }
    Ok(BxValue::new_ptr(id))
}

fn set_of(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let id = vm.array_new();
    register_set_metadata(id, false, true);
    for arg in args {
        set_add_unique(vm, id, *arg);
    }
    Ok(BxValue::new_ptr(id))
}

fn list_to_set(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("listToSet() expects 1 argument".to_string());
    }
    let list = vm.to_string(args[0]);
    let delimiter = args.get(1).map(|value| vm.to_string(*value)).unwrap_or_else(|| ",".to_string());
    let values_id = vm.array_new();
    for value in list.split(delimiter.as_str()) {
        let value = BxValue::new_ptr(vm.string_new(value.to_string()));
        vm.array_push(values_id, value);
    }
    let type_value = args
        .get(2)
        .copied()
        .unwrap_or_else(|| BxValue::new_ptr(vm.string_new("default".to_string())));
    let case_sensitive = args.get(3).copied().unwrap_or_else(|| BxValue::new_bool(false));
    set_new(vm, &[type_value, BxValue::new_ptr(values_id), case_sensitive])
}

fn object_to_set(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("objectToSet() expects 1 argument".to_string());
    }
    let src_id = get_set_id(args, 0, "objectToSet")?;
    let result_id = vm.array_new();
    register_set_metadata(result_id, false, true);
    let len = vm.array_len(src_id);
    for i in 0..len {
        let elem = vm.array_get(src_id, i);
        set_add_unique(vm, result_id, elem);
    }
    Ok(BxValue::new_ptr(result_id))
}

fn to_set(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("toSet() expects 1 argument".to_string());
    }
    if let Some(src_id) = args[0].as_gc_id() {
        let result_id = vm.array_new();
        register_set_metadata(result_id, false, true);
        let len = vm.array_len(src_id);
        for i in 0..len {
            let elem = vm.array_get(src_id, i);
            set_add_unique(vm, result_id, elem);
        }
        Ok(BxValue::new_ptr(result_id))
    } else {
        let result_id = vm.array_new();
        register_set_metadata(result_id, false, true);
        set_add_unique(vm, result_id, args[0]);
        Ok(BxValue::new_ptr(result_id))
    }
}

fn struct_key_set(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("structKeySet() expects 1 argument".to_string());
    }
    let struct_id = args[0]
        .as_gc_id()
        .ok_or("structKeySet() expects a struct argument".to_string())?;
    let keys = vm.struct_key_array(struct_id);
    let result_id = vm.array_new();
    register_set_metadata(result_id, vm.struct_is_case_sensitive(struct_id), true);
    for key in keys {
        let s_id = vm.string_new(key);
        set_add_unique(vm, result_id, BxValue::new_ptr(s_id));
    }
    Ok(BxValue::new_ptr(result_id))
}

fn struct_value_set(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("structValueSet() expects 1 argument".to_string());
    }
    let struct_id = args[0]
        .as_gc_id()
        .ok_or("structValueSet() expects a struct argument".to_string())?;
    let keys = vm.struct_key_array(struct_id);
    let result_id = vm.array_new();
    register_set_metadata(result_id, false, true);
    for key in keys {
        let val = vm.struct_get(struct_id, &key);
        set_add_unique(vm, result_id, val);
    }
    Ok(BxValue::new_ptr(result_id))
}

fn box_set_is_case_sensitive(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let id = get_set_id(args, 0, "boxSetIsCaseSensitive")?;
    Ok(BxValue::new_bool(get_set_metadata(id).case_sensitive))
}

fn box_set_is_synchronized(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let id = get_set_id(args, 0, "boxSetIsSynchronized")?;
    Ok(BxValue::new_bool(get_set_metadata(id).synchronized))
}

fn box_set_add(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetAdd() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetAdd")?;
    set_add_unique(vm, set_id, args[1]);
    Ok(args[0])
}

fn box_set_add_all(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetAddAll() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetAddAll")?;
    let coll_id = get_set_id(args, 1, "boxSetAddAll")?;
    let len = vm.array_len(coll_id);
    for i in 0..len {
        let elem = vm.array_get(coll_id, i);
        set_add_unique(vm, set_id, elem);
    }
    Ok(args[0])
}

fn box_set_clear(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("boxSetClear() expects 1 argument".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetClear")?;
    vm.array_clear(set_id)?;
    // The collection comes back, as `arrayClear()` and `structClear()` do in BoxLang.
    Ok(args[0])
}

fn box_set_remove(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetRemove() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetRemove")?;
    let len = vm.array_len(set_id);
    for i in 0..len {
        let elem = vm.array_get(set_id, i);
        if set_values_match(vm, set_id, elem, args[1]) {
            vm.array_delete_at(set_id, i)?;
            break;
        }
    }
    Ok(args[0])
}

fn box_set_remove_all(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetRemoveAll() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetRemoveAll")?;
    let coll_id = get_set_id(args, 1, "boxSetRemoveAll")?;
    let coll_len = vm.array_len(coll_id);
    let mut to_remove: Vec<BxValue> = Vec::new();
    for i in 0..coll_len {
        to_remove.push(vm.array_get(coll_id, i));
    }
    for val in &to_remove {
        let set_len = vm.array_len(set_id);
        for j in 0..set_len {
            let elem = vm.array_get(set_id, j);
            if set_values_match(vm, set_id, elem, *val) {
                vm.array_delete_at(set_id, j)?;
                break;
            }
        }
    }
    Ok(args[0])
}

fn box_set_retain_all(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetRetainAll() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetRetainAll")?;
    let coll_id = get_set_id(args, 1, "boxSetRetainAll")?;
    let mut i = 0;
    while i < vm.array_len(set_id) {
        let elem = vm.array_get(set_id, i);
        if !set_contains(vm, coll_id, elem) {
            vm.array_delete_at(set_id, i)?;
        } else {
            i += 1;
        }
    }
    Ok(args[0])
}

fn box_set_contains(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetContains() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetContains")?;
    Ok(BxValue::new_bool(set_contains(vm, set_id, args[1])))
}

fn box_set_contains_all(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetContainsAll() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetContainsAll")?;
    let coll_id = get_set_id(args, 1, "boxSetContainsAll")?;
    let len = vm.array_len(coll_id);
    for i in 0..len {
        let elem = vm.array_get(coll_id, i);
        if !set_contains(vm, set_id, elem) {
            return Ok(BxValue::new_bool(false));
        }
    }
    Ok(BxValue::new_bool(true))
}

fn box_set_is_empty(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("boxSetIsEmpty() expects 1 argument".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetIsEmpty")?;
    Ok(BxValue::new_bool(vm.array_len(set_id) == 0))
}

fn box_set_equals(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetEquals() expects 2 arguments".to_string());
    }
    let set1_id = get_set_id(args, 0, "boxSetEquals")?;
    let set2_id = get_set_id(args, 1, "boxSetEquals")?;
    let len1 = vm.array_len(set1_id);
    let len2 = vm.array_len(set2_id);
    if len1 != len2 {
        return Ok(BxValue::new_bool(false));
    }
    for i in 0..len1 {
        let elem = vm.array_get(set1_id, i);
        if !set_contains(vm, set2_id, elem) {
            return Ok(BxValue::new_bool(false));
        }
    }
    Ok(BxValue::new_bool(true))
}

fn box_set_is_subset_of(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetIsSubsetOf() expects 2 arguments".to_string());
    }
    let set1_id = get_set_id(args, 0, "boxSetIsSubsetOf")?;
    let set2_id = get_set_id(args, 1, "boxSetIsSubsetOf")?;
    let len = vm.array_len(set1_id);
    for i in 0..len {
        let elem = vm.array_get(set1_id, i);
        if !set_contains(vm, set2_id, elem) {
            return Ok(BxValue::new_bool(false));
        }
    }
    Ok(BxValue::new_bool(true))
}

fn box_set_is_superset_of(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetIsSupersetOf() expects 2 arguments".to_string());
    }
    let reversed = [args[1], args[0]];
    box_set_is_subset_of(vm, &reversed)
}

fn box_set_is_disjoint_from(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetIsDisjointFrom() expects 2 arguments".to_string());
    }
    let set1_id = get_set_id(args, 0, "boxSetIsDisjointFrom")?;
    let set2_id = get_set_id(args, 1, "boxSetIsDisjointFrom")?;
    let len = vm.array_len(set1_id);
    for i in 0..len {
        let elem = vm.array_get(set1_id, i);
        if set_contains(vm, set2_id, elem) {
            return Ok(BxValue::new_bool(false));
        }
    }
    Ok(BxValue::new_bool(true))
}

fn box_set_find(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetFind() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetFind")?;
    let len = vm.array_len(set_id);
    let chunk = vm.current_chunk();
    for i in 0..len {
        let elem = vm.array_get(set_id, i);
        let matches = if args[1].as_gc_id().is_some() && chunk.is_some() {
            vm.call_function_by_value(&args[1], vec![elem], chunk.clone().unwrap())?.as_bool()
        } else {
            set_values_match(vm, set_id, elem, args[1])
        };
        if matches {
            return Ok(elem);
        }
    }
    Ok(BxValue::new_null())
}

fn box_set_union(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetUnion() expects 2 arguments".to_string());
    }
    let set1_id = get_set_id(args, 0, "boxSetUnion")?;
    let set2_id = get_set_id(args, 1, "boxSetUnion")?;
    let result_id = vm.array_new();
    let source = get_set_metadata(set1_id);
    register_set_metadata(result_id, source.case_sensitive, source.synchronized);
    let len1 = vm.array_len(set1_id);
    for i in 0..len1 {
        let elem = vm.array_get(set1_id, i);
        set_add_unique(vm, result_id, elem);
    }
    let len2 = vm.array_len(set2_id);
    for i in 0..len2 {
        let elem = vm.array_get(set2_id, i);
        set_add_unique(vm, result_id, elem);
    }
    Ok(BxValue::new_ptr(result_id))
}

fn box_set_intersection(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetIntersection() expects 2 arguments".to_string());
    }
    let set1_id = get_set_id(args, 0, "boxSetIntersection")?;
    let set2_id = get_set_id(args, 1, "boxSetIntersection")?;
    let result_id = vm.array_new();
    let source = get_set_metadata(set1_id);
    register_set_metadata(result_id, source.case_sensitive, source.synchronized);
    let len = vm.array_len(set1_id);
    for i in 0..len {
        let elem = vm.array_get(set1_id, i);
        if set_contains(vm, set2_id, elem) {
            set_add_unique(vm, result_id, elem);
        }
    }
    Ok(BxValue::new_ptr(result_id))
}

fn box_set_difference(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetDifference() expects 2 arguments".to_string());
    }
    let set1_id = get_set_id(args, 0, "boxSetDifference")?;
    let set2_id = get_set_id(args, 1, "boxSetDifference")?;
    let result_id = vm.array_new();
    let source = get_set_metadata(set1_id);
    register_set_metadata(result_id, source.case_sensitive, source.synchronized);
    let len = vm.array_len(set1_id);
    for i in 0..len {
        let elem = vm.array_get(set1_id, i);
        if !set_contains(vm, set2_id, elem) {
            vm.array_push(result_id, elem);
        }
    }
    Ok(BxValue::new_ptr(result_id))
}

fn box_set_symmetric_difference(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetSymmetricDifference() expects 2 arguments".to_string());
    }
    let set1_id = get_set_id(args, 0, "boxSetSymmetricDifference")?;
    let set2_id = get_set_id(args, 1, "boxSetSymmetricDifference")?;
    let result_id = vm.array_new();
    let source = get_set_metadata(set1_id);
    register_set_metadata(result_id, source.case_sensitive, source.synchronized);
    let len1 = vm.array_len(set1_id);
    for i in 0..len1 {
        let elem = vm.array_get(set1_id, i);
        if !set_contains(vm, set2_id, elem) {
            vm.array_push(result_id, elem);
        }
    }
    let len2 = vm.array_len(set2_id);
    for i in 0..len2 {
        let elem = vm.array_get(set2_id, i);
        if !set_contains(vm, set1_id, elem) {
            vm.array_push(result_id, elem);
        }
    }
    Ok(BxValue::new_ptr(result_id))
}

fn box_set_each(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetEach() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetEach")?;
    let chunk = vm.current_chunk().ok_or("No current chunk")?;
    let len = vm.array_len(set_id);
    for i in 0..len {
        let elem = vm.array_get(set_id, i);
        vm.call_function_by_value(&args[1], vec![elem], chunk.clone())?;
    }
    Ok(BxValue::new_null())
}

fn box_set_every(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetEvery() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetEvery")?;
    let chunk = vm.current_chunk().ok_or("No current chunk")?;
    let len = vm.array_len(set_id);
    for i in 0..len {
        let elem = vm.array_get(set_id, i);
        let r = vm.call_function_by_value(&args[1], vec![elem], chunk.clone())?;
        if !r.as_bool() {
            return Ok(BxValue::new_bool(false));
        }
    }
    Ok(BxValue::new_bool(true))
}

fn box_set_some(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetSome() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetSome")?;
    let chunk = vm.current_chunk().ok_or("No current chunk")?;
    let len = vm.array_len(set_id);
    for i in 0..len {
        let elem = vm.array_get(set_id, i);
        let r = vm.call_function_by_value(&args[1], vec![elem], chunk.clone())?;
        if r.as_bool() {
            return Ok(BxValue::new_bool(true));
        }
    }
    Ok(BxValue::new_bool(false))
}

fn box_set_none(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetNone() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetNone")?;
    let chunk = vm.current_chunk().ok_or("No current chunk")?;
    let len = vm.array_len(set_id);
    for i in 0..len {
        let elem = vm.array_get(set_id, i);
        let r = vm.call_function_by_value(&args[1], vec![elem], chunk.clone())?;
        if r.as_bool() {
            return Ok(BxValue::new_bool(false));
        }
    }
    Ok(BxValue::new_bool(true))
}

fn box_set_filter(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetFilter() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetFilter")?;
    let chunk = vm.current_chunk().ok_or("No current chunk")?;
    let result_id = vm.array_new();
    let source = get_set_metadata(set_id);
    register_set_metadata(result_id, source.case_sensitive, source.synchronized);
    let len = vm.array_len(set_id);
    for i in 0..len {
        let elem = vm.array_get(set_id, i);
        let r = vm.call_function_by_value(&args[1], vec![elem], chunk.clone())?;
        if r.as_bool() {
            vm.array_push(result_id, elem);
        }
    }
    Ok(BxValue::new_ptr(result_id))
}

fn box_set_map(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetMap() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetMap")?;
    let chunk = vm.current_chunk().ok_or("No current chunk")?;
    let result_id = vm.array_new();
    let source = get_set_metadata(set_id);
    register_set_metadata(result_id, source.case_sensitive, source.synchronized);
    let len = vm.array_len(set_id);
    for i in 0..len {
        let elem = vm.array_get(set_id, i);
        let mapped = vm.call_function_by_value(&args[1], vec![elem], chunk.clone())?;
        set_add_unique(vm, result_id, mapped);
    }
    Ok(BxValue::new_ptr(result_id))
}

fn box_set_reject(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("boxSetReject() expects 2 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetReject")?;
    let chunk = vm.current_chunk().ok_or("No current chunk")?;
    let result_id = vm.array_new();
    let source = get_set_metadata(set_id);
    register_set_metadata(result_id, source.case_sensitive, source.synchronized);
    let len = vm.array_len(set_id);
    for i in 0..len {
        let elem = vm.array_get(set_id, i);
        let r = vm.call_function_by_value(&args[1], vec![elem], chunk.clone())?;
        if !r.as_bool() {
            vm.array_push(result_id, elem);
        }
    }
    Ok(BxValue::new_ptr(result_id))
}

fn box_set_reduce(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("boxSetReduce() expects 3 arguments".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetReduce")?;
    let chunk = vm.current_chunk().ok_or("No current chunk")?;
    let mut acc = args[2];
    let len = vm.array_len(set_id);
    for i in 0..len {
        let elem = vm.array_get(set_id, i);
        acc = vm.call_function_by_value(&args[1], vec![acc, elem], chunk.clone())?;
    }
    Ok(acc)
}

fn box_set_to_array(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("boxSetToArray() expects 1 argument".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetToArray")?;
    let result_id = vm.array_new();
    for index in 0..vm.array_len(set_id) {
        let value = vm.array_get(set_id, index);
        vm.array_push(result_id, value);
    }
    Ok(BxValue::new_ptr(result_id))
}

fn box_set_to_list(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("boxSetToList() expects at least 1 argument".to_string());
    }
    let set_id = get_set_id(args, 0, "boxSetToList")?;
    let delim = if args.len() > 1 {
        vm.to_string(args[1])
    } else {
        ",".to_string()
    };
    let len = vm.array_len(set_id);
    let mut parts: Vec<String> = Vec::with_capacity(len);
    for i in 0..len {
        let elem = vm.array_get(set_id, i);
        parts.push(vm.to_string(elem));
    }
    let result = parts.join(&delim);
    let s_id = vm.string_new(result);
    Ok(BxValue::new_ptr(s_id))
}
