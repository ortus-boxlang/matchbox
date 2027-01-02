//! The objects a query event hands to its listeners.
//!
//! BoxLang announces `onQueryBuild`, `preQueryExecute`, `postQueryExecute` and `onQueryExecuteError` with a
//! `context`, a `pendingQuery` and, after the statement ran, an `executedQuery`. They are Java objects there;
//! here they are native objects with the same methods. They hold plain Rust data only, because the collector
//! does not trace values kept inside a native object.

use std::cell::RefCell;
use std::rc::Rc;

use super::traits::{QueryParam};

use crate::query::{QueryColumn, QueryResult, SqlValue};
use crate::query::{BxQuery, sql_to_bx};
use crate::types::{BxNativeObject, BxVM, BxValue};

/// What a finished statement reports. The `result` details of `queryExecute` and
/// `ExecutedQuery.getQueryMeta()` are both built from it.
#[derive(Debug, Clone)]
pub struct ResultDetails {
    /// The SQL as written, with `?` placeholders.
    pub sql: String,
    /// The bound values, in order.
    pub params: Vec<QueryParam>,
    /// The columns of the result.
    pub columns: Vec<QueryColumn>,
    /// Rows returned, or rows changed by a statement that changes rows.
    pub record_count: usize,
    /// Whether the rows came from the query cache.
    pub cached: bool,
    /// The cache key the call named, if any.
    pub cache_key: Option<String>,
    /// The name of the cache the rows came from, set only when `cached` is true.
    pub cache_provider: Option<String>,
    /// The cache timeout the call named, in seconds.
    pub cache_timeout: Option<f64>,
    /// The cache idle timeout the call named, in seconds.
    pub cache_last_access_timeout: Option<f64>,
    /// Name of the datasource, `dbtype` for a query of queries.
    pub datasource: String,
    /// Rows an `INSERT`, `UPDATE` or `DELETE` changed.
    pub update_count: Option<usize>,
    /// The key the database generated for an `INSERT`.
    pub generated_key: Option<SqlValue>,
}

/// Wraps `object` as a native object value.
fn native(vm: &mut dyn BxVM, object: impl BxNativeObject + 'static) -> BxValue {
    BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(object))))
}

/// A string value.
fn string(vm: &mut dyn BxVM, text: String) -> BxValue {
    BxValue::new_ptr(vm.string_new(text))
}

/// The `context` of an event: the execution context BoxLang passes along. MatchBox has no object to show for it
/// that a listener could use, so it is a plain object that answers to nothing.
#[derive(Debug)]
pub struct QueryContext;

impl BxNativeObject for QueryContext {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn display_string(&self) -> Option<String> {
        Some("QueryContext".to_string())
    }

    /// # Errors
    /// Always: the context has no methods.
    fn call_method(&mut self, _vm: &mut dyn BxVM, _id: usize, name: &str, _args: &[BxValue]) -> Result<BxValue, String> {
        Err(format!("The query context has no method {name}"))
    }
}

/// The datasource of a pending query: `getOriginalName()` and `getUniqueName()`.
#[derive(Debug)]
pub struct DataSourceRef {
    /// Name of the datasource.
    name: String,
}

impl BxNativeObject for DataSourceRef {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn display_string(&self) -> Option<String> {
        Some(self.name.clone())
    }

    /// `getOriginalName()` and `getUniqueName()` are the datasource name.
    ///
    /// # Errors
    /// Fails for any other method.
    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, _args: &[BxValue]) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            "getoriginalname" | "getuniquename" | "tostring" => Ok(string(vm, self.name.clone())),
            _ => Err(format!("The datasource has no method {name}")),
        }
    }
}

/// A query about to run (BoxLang's `PendingQuery`).
#[derive(Debug)]
pub struct PendingQuery {
    /// The SQL as written.
    original_sql: String,
    /// The SQL with the bound values written into it.
    sql_with_values: String,
    /// The bound values.
    parameters: Vec<QueryParam>,
    /// The key the query is cached under.
    cache_key: String,
    /// Name of the datasource.
    datasource: String,
}

impl PendingQuery {
    /// A pending query for `original_sql` and its bound `parameters` on `datasource`.
    pub fn new(original_sql: String, sql_with_values: String, parameters: Vec<QueryParam>, cache_key: String, datasource: String) -> Self {
        PendingQuery { original_sql, sql_with_values, parameters, cache_key, datasource }
    }
}

