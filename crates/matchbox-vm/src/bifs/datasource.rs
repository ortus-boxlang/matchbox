#[cfg(feature = "bif-datasource")]
use crate::types::{BxVM, BxValue};

#[cfg(feature = "bif-datasource")]
use crate::datasource::traits::{
    DatasourceConfig, QueryColumn, QueryColumnType, QueryParam, SqlValue,
};
#[cfg(feature = "bif-datasource")]
use crate::datasource::{BxQuery, bx_to_sql, registry, sql_to_bx};
#[cfg(all(
    feature = "bif-datasource",
    feature = "qoq",
    not(target_arch = "wasm32")
))]
use crate::qoq;
#[cfg(feature = "bif-datasource")]
use std::cell::RefCell;
#[cfg(all(feature = "bif-datasource", feature = "qoq", not(target_arch = "wasm32")))]
use std::collections::HashMap;
#[cfg(feature = "bif-datasource")]
use std::rc::Rc;
#[cfg(all(feature = "bif-datasource", feature = "qoq", not(target_arch = "wasm32")))]
use std::sync::{Mutex, OnceLock};
#[cfg(feature = "bif-datasource")]
use std::time::Instant;

#[cfg(feature = "bif-datasource")]

// ─── datasourceRegister ──────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn datasource_register(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("datasourceRegister() expects 2 arguments: (name, configStruct)".to_string());
    }
    let name = vm.to_string(args[0]);
    let cfg_id = args[1]
        .as_gc_id()
        .ok_or_else(|| "datasourceRegister() second argument must be a struct".to_string())?;
    register_from_struct(vm, &name, cfg_id)
}

/// Registers the datasources an application declares in `this.datasources`, a struct of datasource
/// settings keyed by name. Nothing happens when the application declares none.
///
/// # Errors
///
/// Fails when `datasources` is not a struct of structs, or a datasource cannot be registered.
#[cfg(feature = "bif-datasource")]
pub fn application_datasources_start(vm: &mut dyn BxVM, datasources: Option<BxValue>) -> Result<(), String> {
    for (name, id) in declared_datasources(vm, datasources)? {
        register_from_struct(vm, &name, id)?;
    }
    Ok(())
}

/// Makes the datasource named by an application's `this.datasource` the default one, the one a query uses when
/// it names none. The setting is the name of a datasource that is already registered, or a struct that defines
/// one inline. A blank setting changes nothing.
///
/// # Errors
///
/// Fails when the name is not a registered datasource, or the inline definition cannot be registered.
#[cfg(feature = "bif-datasource")]
pub fn application_default_datasource(vm: &mut dyn BxVM, setting: Option<BxValue>) -> Result<(), String> {
    let Some(setting) = setting.filter(|value| !value.is_null()) else { return Ok(()) };
    if vm.is_struct_value(setting) {
        let id = setting.as_gc_id().ok_or("The application's datasource setting must be a name or a struct")?;
        return register_from_struct(vm, DEFAULT_DATASOURCE, id).map(|_| ());
    }
    let name = vm.to_string(setting);
    if name.trim().is_empty() {
        return Ok(());
    }
    let not_found = || format!("Datasource with name [{name}] not found. Use datasourceRegister() first.");
    let driver = registry::get(&name).ok_or_else(not_found)?;
    let config = registry::config(&name).ok_or_else(not_found)?;
    registry::register(DEFAULT_DATASOURCE, driver, config);
    Ok(())
}

/// Forgets the default datasource an application set with [`application_default_datasource`].
#[cfg(feature = "bif-datasource")]
pub fn application_default_datasource_end(vm: &dyn BxVM, setting: Option<BxValue>) {
    if setting.is_some_and(|value| !value.is_null() && (vm.is_struct_value(value) || !vm.to_string(value).trim().is_empty())) {
        registry::unregister(DEFAULT_DATASOURCE);
    }
}

/// The name a query without a `datasource` option uses.
#[cfg(feature = "bif-datasource")]
const DEFAULT_DATASOURCE: &str = "default";

/// Unregisters the datasources an application declared.
///
/// # Errors
///
/// Fails when `datasources` is not a struct of structs.
#[cfg(feature = "bif-datasource")]
pub fn application_datasources_end(vm: &mut dyn BxVM, datasources: Option<BxValue>) -> Result<(), String> {
    for (name, _) in declared_datasources(vm, datasources)? {
        registry::unregister(&name);
    }
    Ok(())
}

/// The names and settings ids of a `datasources` setting.
#[cfg(feature = "bif-datasource")]
fn declared_datasources(vm: &dyn BxVM, datasources: Option<BxValue>) -> Result<Vec<(String, usize)>, String> {
    let Some(datasources) = datasources.filter(|d| !d.is_null()) else { return Ok(Vec::new()) };
    let id = datasources
        .as_gc_id()
        .filter(|_| vm.is_struct_value(datasources))
        .ok_or("The application's datasources setting must be a struct")?;
    let mut declared = Vec::new();
    for name in vm.struct_key_array(id) {
        let definition = vm.struct_get(id, &name);
        let def_id = definition
            .as_gc_id()
            .filter(|_| vm.is_struct_value(definition))
            .ok_or_else(|| format!("The definition of the datasource [{name}] must be a struct"))?;
        declared.push((name, def_id));
    }
    Ok(declared)
}

/// The datasource settings every driver shares, which are not driver specific properties.
#[cfg(feature = "bif-datasource")]
const KNOWN_DATASOURCE_KEYS: [&str; 7] = ["driver", "host", "port", "database", "username", "password", "maxconnections"];

/// Builds a driver from a settings struct and registers it under `name`.
#[cfg(feature = "bif-datasource")]
fn register_from_struct(vm: &mut dyn BxVM, name: &str, cfg_id: usize) -> Result<BxValue, String> {
    let name = name.to_string();
    let config = DatasourceConfig {
        driver: vm.to_string(vm.struct_get(cfg_id, "driver")),
        host: vm.to_string(vm.struct_get(cfg_id, "host")),
        port: {
            let v = vm.struct_get(cfg_id, "port");
            if v.is_number() {
                v.as_number() as u16
            } else {
                0
            }
        },
        database: vm.to_string(vm.struct_get(cfg_id, "database")),
        username: vm.to_string(vm.struct_get(cfg_id, "username")),
        password: vm.to_string(vm.struct_get(cfg_id, "password")),
        max_connections: {
            let v = vm.struct_get(cfg_id, "maxConnections");
            if v.is_number() {
                v.as_number() as u32
            } else {
                10
            }
        },
        properties: vm
            .struct_key_array(cfg_id)
            .into_iter()
            .filter(|key| !KNOWN_DATASOURCE_KEYS.contains(&key.to_lowercase().as_str()))
            .map(|key| {
                let value = vm.to_string(vm.struct_get(cfg_id, &key));
                (key, value)
            })
            .collect(),
    };

    let driver = crate::datasource::drivers::create(&config).map_err(|e| format!("Failed to create datasource '{name}': {e}"))?;
    registry::register(&name, driver, config);
    Ok(BxValue::new_bool(true))
}

#[cfg(feature = "bif-datasource")]
pub fn datasource_unregister(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("datasourceUnregister() expects a datasource name".to_string());
    }
    registry::unregister(&vm.to_string(args[0]));
    Ok(BxValue::new_bool(true))
}

