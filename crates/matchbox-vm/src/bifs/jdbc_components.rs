//! The `bx:query`, `bx:queryParam` and `bx:dbInfo` components.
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
    ["query", "queryparam", "dbinfo"].iter().any(|builtin| name.eq_ignore_ascii_case(builtin))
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
    } else if name.eq_ignore_ascii_case("dbinfo") {
        db_info(vm, id)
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

/// The values `type` accepts, in the order BoxLang lists them in its message.
const INFO_TYPES: [&str; 7] = ["procedures", "version", "columns", "index", "foreignkeys", "dbnames", "tables"];

/// The table types `filter` accepts.
const TABLE_TYPES: [&str; 4] = ["GLOBAL TEMPORARY", "SYSTEM TABLE", "TABLE", "VIEW"];

/// Raises a typed exception and returns its message as the error.
fn raise(vm: &mut dyn BxVM, exception: &str, message: String) -> String {
    let _ = vm.raise_typed_exception(exception, &message, "");
    message
}

/// `bx:dbInfo`: asks the driver of the datasource for its metadata and stores the query in the variable `name`.
fn db_info(vm: &mut dyn BxVM, id: usize) -> Result<(), String> {
    use crate::datasource::traits::{InfoKind, InfoRequest};
    let text = |vm: &mut dyn BxVM, key: &str| attribute(vm, id, key).map(|value| vm.to_string(value)).filter(|value| !value.is_empty());
    let kind_text = text(vm, "type").unwrap_or_default().to_ascii_lowercase();
    let kind = match kind_text.as_str() {
        "dbnames" => InfoKind::DbNames,
        "tables" => InfoKind::Tables,
        "columns" => InfoKind::Columns,
        "foreignkeys" => InfoKind::ForeignKeys,
        "index" => InfoKind::Index,
        "procedures" => InfoKind::Procedures,
        "version" => InfoKind::Version,
        _ => {
            let message = format!("Input [type] for component [DBInfo] must be one of the following values: {}", INFO_TYPES.join(", "));
            return Err(raise(vm, "BoxValidationException", message));
        }
    };
    let table = text(vm, "table");
    if matches!(kind, InfoKind::Columns | InfoKind::ForeignKeys | InfoKind::Index) && table.is_none() {
        let message = "Input [type] for component [DBInfo] requires the following records to be present: table".to_string();
        return Err(raise(vm, "BoxValidationException", message));
    }
    let filter = text(vm, "filter");
    if let Some(filter) = filter.as_deref().filter(|filter| !TABLE_TYPES.contains(filter)) {
        let message = format!("Invalid [dbinfo] type=table filter [{filter}]. Supported table types are {}.", TABLE_TYPES.join(", "));
        return Err(raise(vm, "BoxValidationException", message));
    }
    let datasource = text(vm, "datasource").unwrap_or_else(|| "default".to_string());
    let Some(driver) = crate::datasource::registry::get(&datasource) else {
        let message = format!(
            "Datasource with name [{datasource}] not found in the application or globally. Registered datasources are: [{}]",
            crate::datasource::registry::names().join(", ")
        );
        return Err(raise(vm, "database", message));
    };
    let request = InfoRequest { kind, table, pattern: text(vm, "pattern"), filter, dbname: text(vm, "dbname") };
    let result = driver.database_info(&request).map_err(|message| raise(vm, "database", message))?;
    let query = crate::datasource::BxQuery::from_result(result);
    let value = BxValue::new_ptr(vm.native_object_new(std::rc::Rc::new(std::cell::RefCell::new(query))));
    if let Some(name) = text(vm, "name") {
        super::cache_component::set_variable(vm, &name, value)?;
    }
    Ok(())
}