impl BxNativeObject for PendingQuery {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn display_string(&self) -> Option<String> {
        Some(self.original_sql.clone())
    }

    /// `getOriginalSql()`, `getSQLWithParamValues()`, `getParameterValues()`, `getCacheKey()`, `getDataSource()`
    /// and `getContext()`, as BoxLang's `PendingQuery` has them.
    ///
    /// # Errors
    /// Fails for any other method.
    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, _args: &[BxValue]) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            "getoriginalsql" | "getsql" => Ok(string(vm, self.original_sql.clone())),
            "getsqlwithparamvalues" => Ok(string(vm, self.sql_with_values.clone())),
            "getparametervalues" => {
                let array = vm.array_new();
                for parameter in &self.parameters {
                    let value = sql_to_bx(vm, &parameter.value);
                    vm.array_push(array, value);
                }
                Ok(BxValue::new_ptr(array))
            }
            "getcachekey" => Ok(string(vm, self.cache_key.clone())),
            "getdatasource" => Ok(native(vm, DataSourceRef { name: self.datasource.clone() })),
            "getcontext" => Ok(native(vm, QueryContext)),
            _ => Err(format!("The pending query has no method {name}")),
        }
    }
}

/// A query that ran (BoxLang's `ExecutedQuery`).
#[derive(Debug)]
pub struct ExecutedQuery {
    /// What the statement reported.
    details: ResultDetails,
    /// The rows it returned.
    result: QueryResult,
}

impl ExecutedQuery {
    /// An executed query with its `details` and `result`. A statement that changed rows has no result set:
    /// its `getResults()` is empty, however many rows it changed.
    pub fn new(details: ResultDetails, mut result: QueryResult) -> Self {
        if details.update_count.is_some() {
            result.rows.clear();
        }
        ExecutedQuery { details, result }
    }
}

impl BxNativeObject for ExecutedQuery {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn display_string(&self) -> Option<String> {
        Some(self.details.sql.clone())
    }

    /// `getResults()`, `getResultsAsArray()`, `getResultsAsStruct( key )`, `getRecordCount()`, `getQueryMeta()` and
    /// `getGeneratedKey()`, as BoxLang's `ExecutedQuery` has them.
    ///
    /// # Errors
    /// Fails for any other method, or when `getResultsAsStruct` gets no valid key.
    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            "getresults" => Ok(native(vm, BxQuery::from_result(self.result.clone()))),
            "getresultsasarray" => crate::bifs::datasource::query_result_to_array(vm, BxQuery::from_result(self.result.clone())),
            "getresultsasstruct" => {
                let key = args.first().map(|key| vm.to_string(*key));
                crate::bifs::datasource::query_result_to_struct(vm, BxQuery::from_result(self.result.clone()), key.as_deref())
            }
            "getrecordcount" => Ok(BxValue::new_number(self.result.rows.len() as f64)),
            "getquerymeta" => Ok(BxValue::new_ptr(crate::bifs::datasource::query_result_metadata(vm, &self.details))),
            "getgeneratedkey" => Ok(match &self.details.generated_key {
                Some(key) => sql_to_bx(vm, key),
                None => BxValue::new_null(),
            }),
            _ => Err(format!("The executed query has no method {name}")),
        }
    }
}

/// Wraps `object` as a native object value, for the objects other modules define.
pub fn native_value(vm: &mut dyn BxVM, object: impl BxNativeObject + 'static) -> BxValue {
    native(vm, object)
}

/// A new `context` object for an event.
pub fn context_object(vm: &mut dyn BxVM) -> BxValue {
    native(vm, QueryContext)
}

/// A new datasource object, as `getDataSource()` returns.
pub fn data_source_object(vm: &mut dyn BxVM, name: &str) -> BxValue {
    native(vm, DataSourceRef { name: name.to_string() })
}

/// A new `pendingQuery` object for an event.
pub fn pending_query_object(vm: &mut dyn BxVM, pending: PendingQuery) -> BxValue {
    native(vm, pending)
}

/// A new `executedQuery` object for an event.
pub fn executed_query_object(vm: &mut dyn BxVM, executed: ExecutedQuery) -> BxValue {
    native(vm, executed)
}