// ─── queryExecute ────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_execute(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err(
            "queryExecute() expects at least 1 argument: (sql [, params [, options]])".to_string(),
        );
    }
    let mut raw_sql = vm.to_string(args[0]);
    let mut bindings_arg = args.get(1).copied().filter(|value| !value.is_null());
    let mut options_arg_in = args.get(2).copied().filter(|value| !value.is_null());
    if vm.has_interceptors("onQueryBuild") {
        let sql_value = BxValue::new_ptr(vm.string_new(raw_sql.clone()));
        let bindings = match bindings_arg {
            Some(bindings) => bindings,
            None => BxValue::new_ptr(vm.array_new()),
        };
        let options = match options_arg_in {
            Some(options) => options,
            None => BxValue::new_ptr(vm.struct_new()),
        };
        let build_datasource = options
            .as_gc_id()
            .filter(|_| vm.is_struct_value(options))
            .map(|id| vm.struct_get(id, "datasource"))
            .filter(|value| !value.is_null())
            .map_or_else(|| "default".to_string(), |value| vm.to_string(value));
        let context = crate::datasource::events::context_object(vm);
        // BoxLang announces the event while the pending query is still being built: it has no SQL yet.
        let pending = pending_for_event(vm, "", &[], None, &build_datasource);
        let fields = [
            ("sql", sql_value),
            ("bindings", bindings),
            ("options", options),
            ("context", context),
            ("pendingQuery", pending),
        ];
        // A listener may rewrite the SQL, the bindings and the options.
        if let Some(data) = announce_query_event(vm, "onQueryBuild", &fields)? {
            let rewritten = vm.struct_get(data, "sql");
            if !rewritten.is_null() {
                raw_sql = vm.to_string(rewritten);
            }
            bindings_arg = Some(vm.struct_get(data, "bindings")).filter(|value| !value.is_null());
            options_arg_in = Some(vm.struct_get(data, "options")).filter(|value| !value.is_null());
        }
    }

    let (sql, params) = if let Some(bindings) = bindings_arg {
        // BoxLang reports a parameter that cannot be bound as a `database` exception.
        match expand_query_parameters(vm, &raw_sql, bindings) {
            Ok(expanded) => expanded,
            Err(error) => {
                let _ = vm.raise_typed_exception("database", &error, "");
                return Err(error);
            }
        }
    } else {
        (raw_sql, vec![])
    };
    // `this.queryOptions` of the application are the defaults of the options of this call.
    let options_arg = merge_query_options(vm, options_arg_in);
    let (
        datasource_name,
        return_type,
        db_type,
        column_key,
        result_name,
        max_rows,
        cache_enabled,
        cache_key,
        cache_timeout,
        cache_provider,
        cache_last_access_timeout,
        transformer,
    ) = if let Some(options_arg) = options_arg {
        if let Some(opts_id) = options_arg.as_gc_id() {
            let ds = {
                let v = vm.struct_get(opts_id, "datasource");
                if v.is_null() {
                    "default".to_string()
                } else {
                    vm.to_string(v)
                }
            };
            let rt = {
                let v = vm.struct_get(opts_id, "returnType");
                if v.is_null() {
                    "query".to_string()
                } else {
                    vm.to_string(v).to_lowercase()
                }
            };
            let dbt = {
                let v = vm.struct_get(opts_id, "dbtype");
                if v.is_null() {
                    String::new()
                } else {
                    vm.to_string(v).to_lowercase()
                }
            };
            let ck = {
                let value = vm.struct_get(opts_id, "columnKey");
                if value.is_null() {
                    None
                } else {
                    Some(vm.to_string(value))
                }
            };
            let result = {
                let value = vm.struct_get(opts_id, "result");
                if value.is_null() {
                    None
                } else {
                    Some(vm.to_string(value))
                }
            };
            // A number, or text that reads as one (a tag attribute is text). 0 and below mean no limit, as in BoxLang.
            let max_rows = ["maxRows", "maxrows"]
                .iter()
                .map(|key| vm.struct_get(opts_id, key))
                .filter_map(|value| if value.is_number() { Some(value.as_number()) } else if vm.is_string_value(value) { vm.to_string(value).trim().parse::<f64>().ok() } else { None })
                .next()
                .filter(|rows| *rows > 0.0)
                .map(|rows| rows as usize);
            let cache_enabled = vm.struct_get(opts_id, "cache").as_bool();
            let cache_key = {
                let value = vm.struct_get(opts_id, "cacheKey");
                if value.is_null() {
                    None
                } else {
                    Some(vm.to_string(value))
                }
            };
            // A duration (`createTimeSpan()`), or a number of seconds.
            let cache_timeout = {
                let value = vm.struct_get(opts_id, "cacheTimeout");
                super::duration::seconds_of(vm, value)
            };
            let cache_provider = {
                let value = vm.struct_get(opts_id, "cacheProvider");
                if value.is_null() {
                    None
                } else {
                    Some(vm.to_string(value))
                }
            };
            let cache_last_access_timeout = {
                let value = vm.struct_get(opts_id, "cacheLastAccessTimeout");
                super::duration::seconds_of(vm, value)
            };
            let transformer = {
                let value = vm.struct_get(opts_id, "transformer");
                if value.is_null() { None } else { Some(value) }
            };
            (
                ds,
                rt,
                dbt,
                ck,
                result,
                max_rows,
                cache_enabled,
                cache_key,
                cache_timeout,
                cache_provider,
                cache_last_access_timeout,
                transformer,
            )
        } else {
            (
                "default".to_string(),
                "query".to_string(),
                String::new(),
                None,
                None,
                None,
                false,
                None,
                None,
                None,
                None,
                None,
            )
        }
    } else {
        (
            "default".to_string(),
            "query".to_string(),
            String::new(),
            None,
            None,
            None,
            false,
            None,
            None,
            None,
            None,
            None,
        )
    };

    let is_qoq = db_type == "query";
    let (statement_timeout, username, password) = call_settings(vm, options_arg);
    let driver = if is_qoq {
        None
    } else {
        // `username` and `password` connect this call as another user, when the datasource has users.
        let found = match username.as_deref() {
            Some(user) => registry::get_with_credentials(&datasource_name, user, password.as_deref().unwrap_or(""))
                .map_err(|e| {
                    let _ = vm.raise_typed_exception("database", &e, "");
                    e
                })?,
            None => registry::get(&datasource_name),
        };
        match found {
            Some(driver) => Some(driver),
            None => {
                let message = if datasource_name.eq_ignore_ascii_case("default") {
                    "No default datasource is registered. Use datasourceRegister() first.".to_string()
                } else {
                    format!("Datasource with name [{}] not found. Use datasourceRegister() first.", datasource_name)
                };
                // BoxLang reports a datasource it does not know as a `database` exception.
                let _ = vm.raise_typed_exception("database", &message, "");
                return Err(message);
            }
        }
    };

    // Inside a `transaction { }` block a query on the transaction's datasource runs on its connection.
    let in_transaction = !is_qoq && username.is_none() && super::transaction::attach(vm, &datasource_name)?;

    // BoxLang names the entry after the statement, the values and the datasource when the call names no key.
    let cache_key = cache_key.unwrap_or_else(|| default_cache_key(&sql, &params, &datasource_name, username.as_deref(), password.as_deref()));
    // A negative timeout removes the entry and runs the statement uncached.
    let cache_expired = cache_timeout.is_some_and(|timeout| timeout < 0.0);
    let cacheable = cache_enabled && !cache_expired;
    let query_cache = if cache_enabled { Some(super::cache::query_cache_name(vm, cache_provider.as_deref())?) } else { None };
    if cache_expired && let Some(cache) = query_cache.as_deref() {
        super::cache::query_cache_clear(vm, cache, &cache_key)?;
    }
    let mut cached = false;
    let started = Instant::now();
    // The early check BoxLang makes before it asks for a connection: a hit, or the first of two misses.
    let mut early_hit = match query_cache.as_deref().filter(|_| cacheable) {
        Some(cache) => super::cache::query_cache_get(vm, cache, &cache_key)?,
        None => None,
    };
    let will_hit_cache = early_hit.is_some();
    if vm.has_interceptors("preQueryExecute") {
        let sql_value = BxValue::new_ptr(vm.string_new(sql.clone()));
        let bindings = bindings_array(vm, &params);
        let dbtype = BxValue::new_ptr(vm.string_new(db_type.clone()));
        let context = crate::datasource::events::context_object(vm);
        let pending = pending_for_event(vm, &sql, &params, Some(cache_key.as_str()), &datasource_name);
        let fields = [
            ("sql", sql_value),
            ("bindings", bindings),
            ("cached", BxValue::new_bool(will_hit_cache)),
            ("dbtype", dbtype),
            ("context", context),
            ("pendingQuery", pending),
        ];
        announce_query_event(vm, "preQueryExecute", &fields)?;
    }
    let executed = (|| -> Result<crate::datasource::traits::QueryResult, String> {
    let result = if let Some(hit) = early_hit.take() {
        cached = true;
        hit
    } else if let Some(cache) = query_cache.as_deref().filter(|_| cacheable) {
        // BoxLang reads the key again once it has a connection, so a first run counts two misses.
        match super::cache::query_cache_get(vm, cache, &cache_key)? {
            Some(hit) => {
                cached = true;
                hit
            }
            None => {
                let result = run_statement(vm, driver.as_ref(), in_transaction, &sql, &params, statement_timeout)?;
                let seconds = |value: Option<f64>| value.map(|v| v as i64);
                super::cache::query_cache_set(vm, cache, &cache_key, &result, seconds(cache_timeout), seconds(cache_last_access_timeout))?;
                result
            }
        }
    } else {
        run_statement(vm, driver.as_ref(), in_transaction, &sql, &params, statement_timeout)?
    };
    Ok(result)
    })();
    let result = match executed {
        Ok(result) => result,
        Err(error) => {
            if vm.has_interceptors("onQueryExecuteError") {
                let exception = vm.struct_new();
                for (key, value) in [("message", error.clone()), ("type", "Application".to_string()), ("detail", String::new())] {
                    let value = BxValue::new_ptr(vm.string_new(value));
                    vm.struct_set(exception, key, value);
                }
                let context = crate::datasource::events::context_object(vm);
                let pending = pending_for_event(vm, &sql, &params, Some(cache_key.as_str()), &datasource_name);
                let fields = [
                    ("exception", BxValue::new_ptr(exception)),
                    ("executionTime", BxValue::new_number(started.elapsed().as_secs_f64() * 1000.0)),
                    ("context", context),
                    ("pendingQuery", pending),
                ];
                // BoxLang rethrows the original error even when a listener fails.
                let _ = announce_query_event(vm, "onQueryExecuteError", &fields);
            }
            // BoxLang throws a failed statement as a `database` exception, and a failed query of queries as `Application`.
            let _ = vm.raise_typed_exception(if is_qoq { "Application" } else { "database" }, &error, "");
            return Err(error);
        }
    };
    let post_data = if vm.has_interceptors("postQueryExecute") {
        let mut copy = BxQuery::from_result(result.clone());
        if let Some(max_rows) = max_rows {
            let row_count = copy.record_count.min(max_rows);
            for column in &mut copy.data {
                column.truncate(row_count);
            }
            copy.record_count = row_count;
        }
        Some(vm.native_object_new(Rc::new(RefCell::new(copy))))
    } else {
        None
    };
    let update_count = result.update_count;
    let generated_key = result.generated_key.clone();
    let result_for_event = post_data.is_some().then(|| result.clone());
    let mut query = BxQuery::from_result(result);
    if let Some(max_rows) = max_rows {
        let row_count = query.record_count.min(max_rows);
        for column in &mut query.data {
            column.truncate(row_count);
        }
        query.record_count = row_count;
    }
    let metadata = if result_name.is_some() || transformer.is_some() || post_data.is_some() {
        let details = crate::datasource::events::ResultDetails {
            sql: sql.clone(),
            params: params.clone(),
            columns: query.columns.clone(),
            // BoxLang reports 0 here for a query of queries.
            record_count: if is_qoq { 0 } else { query.record_count },
            cached,
            cache_key: Some(cache_key.clone()),
            cache_provider: query_cache.clone().filter(|_| cached),
            cache_timeout,
            cache_last_access_timeout,
            datasource: datasource_name.clone(),
            update_count,
            generated_key,
        };
        let metadata = query_result_metadata(vm, &details);
        if let Some(result_name) = result_name {
            vm.insert_global(result_name, BxValue::new_ptr(metadata));
        }
        if let Some(data) = post_data {
            let rendered_sql = vm.struct_get(metadata, "sql");
            let bindings = bindings_array(vm, &params);
            let context = crate::datasource::events::context_object(vm);
            let pending = pending_for_event(vm, &sql, &params, Some(cache_key.as_str()), &datasource_name);
            let executed_query = crate::datasource::events::executed_query_object(
                vm,
                crate::datasource::events::ExecutedQuery::new(details.clone(), result_for_event.unwrap_or_default()),
            );
            let fields = [
                ("sql", rendered_sql),
                ("bindings", bindings),
                ("context", context),
                ("data", BxValue::new_ptr(data)),
                ("executedQuery", executed_query),
                ("executionTime", BxValue::new_number(if cached { 0.0 } else { started.elapsed().as_secs_f64() * 1000.0 })),
                ("pendingQuery", pending),
                ("result", BxValue::new_ptr(metadata)),
            ];
            announce_query_event(vm, "postQueryExecute", &fields)?;
        }
        Some(metadata)
    } else {
        None
    };

    if let Some(transformer) = transformer {
        let transformer = registered_query_transformer(vm, transformer);
        if vm.is_string_value(transformer) {
            return Err(format!(
                "Query transformer '{}' not found in this.queryTransformers.",
                vm.to_string(transformer)
            ));
        }
        let query_id = vm.native_object_new(Rc::new(RefCell::new(query)));
        let metadata =
            metadata.ok_or_else(|| "Query transformer metadata was not created".to_string())?;
        let chunk = vm
            .current_chunk()
            .ok_or_else(|| "Query transformer requires an active execution chunk".to_string())?;
        let transformer_args = vec![BxValue::new_ptr(query_id), BxValue::new_ptr(metadata)];
        return match vm.call_function_by_value(&transformer, transformer_args.clone(), chunk) {
            Err(error) if error.contains("not a callable function") => vm.call_method_by_value(
                transformer,
                "transform",
                transformer_args,
                vm.current_chunk().ok_or_else(|| {
                    "Query transformer requires an active execution chunk".to_string()
                })?,
            ),
            result => result,
        };
    }

    match return_type.as_str() {
        "array" => query_result_to_array(vm, query),
        "struct" => query_result_to_struct(vm, query, column_key.as_deref()),
        "query" => {
            let id = vm.native_object_new(Rc::new(RefCell::new(query)));
            Ok(BxValue::new_ptr(id))
        }
        other => Err(format!("Unknown return type: {}", other)),
    }
}

