//! The `bx:query` and `bx:queryParam` components.
//!
//! `bx:query` is `queryExecute()` for templates: the SQL is what its body writes, and every `bx:queryParam` in
//! the body writes a `?` (or several, for a list) and adds its value to the parameters. The attributes are the
//! options of `queryExecute()`, so both syntaxes share one implementation.

use crate::types::{BxVM, BxValue};

/// The global that holds the parameters of the `bx:query` being run, an array.
const PARAMETERS: &str = "__mb_query_parameters";

/// The attributes of `bx:query` that are options of `queryExecute()`, which receives them under the same names.
const OPTIONS: [&str; 15] = [
    "datasource",
    "returnType",
    "columnKey",
    "transformer",
    "dbtype",
    "username",
    "password",
    "maxRows",
    "timeout",
    "cache",
    "cacheTimeout",
    "cacheLastAccessTimeout",
    "cacheKey",
    "cacheProvider",
    "result",
];

/// Whether `name` is a component this module implements.
pub fn is_builtin(name: &str) -> bool {
    name.eq_ignore_ascii_case("query") || name.eq_ignore_ascii_case("queryparam")
}

/// Runs the component `name` (see [`is_builtin`]).
///
/// # Errors
///
/// Fails when the SQL cannot run (as `queryExecute()` does) or a `bx:queryParam` is outside a `bx:query`.
pub fn run(vm: &mut dyn BxVM, name: &str, attributes: BxValue, body: BxValue) -> Result<(), String> {
    let id = attributes.as_gc_id().ok_or("Component attributes must be a struct")?;
    if name.eq_ignore_ascii_case("queryparam") {
        query_param(vm, id)
    } else {
        query(vm, id, body)
    }
}

/// An attribute that was given and is not null, found ignoring case.
fn attribute(vm: &dyn BxVM, id: usize, name: &str) -> Option<BxValue> {
    let key = vm.struct_key_array(id).into_iter().find(|key| key.eq_ignore_ascii_case(name))?;
    Some(vm.struct_get(id, &key)).filter(|value| !value.is_null())
}

/// `bx:query`: runs the body to get the SQL and the parameters, runs `queryExecute()`, and stores the
/// result in the variable `name` names.
fn query(vm: &mut dyn BxVM, id: usize, body: BxValue) -> Result<(), String> {
    let parameters = vm.array_new();
    let previous = vm.get_global_value(PARAMETERS);
    vm.insert_global(PARAMETERS.to_string(), BxValue::new_ptr(parameters));
    let sql = super::cache_component::process_body(vm, body);
    vm.insert_global(PARAMETERS.to_string(), previous.unwrap_or_else(BxValue::new_null));
    let sql = sql?;

    let options = vm.struct_new();
    for option in OPTIONS {
        if let Some(value) = attribute(vm, id, option) {
            vm.struct_set(options, option, value);
        }
    }
    let sql_value = BxValue::new_ptr(vm.string_new(sql.trim().to_string()));
    let result = super::datasource::query_execute(vm, &[sql_value, BxValue::new_ptr(parameters), BxValue::new_ptr(options)])?;
    if let Some(name) = attribute(vm, id, "name") {
        let name = vm.to_string(name);
        super::cache_component::set_variable(vm, &name, result)?;
    }
    Ok(())
}

/// `bx:queryParam`: writes a `?` and adds the parameter to those of the `bx:query` around it. `queryExecute()`
/// expands a `list` parameter into one placeholder for each item.
fn query_param(vm: &mut dyn BxVM, id: usize) -> Result<(), String> {
    let parameters = vm
        .get_global_value(PARAMETERS)
        .and_then(|value| value.as_gc_id())
        .ok_or("The queryParam component must be used inside a query component")?;
    let parameter = vm.struct_new();
    for key in ["value", "sqltype", "maxLength", "scale", "null", "list", "separator"] {
        if let Some(value) = attribute(vm, id, key) {
            vm.struct_set(parameter, key, value);
        }
    }
    vm.array_push(parameters, BxValue::new_ptr(parameter));
    vm.write_output("?");
    Ok(())
}
