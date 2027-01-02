//! The `query*` BIFs that build and change a query in memory: `queryNew`, `queryAddRow`, `querySetCell` and
//! the rest. They are part of every build; running SQL lives in [`super::datasource`].

use std::cell::RefCell;
use std::rc::Rc;

use crate::query::{BxQuery, QueryColumn, QueryColumnType, bx_to_sql};
use crate::types::{BxVM, BxValue};

/// Implements `queryNew( columnList, [columnTypeList], [rowData] )`: a new query with those columns and rows.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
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

/// Reads a column list argument: a comma list or an array of names.
///
/// # Errors
/// Fails when the value is neither a string nor an array of strings.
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

/// Adds the rows of `rowData` (an array of structs or arrays, or one struct) to `query`.
///
/// # Errors
/// Fails when a row is not a struct or an array.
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

/// Adds one row from a struct keyed by column name.
///
/// # Errors
/// Fails when the struct cannot be read.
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

/// Adds one row from an array of cells in column order.
///
/// # Errors
/// Fails when the array cannot be read.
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

/// Adds one row whose first cell is `row` and whose other cells are null.
fn add_query_scalar_row(query: &mut BxQuery, row: BxValue, vm: &dyn BxVM) {
    query.data[0].push(bx_to_sql(vm, row));
    query.record_count += 1;
}

/// Implements `queryAddRow( query, [rowData] )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_add_row(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryAddRow() expects a query: (query [, rows])".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryAddRow() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "addrow", &args[1..])
}

/// Implements `queryColumnData( query, columnName )`: the cells of one column as an array.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_column_data(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryColumnData() expects 2 arguments: (query, columnName)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryColumnData() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "columndata", &args[1..])
}

/// Implements `queryColumnList( query )`: the column names as a comma list.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_column_list(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryColumnList() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryColumnList() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "columnlist", &[])
}

/// Implements `queryClear( query )`: removes every row.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_clear(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryClear() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryClear() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "clear", &[])
}

/// Implements `queryColumnArray( query )`: the column names as an array.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_column_array(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryColumnArray() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryColumnArray() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "columnarray", &[])
}

/// Implements `queryColumnCount( query )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_column_count(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryColumnCount() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryColumnCount() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "columncount", &[])
}

/// Implements `queryColumnExists( query, column )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_column_exists(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryColumnExists() expects 2 arguments: (query, columnName)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryColumnExists() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "columnexists", &args[1..])
}

/// Implements `queryKeyExists( query, key )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_key_exists(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryKeyExists() expects 2 arguments: (query, key)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryKeyExists() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "keyexists", &args[1..])
}

/// Implements `queryRecordCount( query )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_record_count(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryRecordCount() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryRecordCount() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "recordcount", &[])
}

/// Implements `queryRowData( query, rowNumber )`: one row as a struct.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_row_data(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryRowData() expects 2 arguments: (query, rowNumber)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryRowData() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "getrow", &args[1..])
}

/// Implements `queryReverse( query )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_reverse(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryReverse() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryReverse() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "reverse", &[])
}

/// Implements `queryRowSwap( query, source, destination )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_row_swap(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("queryRowSwap() expects 3 arguments: (query, source, destination)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryRowSwap() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "rowswap", &args[1..])
}

/// Implements `querySlice( query, offset, [length] )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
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

/// Implements `queryDeleteColumn( query, column )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_delete_column(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryDeleteColumn() expects 2 arguments: (query, columnName)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryDeleteColumn() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "deletecolumn", &args[1..])
}

/// Implements `queryDeleteRow( query, row )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_delete_row(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryDeleteRow() expects 2 arguments: (query, row)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryDeleteRow() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "deleterow", &args[1..])
}

/// Implements `queryAddColumn( query, columnName, [datatype], [array] )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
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

/// Implements `queryAppend( query1, query2 )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_append(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryAppend() expects 2 arguments: (query1, query2)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryAppend() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "append", &args[1..])
}

/// Implements `queryPrepend( query1, query2 )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_prepend(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("queryPrepend() expects 2 arguments: (query1, query2)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryPrepend() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "prepend", &args[1..])
}

/// Implements `queryGetCell( query, column, [row] )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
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

/// Implements `querySetCell( query, column, value, [row] )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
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

/// Implements `queryInsertAt( query, value, position )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_insert_at(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("queryInsertAt() expects 3 arguments: (query, value, position)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryInsertAt() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "insertat", &args[1..])
}

/// Implements `querySetRow( query, [rowNumber], rowData )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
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

/// Implements `queryCurrentRow( query )`.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_current_row(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryCurrentRow() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryCurrentRow() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "currentrow", &[])
}

/// Implements `queryGetResult( query )`: the result metadata of the query.
///
/// # Errors
/// Fails when the first argument is not a query or an argument is missing or invalid.
pub fn query_get_result(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryGetResult() expects 1 argument: (query)".to_string());
    }
    let query_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "queryGetResult() first argument must be a query object".to_string())?;
    vm.native_object_call_method(query_id, "getresult", &[])
}

/// The column type a `queryNew` type name stands for. Unknown names keep their text.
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