/// Runs one statement: on `driver`, or as a query of queries when there is no driver (`dbtype: "query"`).
///
/// # Errors
/// Fails with the driver's error, or with the query of queries error (also when the build has no `qoq` feature).
#[cfg(feature = "bif-datasource")]
fn run_statement(
    vm: &dyn BxVM,
    driver: Option<&std::sync::Arc<dyn crate::datasource::traits::DbDriver>>,
    in_transaction: bool,
    sql: &str,
    params: &[QueryParam],
    timeout: Option<std::time::Duration>,
) -> Result<crate::datasource::traits::QueryResult, String> {
    match driver {
        Some(_) if in_transaction => super::transaction::execute(sql, params, timeout),
        Some(driver) => execute_with_timeout(driver.as_ref(), sql, params, timeout),
        None => execute_qoq(vm, sql, params),
    }
}

/// The `timeout`, `username` and `password` options of a call. A `timeout` of 0 or less is no limit, and a
/// `username` that is empty is none, as in BoxLang.
#[cfg(feature = "bif-datasource")]
fn call_settings(vm: &mut dyn BxVM, options: Option<BxValue>) -> (Option<std::time::Duration>, Option<String>, Option<String>) {
    let Some(id) = options.and_then(|o| o.as_gc_id()) else { return (None, None, None) };
    let timeout = vm.struct_get(id, "timeout");
    let timeout = (timeout.is_number() && timeout.as_number() > 0.0).then(|| std::time::Duration::from_secs_f64(timeout.as_number()));
    let text = |vm: &mut dyn BxVM, key: &str| {
        let value = vm.struct_get(id, key);
        (!value.is_null()).then(|| vm.to_string(value)).filter(|v| !v.is_empty())
    };
    let username = text(vm, "username");
    let password = text(vm, "password");
    (timeout, username, password)
}

/// Runs one statement, giving up after `timeout` when there is one.
///
/// A driver that reads the timeout itself (SQLite: a busy timeout) gets it as that. For the others a
/// watchdog thread waits for the time to pass and then asks the driver to cancel the statement, which
/// makes the statement fail. The call fails with a timeout error when the watchdog fired, even for a
/// driver that cannot cancel and so ran to the end.
///
/// # Errors
///
/// Fails with the driver's error, or the timeout error.
#[cfg(feature = "bif-datasource")]
fn execute_with_timeout(
    driver: &dyn crate::datasource::traits::DbDriver,
    sql: &str,
    params: &[QueryParam],
    timeout: Option<std::time::Duration>,
) -> Result<crate::datasource::traits::QueryResult, String> {
    let Some(timeout) = timeout else { return driver.execute(sql, params) };
    let mut conn = driver.connect()?;
    if conn.set_query_timeout(timeout) {
        return conn.execute(sql, params);
    }
    run_on_connection_with_timeout(conn.as_mut(), sql, params, timeout)
}

/// Runs a statement on `conn` with a watchdog that cancels it after `timeout`. See [`execute_with_timeout`].
///
/// # Errors
///
/// Fails with the connection's error, or the timeout error.
#[cfg(feature = "bif-datasource")]
pub(crate) fn run_on_connection_with_timeout(
    conn: &mut dyn crate::datasource::traits::DbConnection,
    sql: &str,
    params: &[QueryParam],
    timeout: std::time::Duration,
) -> Result<crate::datasource::traits::QueryResult, String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    let cancel = conn.canceller();
    let fired = Arc::new(AtomicBool::new(false));
    let (done, waiting) = mpsc::channel::<()>();
    let watchdog = {
        let fired = fired.clone();
        std::thread::spawn(move || {
            if waiting.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Timeout) {
                fired.store(true, Ordering::SeqCst);
                cancel();
            }
        })
    };
    let result = conn.execute(sql, params);
    drop(done);
    let _ = watchdog.join();
    if fired.load(Ordering::SeqCst) {
        return Err(format!("The statement did not finish within the timeout of {} seconds", timeout.as_secs_f64()));
    }
    result
}

/// Runs `sql` as a query of queries; the tables are queries found by name in the running program.
///
/// # Errors
/// Fails when the SQL does not parse, binds or executes, or a table is not a query.
#[cfg(all(feature = "bif-datasource", feature = "qoq", not(target_arch = "wasm32")))]
fn execute_qoq(vm: &dyn BxVM, sql: &str, params: &[QueryParam]) -> Result<crate::datasource::traits::QueryResult, String> {
    let query = parse_cached_qoq(sql)?;
    let bind = qoq::BindParams {
        positional: params.iter().map(|param| param.value.clone()).collect(),
        ..qoq::BindParams::default()
    };
    let query = qoq::bind_params(&query, &bind).map_err(|e| qoq_error_to_string("QoQ bind error", e))?;
    qoq::execute_with_source_resolver(&query, move |path| resolve_qoq_source(vm, path))
        .map_err(|e| qoq_error_to_string("QoQ execution error", e))
}

/// Without the `qoq` feature a query of queries cannot run.
///
/// # Errors
/// Always fails and names the missing feature.
#[cfg(all(feature = "bif-datasource", any(not(feature = "qoq"), target_arch = "wasm32")))]
fn execute_qoq(_vm: &dyn BxVM, _sql: &str, _params: &[QueryParam]) -> Result<crate::datasource::traits::QueryResult, String> {
    Err("Query of queries requires the `qoq` build feature".to_string())
}

#[cfg(all(
    feature = "bif-datasource",
    feature = "qoq",
    not(target_arch = "wasm32")
))]
static QOQ_PARSE_CACHE: OnceLock<Mutex<HashMap<String, qoq::Query>>> = OnceLock::new();

#[cfg(all(
    feature = "bif-datasource",
    feature = "qoq",
    not(target_arch = "wasm32")
))]
const QOQ_PARSE_CACHE_LIMIT: usize = 128;

#[cfg(all(
    feature = "bif-datasource",
    feature = "qoq",
    not(target_arch = "wasm32")
))]
fn parse_cached_qoq(sql: &str) -> Result<qoq::Query, String> {
    let cache = QOQ_PARSE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));

    if let Some(query) = cache
        .lock()
        .map_err(|_| "QoQ parse cache is poisoned".to_string())?
        .get(sql)
        .cloned()
    {
        return Ok(query);
    }

    let query = qoq::parse(sql).map_err(|e| format!("QoQ parse error: {}", e))?;
    let mut cache = cache
        .lock()
        .map_err(|_| "QoQ parse cache is poisoned".to_string())?;
    if cache.len() >= QOQ_PARSE_CACHE_LIMIT {
        cache.clear();
    }
    cache.insert(sql.to_string(), query.clone());
    Ok(query)
}

#[cfg(all(
    feature = "bif-datasource",
    feature = "qoq",
    not(target_arch = "wasm32")
))]
struct VmQuerySource<'a> {
    vm: &'a dyn BxVM,
    id: usize,
    columns: Vec<QueryColumn>,
    row_count: usize,
}

#[cfg(all(
    feature = "bif-datasource",
    feature = "qoq",
    not(target_arch = "wasm32")
))]
impl<'a> qoq::QuerySource for VmQuerySource<'a> {
    fn columns(&self) -> &[QueryColumn] {
        &self.columns
    }

    fn row_count(&self) -> usize {
        self.row_count
    }

    fn value(&self, row_idx: usize, col_idx: usize) -> SqlValue {
        self.vm
            .native_object_query_cell(self.id, row_idx, col_idx)
            .unwrap_or(SqlValue::Null)
    }
}

#[cfg(all(
    feature = "bif-datasource",
    feature = "qoq",
    not(target_arch = "wasm32")
))]
fn resolve_qoq_source<'a>(
    vm: &'a dyn BxVM,
    path: &[String],
) -> Result<Option<Box<dyn qoq::QuerySource + 'a>>, qoq::ExecutionError> {
    let key = path.join(".");
    let value = vm
        .resolve_query_source_path(path)
        .ok_or_else(|| qoq::ExecutionError {
            message: format!("unknown QoQ source '{}'", key),
            span: None,
        })?;
    let id = value.as_gc_id().ok_or_else(|| qoq::ExecutionError {
        message: format!("QoQ source '{}' is not a query object", key),
        span: None,
    })?;
    let columns = vm
        .native_object_query_columns(id)
        .ok_or_else(|| qoq::ExecutionError {
            message: format!("QoQ source '{}' is not a query object", key),
            span: None,
        })?;
    let row_count = vm
        .native_object_query_row_count(id)
        .ok_or_else(|| qoq::ExecutionError {
            message: format!("QoQ source '{}' is not a query object", key),
            span: None,
        })?;
    Ok(Some(Box::new(VmQuerySource {
        vm,
        id,
        columns,
        row_count,
    })))
}

#[cfg(all(
    feature = "bif-datasource",
    feature = "qoq",
    not(target_arch = "wasm32")
))]
fn qoq_error_to_string(prefix: &str, e: qoq::ExecutionError) -> String {
    if let Some(span) = e.span {
        format!(
            "{}: {} at line {}, col {}",
            prefix, e.message, span.line, span.col
        )
    } else {
        format!("{}: {}", prefix, e.message)
    }
}



/// The options of a `queryExecute` call with the application's `this.queryOptions` as defaults: a key the
/// call sets wins. Without defaults the call's own options are returned.
#[cfg(feature = "bif-datasource")]
fn merge_query_options(vm: &mut dyn BxVM, options: Option<BxValue>) -> Option<BxValue> {
    let defaults = vm.get_global_value(QUERY_OPTIONS_GLOBAL).filter(|value| vm.is_struct_value(*value));
    let Some(defaults) = defaults.and_then(|value| value.as_gc_id()) else { return options };
    let merged = vm.struct_new();
    for key in vm.struct_key_array(defaults) {
        let value = vm.struct_get(defaults, &key);
        vm.struct_set(merged, &key, value);
    }
    if let Some(options_id) = options.and_then(|value| value.as_gc_id()).filter(|_| options.is_some_and(|value| vm.is_struct_value(value))) {
        for key in vm.struct_key_array(options_id) {
            let value = vm.struct_get(options_id, &key);
            vm.struct_set(merged, &key, value);
        }
    }
    Some(BxValue::new_ptr(merged))
}

/// A transformer named in `this.queryTransformers` is replaced by the function or instance registered under
/// that name (case-insensitive). Anything else, including an unknown name, is returned as it came.
#[cfg(feature = "bif-datasource")]
fn registered_query_transformer(vm: &mut dyn BxVM, transformer: BxValue) -> BxValue {
    if !vm.is_string_value(transformer) {
        return transformer;
    }
    let name = vm.to_string(transformer);
    let Some(registered) = vm
        .get_global_value(QUERY_TRANSFORMERS_GLOBAL)
        .and_then(|value| value.as_gc_id())
        .filter(|id| vm.is_struct_value(BxValue::new_ptr(*id)))
    else {
        return transformer;
    };
    for key in vm.struct_key_array(registered) {
        if key.eq_ignore_ascii_case(&name) {
            return vm.struct_get(registered, &key);
        }
    }
    transformer
}

/// Name of the VM global that holds the application's `this.queryOptions`.
#[cfg(feature = "bif-datasource")]
const QUERY_OPTIONS_GLOBAL: &str = "__mb_query_options";
/// Name of the VM global that holds the application's `this.queryTransformers`.
#[cfg(feature = "bif-datasource")]
const QUERY_TRANSFORMERS_GLOBAL: &str = "__mb_query_transformers";

/// Keeps the `queryOptions` and `queryTransformers` an application declares, for `queryExecute` to use.
/// Called when the application starts; without either the defaults are cleared.
#[cfg(feature = "bif-datasource")]
pub fn application_queries_start(vm: &mut dyn BxVM, options: Option<BxValue>, transformers: Option<BxValue>) {
    vm.insert_global(QUERY_OPTIONS_GLOBAL.to_string(), options.unwrap_or_else(BxValue::new_null));
    vm.insert_global(QUERY_TRANSFORMERS_GLOBAL.to_string(), transformers.unwrap_or_else(BxValue::new_null));
}

/// A `pendingQuery` object for an event: the statement with its bound values, ready to run on `datasource`.
#[cfg(feature = "bif-datasource")]
fn pending_for_event(vm: &mut dyn BxVM, sql: &str, params: &[QueryParam], cache_key: Option<&str>, datasource: &str) -> BxValue {
    use crate::datasource::events;
    let rendered = render_sql(sql, params);
    let cache_key = match cache_key {
        Some(key) => key.to_string(),
        None => default_cache_key(sql, params, datasource, None, None),
    };
    events::pending_query_object(
        vm,
        events::PendingQuery::new(sql.to_string(), rendered, params.to_vec(), cache_key, datasource.to_string()),
    )
}

/// The key BoxLang caches a query under when the call names none: `BL_QUERY_` followed by the decimal text
/// of the Java hash of the statement (with `?` placeholders), of the list of bound values and of the
/// datasource name, then of the user name and the password when the call gives them. Nothing separates the numbers.
///
/// The hash of the values is `java.util.List.hashCode`. It matches BoxLang for strings, whole numbers,
/// booleans and null. A whole number is hashed as an `Integer`, whatever its type in the script. A fractional number
/// (BoxLang holds it as a `BigDecimal`) and binary data have hashes MatchBox cannot reproduce.
#[cfg(feature = "bif-datasource")]
fn default_cache_key(sql: &str, params: &[QueryParam], datasource: &str, username: Option<&str>, password: Option<&str>) -> String {
    let mut key = format!("BL_QUERY_{}{}{}", java_string_hash(sql), java_list_hash(params), java_string_hash(datasource));
    for secret in [username, password].into_iter().flatten() {
        key.push_str(&java_string_hash(secret).to_string());
    }
    key
}

/// `java.util.List.hashCode` of the bound values, each hashed as the Java object BoxLang binds.
#[cfg(feature = "bif-datasource")]
fn java_list_hash(params: &[QueryParam]) -> i32 {
    params.iter().fold(1i32, |hash, param| {
        let element = match &param.value {
            SqlValue::Null => 0,
            SqlValue::Bool(true) => 1231,
            SqlValue::Bool(false) => 1237,
            SqlValue::Int(i) => match i32::try_from(*i) {
                Ok(small) => small,
                Err(_) => (*i ^ ((*i as u64) >> 32) as i64) as i32,
            },
            // MatchBox holds every number as a decimal; BoxLang binds a whole number as an `Integer`.
            SqlValue::Float(f) if f.fract() == 0.0 && f.abs() <= f64::from(i32::MAX) => *f as i32,
            SqlValue::Float(f) => {
                let bits = if f.is_nan() { 0x7ff8_0000_0000_0000u64 } else { f.to_bits() };
                (bits ^ (bits >> 32)) as i32
            }
            SqlValue::Text(text) => java_string_hash(text),
            SqlValue::Bytes(_) => 0,
        };
        hash.wrapping_mul(31).wrapping_add(element)
    })
}

/// Announces the query event `state` with `fields` when a listener is registered for it, and returns the
/// event data so a listener's changes can be read back. Without a listener nothing is built or announced.
///
/// # Errors
/// Fails with the listener's error.
#[cfg(feature = "bif-datasource")]
pub(crate) fn announce_query_event(
    vm: &mut dyn BxVM,
    state: &str,
    fields: &[(&str, BxValue)],
) -> Result<Option<usize>, String> {
    if !vm.has_interceptors(state) {
        return Ok(None);
    }
    let data = vm.struct_new();
    for (key, value) in fields {
        vm.struct_set(data, key, *value);
    }
    vm.announce(state, BxValue::new_ptr(data))?;
    Ok(Some(data))
}

/// The bound values of `params` as an array, the `bindings` of a `preQueryExecute` or `postQueryExecute` event.
#[cfg(feature = "bif-datasource")]
fn bindings_array(vm: &mut dyn BxVM, params: &[QueryParam]) -> BxValue {
    let array = vm.array_new();
    for param in params {
        let value = sql_to_bx(vm, &param.value);
        vm.array_push(array, value);
    }
    BxValue::new_ptr(array)
}

// ─── queryNew ────────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_new(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let column_arg = args
        .first()
        .ok_or_else(|| "queryNew() requires a column list".to_string())?;
    let col_names = query_list_arg(vm, *column_arg, "columnList")?;

    let col_types = if args.len() > 1 {
        query_list_arg(vm, args[1], "columnTypeList")?
    } else {
        vec![]
    };

    let columns: Vec<QueryColumn> = col_names
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            let col_type = col_types
                .get(i)
                .map(|t| parse_col_type(t))
                .unwrap_or(QueryColumnType::Varchar);
            QueryColumn { name, col_type }
        })
        .collect();

    let mut query = BxQuery::new(columns);
    if args.len() > 2 && !args[2].is_null() {
        if vm.is_struct_value(args[2]) {
            add_query_struct_row(vm, &mut query, args[2])?;
        } else {
            populate_query_rows(vm, &mut query, args[2])?;
        }
    }

    let id = vm.native_object_new(Rc::new(RefCell::new(query)));
    Ok(BxValue::new_ptr(id))
}

#[cfg(feature = "bif-datasource")]
fn query_list_arg(vm: &dyn BxVM, value: BxValue, name: &str) -> Result<Vec<String>, String> {
    if value.is_null() {
        return Ok(vec![]);
    }

    if vm.is_array_value(value) {
        let arr_id = value
            .as_gc_id()
            .ok_or_else(|| format!("queryNew() {name} array is invalid"))?;
        return Ok((0..vm.array_len(arr_id))
            .map(|i| vm.to_string(vm.array_get(arr_id, i)).trim().to_string())
            .filter(|s| !s.is_empty())
            .collect());
    }

    if vm.is_string_value(value) {
        return Ok(vm
            .to_string(value)
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect());
    }

    Err(format!(
        "queryNew() {name} must be a comma-delimited string or array"
    ))
}

#[cfg(feature = "bif-datasource")]
fn populate_query_rows(
    vm: &mut dyn BxVM,
    query: &mut BxQuery,
    row_data: BxValue,
) -> Result<(), String> {
    let row_data_id = row_data
        .as_gc_id()
        .filter(|_| vm.is_array_value(row_data))
        .ok_or_else(|| "queryNew() rowData must be an array".to_string())?;

    for row_idx in 0..vm.array_len(row_data_id) {
        let row = vm.array_get(row_data_id, row_idx);
        if vm.is_struct_value(row) {
            add_query_struct_row(vm, query, row)?;
        } else if vm.is_array_value(row) {
            add_query_array_row(vm, query, row)?;
        } else if query.columns.len() == 1 {
            add_query_scalar_row(query, row, vm);
        } else {
            return Err("queryNew() rowData entries must be structs or arrays".to_string());
        }
    }
    Ok(())
}

#[cfg(feature = "bif-datasource")]
fn add_query_struct_row(
    vm: &mut dyn BxVM,
    query: &mut BxQuery,
    row: BxValue,
) -> Result<(), String> {
    let struct_id = row
        .as_gc_id()
        .ok_or_else(|| "queryNew() row struct is invalid".to_string())?;
    for (col_idx, col) in query.columns.iter().enumerate() {
        let bx_val = vm.struct_get(struct_id, &col.name);
        query.data[col_idx].push(bx_to_sql(vm, bx_val));
    }
    query.record_count += 1;
    Ok(())
}

#[cfg(feature = "bif-datasource")]
fn add_query_array_row(vm: &mut dyn BxVM, query: &mut BxQuery, row: BxValue) -> Result<(), String> {
    let row_id = row
        .as_gc_id()
        .ok_or_else(|| "queryNew() row array is invalid".to_string())?;
    for col_idx in 0..query.columns.len() {
        let bx_val = if col_idx < vm.array_len(row_id) {
            vm.array_get(row_id, col_idx)
        } else {
            BxValue::new_null()
        };
        query.data[col_idx].push(bx_to_sql(vm, bx_val));
    }
    query.record_count += 1;
    Ok(())
}

#[cfg(feature = "bif-datasource")]
fn add_query_scalar_row(query: &mut BxQuery, row: BxValue, vm: &dyn BxVM) {
    query.data[0].push(bx_to_sql(vm, row));
    query.record_count += 1;
}

// ─── queryAddRow ─────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_add_row(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryAddRow() expects a query: (query [, rows])".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryAddRow() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "addrow", &args[1..])
}

// ─── queryColumnData ─────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_column_data(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryColumnData() expects 2 arguments: (query, columnName)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryColumnData() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "columndata", &args[1..])
}

// ─── queryColumnList ─────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_column_list(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryColumnList() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryColumnList() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "columnlist", &[])
}

// ─── queryClear ──────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_clear(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryClear() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryClear() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "clear", &[])
}

// ─── queryColumnArray ────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_column_array(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryColumnArray() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryColumnArray() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "columnarray", &[])
}

// ─── queryColumnCount ────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_column_count(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryColumnCount() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryColumnCount() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "columncount", &[])
}

// ─── queryColumnExists ───────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_column_exists(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryColumnExists() expects 2 arguments: (query, columnName)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryColumnExists() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "columnexists", &args[1..])
}

// ─── queryKeyExists ──────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_key_exists(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryKeyExists() expects 2 arguments: (query, key)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryKeyExists() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "keyexists", &args[1..])
}

// ─── queryRecordCount ────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_record_count(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryRecordCount() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryRecordCount() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "recordcount", &[])
}

// ─── queryRowData ────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_row_data(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryRowData() expects 2 arguments: (query, rowNumber)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryRowData() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "getrow", &args[1..])
}

// ─── queryReverse ────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_reverse(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryReverse() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryReverse() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "reverse", &[])
}

// ─── queryRowSwap ────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_row_swap(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("queryRowSwap() expects 3 arguments: (query, source, destination)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryRowSwap() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "rowswap", &args[1..])
}

// ─── querySlice ──────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_slice(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err(
            "querySlice() expects at least 2 arguments: (query, offset [, length])".to_string(),
        );
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "querySlice() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "slice", &args[1..])
}

// ─── queryDeleteColumn ───────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_delete_column(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryDeleteColumn() expects 2 arguments: (query, columnName)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryDeleteColumn() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "deletecolumn", &args[1..])
}

// ─── queryDeleteRow ──────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_delete_row(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryDeleteRow() expects 2 arguments: (query, row)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryDeleteRow() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "deleterow", &args[1..])
}

// ─── queryAddColumn ──────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_add_column(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryAddColumn() expects at least 2 arguments: (query, columnName [, datatype, arrayData])".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryAddColumn() first argument must be a query object".to_string())?;
    // Build args for native method: columnName, datatype, arrayData
    let col_name = args.get(1).copied().unwrap_or(BxValue::new_null());
    let (datatype, array_data) = if args.get(2).is_some_and(|value| vm.is_array_value(*value)) {
        (
            BxValue::new_ptr(vm.string_new("object".to_string())),
            args[2],
        )
    } else {
        (
            args.get(2)
                .copied()
                .unwrap_or_else(|| BxValue::new_ptr(vm.string_new("object".to_string()))),
            args.get(3).copied().unwrap_or(BxValue::new_null()),
        )
    };
    vm.native_object_call_method(query_id, "addcolumn", &[col_name, datatype, array_data])
}

// ─── queryAppend ─────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_append(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryAppend() expects 2 arguments: (query1, query2)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryAppend() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "append", &args[1..])
}

// ─── queryPrepend ────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_prepend(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryPrepend() expects 2 arguments: (query1, query2)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryPrepend() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "prepend", &args[1..])
}

// ─── queryGetCell ────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_get_cell(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err(
            "queryGetCell() expects at least 2 arguments: (query, columnName [, rowNumber])"
                .to_string(),
        );
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryGetCell() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "getcell", &args[1..])
}

// ─── querySetCell ────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_set_cell(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err(
            "querySetCell() expects at least 3 arguments: (query, columnName, value [, rowNumber])"
                .to_string(),
        );
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "querySetCell() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "setcell", &args[1..])
}

// ─── queryInsertAt ───────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_insert_at(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("queryInsertAt() expects 3 arguments: (query, value, position)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryInsertAt() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "insertat", &args[1..])
}

// ─── querySetRow ─────────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_set_row(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err(
            "querySetRow() expects at least 2 arguments: (query, rowData [, rowNumber])"
                .to_string(),
        );
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "querySetRow() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "setrow", &args[1..])
}

// ─── queryCurrentRow ─────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_current_row(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryCurrentRow() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryCurrentRow() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "currentrow", &[])
}

// ─── queryGetResult ──────────────────────────────────────────────────────────
#[cfg(feature = "bif-datasource")]
pub fn query_get_result(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryGetResult() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryGetResult() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "getresult", &[])
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

/// Coerce a BxValue to the appropriate SqlValue based on a CF SQL type hint.
#[cfg(feature = "bif-datasource")]
fn coerce_cf_sql_type(vm: &mut dyn BxVM, val: BxValue, cf_type: Option<&str>) -> SqlValue {
    // `CF_SQL_INTEGER` and `integer` name the same type.
    let name = cf_type.map(|s| s.to_uppercase());
    match name.as_deref().map(|n| n.strip_prefix("CF_SQL_").unwrap_or(n)) {
        Some("BIT" | "BOOLEAN") => {
            let s = vm.to_string(val).to_lowercase();
            SqlValue::Bool(s == "true" || s == "1" || s == "yes")
        }
        Some("INTEGER" | "INT" | "SMALLINT" | "TINYINT" | "BIGINT") => {
            let s = vm.to_string(val);
            SqlValue::Int(s.parse::<i64>().unwrap_or(0))
        }
        Some("FLOAT" | "DOUBLE" | "DECIMAL" | "NUMERIC" | "REAL" | "MONEY" | "SMALLMONEY") => {
            let s = vm.to_string(val);
            SqlValue::Float(s.parse::<f64>().unwrap_or(0.0))
        }
        _ => bx_to_sql(vm, val),
    }
}

#[cfg(feature = "bif-datasource")]
fn expand_query_parameters(
    vm: &mut dyn BxVM,
    sql: &str,
    value: BxValue,
) -> Result<(String, Vec<QueryParam>), String> {
    let params_id = value
        .as_gc_id()
        .ok_or_else(|| "queryExecute() parameters must be an array or struct".to_string())?;
    if vm.is_struct_value(value) {
        return expand_named_parameters(vm, sql, params_id);
    }
    if !vm.is_array_value(value) {
        return Ok((
            sql.to_string(),
            vec![QueryParam {
                value: bx_to_sql(vm, value),
                sql_type: None,
            }],
        ));
    }

    let named_params = vm.struct_new();
    let mut has_named_params = false;
    for index in 0..vm.array_len(params_id) {
        let item = vm.array_get(params_id, index);
        if let Some(item_id) = item.as_gc_id().filter(|_| vm.is_struct_value(item)) {
            let name = vm.struct_get(item_id, "name");
            if !name.is_null() {
                vm.struct_set(named_params, &vm.to_string(name), item);
                has_named_params = true;
            }
        }
    }
    if has_named_params {
        return expand_named_parameters(vm, sql, named_params);
    }

    let mut output = String::with_capacity(sql.len());
    let mut params = Vec::new();
    let mut param_index = 0;
    let mut in_string = false;
    for character in sql.chars() {
        if character == '\'' {
            in_string = !in_string;
            output.push(character);
            continue;
        }
        if character != '?' || in_string || param_index >= vm.array_len(params_id) {
            output.push(character);
            continue;
        }
        let item = vm.array_get(params_id, param_index);
        param_index += 1;
        let values = parameter_values(vm, item)?;
        output.push_str(&placeholder_list(values.len()));
        params.extend(values);
    }
    Ok((output, params))
}

#[cfg(feature = "bif-datasource")]
fn expand_named_parameters(
    vm: &mut dyn BxVM,
    sql: &str,
    params_id: usize,
) -> Result<(String, Vec<QueryParam>), String> {
    let mut output = String::with_capacity(sql.len());
    let mut params = Vec::new();
    let characters: Vec<char> = sql.chars().collect();
    let mut index = 0;
    let mut in_string = false;
    while index < characters.len() {
        let character = characters[index];
        if character == '\'' {
            in_string = !in_string;
            output.push(character);
            index += 1;
            continue;
        }
        if !in_string
            && character == ':'
            && characters.get(index + 1).is_some_and(|next| *next != ':')
        {
            let start = index + 1;
            let mut end = start;
            while characters
                .get(end)
                .is_some_and(|next| next.is_ascii_alphanumeric() || *next == '_')
            {
                end += 1;
            }
            if end > start {
                let name: String = characters[start..end].iter().collect();
                if let Some(key) = vm
                    .struct_key_array(params_id)
                    .into_iter()
                    .find(|key| key.eq_ignore_ascii_case(&name))
                {
                    let parameter = vm.struct_get(params_id, &key);
                    let values = parameter_values(vm, parameter)?;
                    output.push_str(&placeholder_list(values.len()));
                    params.extend(values);
                    index = end;
                    continue;
                }
                return Err(format!(
                    "Named parameter [:{}] not provided to query.",
                    name
                ));
            }
        }
        output.push(character);
        index += 1;
    }
    Ok((output, params))
}

#[cfg(feature = "bif-datasource")]
fn parameter_values(vm: &mut dyn BxVM, value: BxValue) -> Result<Vec<QueryParam>, String> {
    if let Some(item_id) = value.as_gc_id().filter(|_| vm.is_struct_value(value)) {
        // `null: true` binds NULL whatever the value is, as the `null` attribute of `bx:queryParam` does.
        let null = vm.struct_get(item_id, "null");
        if !null.is_null() && vm.is_truthy(null) {
            let sql_type = ["cfsqltype", "sqltype"]
                .iter()
                .map(|key| vm.struct_get(item_id, key))
                .find(|value| !value.is_null())
                .map(|value| vm.to_string(value));
            return Ok(vec![QueryParam { value: SqlValue::Null, sql_type }]);
        }
        if vm.struct_key_exists(item_id, "value") {
            let raw_value = vm.struct_get(item_id, "value");
            let sql_type = ["cfsqltype", "sqltype"]
                .iter()
                .map(|key| vm.struct_get(item_id, key))
                .find(|value| !value.is_null())
                .map(|value| vm.to_string(value));
            if let Some(sql_type) = sql_type.as_deref() {
                if !is_known_sql_type(sql_type) {
                    return Err(format!("Unknown QueryColumnType: {}", sql_type));
                }
            }
            let list = vm.struct_get(item_id, "list");
            if !list.is_null() && vm.is_truthy(list) {
                let separator = vm.struct_get(item_id, "separator");
                let separator = if separator.is_null() { ",".to_string() } else { vm.to_string(separator) };
                return list_parameter_values(vm, raw_value, sql_type.as_deref(), &separator);
            }
            return Ok(vec![QueryParam {
                value: coerce_query_value(vm, raw_value, sql_type.as_deref()),
                sql_type,
            }]);
        }
    }
    Ok(vec![QueryParam {
        value: bx_to_sql(vm, value),
        sql_type: None,
    }])
}

#[cfg(feature = "bif-datasource")]
fn list_parameter_values(
    vm: &mut dyn BxVM,
    value: BxValue,
    sql_type: Option<&str>,
    separator: &str,
) -> Result<Vec<QueryParam>, String> {
    if let Some(array_id) = value.as_gc_id().filter(|_| vm.is_array_value(value)) {
        return Ok((0..vm.array_len(array_id))
            .map(|index| {
                let item = vm.array_get(array_id, index);
                QueryParam {
                    value: coerce_query_value(vm, item, sql_type),
                    sql_type: sql_type.map(str::to_string),
                }
            })
            .collect());
    }
    Ok(vm
        .to_string(value)
        .split(separator)
        .map(|item| {
            let item_value = BxValue::new_ptr(vm.string_new(item.trim().to_string()));
            QueryParam {
                value: coerce_query_value(vm, item_value, sql_type),
                sql_type: sql_type.map(str::to_string),
            }
        })
        .collect())
}

#[cfg(feature = "bif-datasource")]
fn placeholder_list(count: usize) -> String {
    std::iter::repeat_n("?", count.max(1))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(feature = "bif-datasource")]
fn coerce_query_value(vm: &mut dyn BxVM, value: BxValue, sql_type: Option<&str>) -> SqlValue {
    if sql_type.is_none() && vm.is_string_value(value) {
        let text = vm.to_string(value);
        if let Ok(integer) = text.parse::<i64>() {
            return SqlValue::Int(integer);
        }
        if let Ok(number) = text.parse::<f64>() {
            return SqlValue::Float(number);
        }
    }
    coerce_cf_sql_type(vm, value, sql_type)
}

#[cfg(feature = "bif-datasource")]
fn is_known_sql_type(value: &str) -> bool {
    matches!(
        value.to_ascii_uppercase().as_str(),
        "CF_SQL_BIT"
            | "CF_SQL_INTEGER"
            | "CF_SQL_INT"
            | "CF_SQL_SMALLINT"
            | "CF_SQL_TINYINT"
            | "CF_SQL_BIGINT"
            | "CF_SQL_FLOAT"
            | "CF_SQL_DOUBLE"
            | "CF_SQL_DECIMAL"
            | "CF_SQL_NUMERIC"
            | "CF_SQL_REAL"
            | "CF_SQL_MONEY"
            | "CF_SQL_SMALLMONEY"
            | "BIT"
            | "INTEGER"
            | "INT"
            | "SMALLINT"
            | "TINYINT"
            | "BIGINT"
            | "FLOAT"
            | "DOUBLE"
            | "DECIMAL"
            | "NUMERIC"
            | "REAL"
            | "MONEY"
            | "SMALLMONEY"
            | "VARCHAR"
            | "CHAR"
            | "LONGVARCHAR"
            | "NVARCHAR"
            | "NCHAR"
            | "DATE"
            | "TIME"
            | "TIMESTAMP"
            | "BINARY"
            | "VARBINARY"
            | "LONGVARBINARY"
            | "BLOB"
            | "CLOB"
            | "SQLXML"
    )
}

#[cfg(feature = "bif-datasource")]
pub(crate) fn query_result_to_array(vm: &mut dyn BxVM, query: BxQuery) -> Result<BxValue, String> {
    let arr_id = vm.array_new();
    for row_idx in 0..query.record_count {
        let struct_id = vm.struct_new_ordered();
        for (col_idx, col) in query.columns.iter().enumerate() {
            let val = query
                .data
                .get(col_idx)
                .and_then(|col_data| col_data.get(row_idx))
                .cloned()
                .unwrap_or(SqlValue::Null);
            let bx = sql_to_bx(vm, &val);
            vm.struct_set(struct_id, &col.name, bx);
        }
        vm.array_push(arr_id, BxValue::new_ptr(struct_id));
    }
    Ok(BxValue::new_ptr(arr_id))
}

/// The `result` details of a statement, with the keys BoxLang gives: `sql` with its values filled in,
/// `sqlParameters`, `recordCount`, `columnList`, `columnMetadata`, `executionTime`, `cached`, `type`, `hashcode`
/// and the cache settings. A statement that changed rows also has `updateCount` and `updateCounts`, and an
/// insert `generatedKey` and `generatedKeys`.
#[cfg(feature = "bif-datasource")]
pub(crate) fn query_result_metadata(vm: &mut dyn BxVM, details: &crate::datasource::events::ResultDetails) -> usize {
    let sql = details.sql.as_str();
    let params = details.params.as_slice();
    let metadata_id = vm.struct_new();
    let rendered = render_sql(sql, params);
    let rendered_sql = BxValue::new_ptr(vm.string_new(rendered.clone()));
    vm.struct_set(metadata_id, "sql", rendered_sql);
    let parameter_array = vm.array_new();
    for parameter in params {
        let value = sql_to_bx(vm, &parameter.value);
        vm.array_push(parameter_array, value);
    }
    vm.struct_set(metadata_id, "sqlParameters", BxValue::new_ptr(parameter_array));
    vm.struct_set(metadata_id, "recordCount", BxValue::new_number(details.record_count as f64));
    let column_list = details.columns.iter().map(|column| column.name.as_str()).collect::<Vec<_>>().join(",");
    let column_list = BxValue::new_ptr(vm.string_new(column_list));
    vm.struct_set(metadata_id, "columnList", column_list);
    let column_metadata = vm.struct_new();
    for (index, column) in details.columns.iter().enumerate() {
        let (jdbc_type, bx_type) = column_type_details(&column.col_type);
        let info = vm.struct_new();
        vm.struct_set(info, "decimals", BxValue::new_null());
        vm.struct_set(info, "index", BxValue::new_number(index as f64));
        vm.struct_set(info, "maxLength", BxValue::new_number(2_147_483_647.0));
        let name = BxValue::new_ptr(vm.string_new(column.name.clone()));
        vm.struct_set(info, "name", name);
        vm.struct_set(info, "nullable", BxValue::new_bool(true));
        vm.struct_set(info, "readOnly", BxValue::new_bool(false));
        vm.struct_set(info, "sqltype", BxValue::new_number(jdbc_type as f64));
        let bx_type = BxValue::new_ptr(vm.string_new(bx_type.to_string()));
        vm.struct_set(info, "type", bx_type);
        vm.struct_set(column_metadata, &column.name, BxValue::new_ptr(info));
    }
    vm.struct_set(metadata_id, "columnMetadata", BxValue::new_ptr(column_metadata));
    vm.struct_set(metadata_id, "executionTime", BxValue::new_number(0.0));
    vm.struct_set(metadata_id, "cached", BxValue::new_bool(details.cached));
    let kind = BxValue::new_ptr(vm.string_new("Query".to_string()));
    vm.struct_set(metadata_id, "type", kind);
    vm.struct_set(metadata_id, "hashcode", BxValue::new_number(java_string_hash(&rendered) as f64));
    // BoxLang names the entry `BL_QUERY_<hash of the statement>-<hash of the datasource>` when no key was given.
    let cache_key = match details.cache_key.as_deref() {
        Some(key) => key.to_string(),
        None => default_cache_key(&details.sql, &details.params, &details.datasource, None, None),
    };
    let cache_key = BxValue::new_ptr(vm.string_new(cache_key));
    vm.struct_set(metadata_id, "cacheKey", cache_key);
    // BoxLang names the cache only on a result that came from it.
    let provider = match details.cache_provider.as_deref() {
        Some(name) => BxValue::new_ptr(vm.string_new(name.to_string())),
        None => BxValue::new_null(),
    };
    vm.struct_set(metadata_id, "cacheProvider", provider);
    let timeout = super::duration::from_seconds(vm, details.cache_timeout.unwrap_or(0.0)).unwrap_or_else(|_| BxValue::new_number(0.0));
    vm.struct_set(metadata_id, "cacheTimeout", timeout);
    let idle = super::duration::from_seconds(vm, details.cache_last_access_timeout.unwrap_or(0.0)).unwrap_or_else(|_| BxValue::new_number(0.0));
    vm.struct_set(metadata_id, "cacheLastAccessTimeout", idle);
    if let Some(count) = details.update_count {
        vm.struct_set(metadata_id, "updateCount", BxValue::new_number(count as f64));
        let counts = vm.array_new();
        vm.array_push(counts, BxValue::new_number(count as f64));
        vm.struct_set(metadata_id, "updateCounts", BxValue::new_ptr(counts));
        if let Some(key) = details.generated_key.as_ref() {
            let key = sql_to_bx(vm, key);
            vm.struct_set(metadata_id, "generatedKey", key);
            let keys = vm.array_new();
            let row = vm.array_new();
            vm.array_push(row, key);
            vm.array_push(keys, BxValue::new_ptr(row));
            vm.struct_set(metadata_id, "generatedKeys", BxValue::new_ptr(keys));
        }
    }
    metadata_id
}

/// The struct `getMetaData()` of a query gives: `executionTime`, `recordCount`, `columnMetadata`, `hashcode`, the
/// cache settings, `type` and `columnList`, in BoxLang's order. A query that was not run by a statement has no
/// cache key or provider and was not cached.
#[cfg(feature = "bif-datasource")]
pub(crate) fn query_object_metadata(vm: &mut dyn BxVM, columns: &[crate::datasource::traits::QueryColumn], record_count: usize) -> BxValue {
    let metadata_id = vm.struct_new_ordered();
    vm.struct_set(metadata_id, "executionTime", BxValue::new_number(0.0));
    vm.struct_set(metadata_id, "recordCount", BxValue::new_number(record_count as f64));
    let column_metadata = vm.struct_new();
    for (index, column) in columns.iter().enumerate() {
        let (jdbc_type, bx_type) = column_type_details(&column.col_type);
        let info = vm.struct_new();
        vm.struct_set(info, "decimals", BxValue::new_null());
        vm.struct_set(info, "index", BxValue::new_number(index as f64));
        vm.struct_set(info, "maxLength", BxValue::new_number(2_147_483_647.0));
        let name = BxValue::new_ptr(vm.string_new(column.name.clone()));
        vm.struct_set(info, "name", name);
        vm.struct_set(info, "nullable", BxValue::new_bool(true));
        vm.struct_set(info, "readOnly", BxValue::new_bool(false));
        vm.struct_set(info, "sqltype", BxValue::new_number(jdbc_type as f64));
        let bx_type = BxValue::new_ptr(vm.string_new(bx_type.to_string()));
        vm.struct_set(info, "type", bx_type);
        vm.struct_set(column_metadata, &column.name, BxValue::new_ptr(info));
    }
    vm.struct_set(metadata_id, "columnMetadata", BxValue::new_ptr(column_metadata));
    let column_list = columns.iter().map(|column| column.name.as_str()).collect::<Vec<_>>().join(",");
    vm.struct_set(metadata_id, "hashcode", BxValue::new_number(java_string_hash(&column_list) as f64));
    vm.struct_set(metadata_id, "cacheTimeout", BxValue::new_number(0.0));
    let kind = BxValue::new_ptr(vm.string_new("Query".to_string()));
    vm.struct_set(metadata_id, "type", kind);
    let empty = BxValue::new_ptr(vm.string_new(String::new()));
    vm.struct_set(metadata_id, "cacheKey", empty);
    let empty = BxValue::new_ptr(vm.string_new(String::new()));
    vm.struct_set(metadata_id, "cacheProvider", empty);
    vm.struct_set(metadata_id, "cached", BxValue::new_bool(false));
    vm.struct_set(metadata_id, "cacheLastAccessTimeout", BxValue::new_number(0.0));
    let column_list = BxValue::new_ptr(vm.string_new(column_list));
    vm.struct_set(metadata_id, "columnList", column_list);
    BxValue::new_ptr(metadata_id)
}

/// The JDBC type code and BoxLang's name for a column type, as `result.columnMetadata` reports them.
#[cfg(feature = "bif-datasource")]
fn column_type_details(column_type: &QueryColumnType) -> (i32, &'static str) {
    match column_type {
        QueryColumnType::Integer => (4, "integer"),
        QueryColumnType::BigInt => (-5, "bigint"),
        QueryColumnType::Double => (7, "numeric"),
        QueryColumnType::Decimal => (3, "numeric"),
        QueryColumnType::Boolean => (16, "boolean"),
        QueryColumnType::Date => (91, "date"),
        QueryColumnType::Timestamp => (93, "timestamp"),
        QueryColumnType::Blob => (2004, "binary"),
        QueryColumnType::Null => (0, "null"),
        QueryColumnType::Varchar | QueryColumnType::Other(_) => (12, "string"),
    }
}

/// Java's `String.hashCode()`: BoxLang's `hashcode` and generated cache keys are built from it.
#[cfg(feature = "bif-datasource")]
fn java_string_hash(text: &str) -> i32 {
    text.encode_utf16().fold(0i32, |hash, unit| hash.wrapping_mul(31).wrapping_add(i32::from(unit)))
}

#[cfg(feature = "bif-datasource")]
fn render_sql(sql: &str, params: &[QueryParam]) -> String {
    let mut rendered = String::with_capacity(sql.len());
    let mut parameter_index = 0;
    let mut in_string = false;
    for character in sql.chars() {
        if character == '\'' {
            in_string = !in_string;
        }
        if character == '?' && !in_string {
            if let Some(parameter) = params.get(parameter_index) {
                rendered.push_str(&sql_literal(parameter));
                parameter_index += 1;
                continue;
            }
        }
        rendered.push(character);
    }
    rendered
}

/// How BoxLang writes a parameter into the `sql` of the result details: text and untyped values between
/// quotes, as they are, a value of a numeric SQL type as a number, `bit` as 1 or 0, `boolean` as `true` or
/// `false`, and a null as the text `'null'`.
#[cfg(feature = "bif-datasource")]
fn sql_literal(parameter: &QueryParam) -> String {
    let sql_type = parameter.sql_type.as_deref().map(|t| t.to_ascii_lowercase());
    let sql_type = sql_type.as_deref().map(|t| t.strip_prefix("cf_sql_").unwrap_or(t));
    let numeric = matches!(
        sql_type,
        Some("integer" | "int" | "smallint" | "tinyint" | "bigint" | "float" | "double" | "decimal" | "numeric" | "real" | "money" | "smallmoney")
    );
    match &parameter.value {
        SqlValue::Null => "'null'".to_string(),
        SqlValue::Bool(value) if sql_type == Some("bit") => if *value { "1" } else { "0" }.to_string(),
        SqlValue::Bool(value) if sql_type == Some("boolean") => value.to_string(),
        SqlValue::Int(value) if numeric => value.to_string(),
        SqlValue::Float(value) if numeric => value.to_string(),
        SqlValue::Bool(value) => format!("'{value}'"),
        SqlValue::Int(value) => format!("'{value}'"),
        SqlValue::Float(value) => format!("'{value}'"),
        // BoxLang puts the text between quotes as it is, without doubling a quote inside it.
        SqlValue::Text(value) => format!("'{value}'"),
        SqlValue::Bytes(value) => format!("'{}'", String::from_utf8_lossy(value)),
    }
}

#[cfg(feature = "bif-datasource")]
pub(crate) fn query_result_to_struct(
    vm: &mut dyn BxVM,
    query: BxQuery,
    column_key: Option<&str>,
) -> Result<BxValue, String> {
    let column_key = column_key.ok_or_else(|| {
        "You must define a `columnKey` option when using `returnType: struct`.".to_string()
    })?;
    let key_index = query
        .columns
        .iter()
        .position(|column| column.name.eq_ignore_ascii_case(column_key));
    let outer_id = vm.struct_new();
    // BoxLang only notices an unknown key column when it reads the first row, and says so in Java's words.
    let key_index = match key_index {
        Some(index) => index,
        None if query.record_count == 0 => return Ok(BxValue::new_ptr(outer_id)),
        None => return Err("element cannot be mapped to a null key".to_string()),
    };
    for row_idx in 0..query.record_count {
        let key_value = query
            .data
            .get(key_index)
            .and_then(|data| data.get(row_idx))
            .cloned()
            .unwrap_or(SqlValue::Null);
        let key_value = sql_to_bx(vm, &key_value);
        let key = vm.to_string(key_value);
        let array_id = match vm.struct_get(outer_id, &key).as_gc_id() {
            Some(array_id) if vm.is_array_value(BxValue::new_ptr(array_id)) => array_id,
            _ => {
                let array_id = vm.array_new();
                vm.struct_set(outer_id, &key, BxValue::new_ptr(array_id));
                array_id
            }
        };
        let row_id = vm.struct_new_ordered();
        for (col_idx, col) in query.columns.iter().enumerate() {
            let val = query
                .data
                .get(col_idx)
                .and_then(|data| data.get(row_idx))
                .cloned()
                .unwrap_or(SqlValue::Null);
            let bx = sql_to_bx(vm, &val);
            vm.struct_set(row_id, &col.name, bx);
        }
        vm.array_push(array_id, BxValue::new_ptr(row_id));
    }
    Ok(BxValue::new_ptr(outer_id))
}

#[cfg(feature = "bif-datasource")]
fn parse_col_type(s: &str) -> QueryColumnType {
    match s.to_lowercase().as_str() {
        "varchar" | "string" | "cf_sql_varchar" | "cf_sql_char" | "cf_sql_longvarchar" => {
            QueryColumnType::Varchar
        }
        "integer" | "int" | "cf_sql_integer" | "cf_sql_smallint" | "cf_sql_tinyint" => {
            QueryColumnType::Integer
        }
        "bigint" | "cf_sql_bigint" => QueryColumnType::BigInt,
        "double" | "float" | "cf_sql_double" | "cf_sql_float" | "cf_sql_real" => {
            QueryColumnType::Double
        }
        "decimal" | "numeric" | "cf_sql_decimal" | "cf_sql_numeric" | "cf_sql_money" => {
            QueryColumnType::Decimal
        }
        "boolean" | "bit" | "cf_sql_bit" => QueryColumnType::Boolean,
        "date" | "cf_sql_date" => QueryColumnType::Date,
        "timestamp" | "datetime" | "cf_sql_timestamp" => QueryColumnType::Timestamp,
        "blob" | "binary" | "cf_sql_blob" | "cf_sql_binary" | "cf_sql_varbinary" => {
            QueryColumnType::Blob
        }
        other => QueryColumnType::Other(other.to_string()),
    }
}

#[cfg(all(test, feature = "bif-datasource"))]
mod timeout_tests {
    use super::*;
    use crate::datasource::traits::{Canceller, DbConnection, QueryResult};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    /// A connection whose statement runs until it is cancelled, or for `limit` when it never is.
    struct Slow {
        cancelled: Arc<AtomicBool>,
        cancellable: bool,
        limit: Duration,
    }

    impl DbConnection for Slow {
        fn execute(&mut self, _sql: &str, _params: &[QueryParam]) -> Result<QueryResult, String> {
            let start = Instant::now();
            while start.elapsed() < self.limit {
                if self.cancelled.load(Ordering::SeqCst) {
                    return Err("canceled".to_string());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(QueryResult::default())
        }

        fn canceller(&self) -> Canceller {
            let (cancelled, cancellable) = (self.cancelled.clone(), self.cancellable);
            Box::new(move || {
                if cancellable {
                    cancelled.store(true, Ordering::SeqCst);
                }
            })
        }
    }

    #[test]
    fn a_cancellable_statement_stops_when_the_time_is_up() {
        let mut conn = Slow { cancelled: Arc::default(), cancellable: true, limit: Duration::from_secs(30) };
        let started = Instant::now();
        let error = run_on_connection_with_timeout(&mut conn, "x", &[], Duration::from_millis(100)).unwrap_err();
        assert!(error.contains("timeout"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_statement_that_cannot_be_cancelled_still_fails_when_it_overran() {
        let mut conn = Slow { cancelled: Arc::default(), cancellable: false, limit: Duration::from_millis(300) };
        let error = run_on_connection_with_timeout(&mut conn, "x", &[], Duration::from_millis(50)).unwrap_err();
        assert!(error.contains("timeout"), "{error}");
    }

    /// Against each live server (see `datasource::drivers::live`): a statement that sleeps 3 seconds
    /// fails under a timeout of 1 second, and the connection works afterwards.
    #[test]
    fn live_timeout_stops_a_sleeping_statement() {
        for engine in crate::datasource::drivers::live::ENGINES {
            let Some(config) = crate::datasource::drivers::live::config(engine) else { continue };
            let driver = crate::datasource::drivers::create(&config).unwrap_or_else(|e| panic!("{engine}: {e}"));
            let sleep = match engine {
                "postgresql" => "SELECT pg_sleep(3)",
                "mssql" => "WAITFOR DELAY '00:00:03'",
                "mariadb" => "SELECT SLEEP(3)",
                _ => "SELECT SLEEP(3)",
            };
            let error = execute_with_timeout(driver.as_ref(), sleep, &[], Some(Duration::from_secs(1))).unwrap_err();
            assert!(error.contains("timeout"), "{engine}: {error}");
            assert!(driver.execute("SELECT 1", &[]).is_ok(), "{engine}: usable after a timeout");
        }
    }

    #[test]
    fn a_statement_in_time_returns_its_result() {
        let mut conn = Slow { cancelled: Arc::default(), cancellable: true, limit: Duration::from_millis(10) };
        assert!(run_on_connection_with_timeout(&mut conn, "x", &[], Duration::from_secs(5)).is_ok());
    }
}

/// Tests of the default cache key of a query.
#[cfg(all(test, feature = "bif-datasource"))]
mod cache_key_tests {
    use super::*;

    /// Oracle case 31: the default key of a cached query, decoded from BoxLang's own output.
    /// `SELECT * FROM qc WHERE id = ?` with `[ 2 ]` on `jdbcoracle` is `BL_QUERY_` + `1444305602` + `33` + `238962745`.
    #[test]
    fn default_cache_key_matches_boxlang() {
        let params = [QueryParam { value: SqlValue::Int(2), sql_type: None }];
        assert_eq!(
            default_cache_key("SELECT * FROM qc WHERE id = ?", &params, "jdbcoracle", None, None),
            "BL_QUERY_144430560233238962745"
        );
        // MatchBox holds the number 2 as a decimal; BoxLang binds it as an Integer.
        let decimal = [QueryParam { value: SqlValue::Float(2.0), sql_type: None }];
        assert_eq!(java_list_hash(&decimal), java_list_hash(&params));
        assert_eq!(java_list_hash(&[]), 1, "the hash of an empty list");
    }

    /// The user name and the password add their own hashes, in that order.
    #[test]
    fn default_cache_key_adds_credentials() {
        let base = default_cache_key("SELECT 1", &[], "ds", None, None);
        let with = default_cache_key("SELECT 1", &[], "ds", Some("u"), Some("p"));
        assert_eq!(with, format!("{base}{}{}", java_string_hash("u"), java_string_hash("p")));
    }
}
