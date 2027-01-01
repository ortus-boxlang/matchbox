//! The BoxLang query type: [`BxQuery`], its columns and the conversions between cells and VM values.
//!
//! It is part of every build. Database drivers ([`crate::datasource`]), query of queries and the
//! `query*` BIFs all build on it.

mod types;

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use crate::cache::portable::{PortableCell, PortableQuery};
use crate::types::{BxNativeObject, BxVM, BxValue};
pub use types::{QueryColumn, QueryColumnType, QueryResult, SqlValue};

/// Brand `native_object_data` uses to recognize a [`BxQuery`].
pub const QUERY_BRAND: &str = "matchbox.query";

/// A BoxLang query result object, stored column-major: `data[col_idx][row_idx]`.
pub struct BxQuery {
    pub columns: Vec<QueryColumn>,
    /// Column-major storage: `data[col_idx][row_idx]`
    pub data: Vec<Vec<SqlValue>>,
    pub record_count: usize,
    /// The row that a bare column read (`q.col`) and a column write (`q.col = v`) address, 1-based.
    /// It is 1 at rest and follows the row while a `for ( row in q )` loop runs.
    pub current_row: usize,
}

impl BxQuery {
    /// The 0-based row index `value` names, as BoxLang's `Query` members take it.
    ///
    /// # Errors
    /// Fails with BoxLang's message when the number is negative or not below the row count.
    fn row_index(&self, value: BxValue) -> Result<usize, String> {
        let row = value.as_number() as i64;
        usize::try_from(row)
            .ok()
            .filter(|row| *row < self.record_count)
            .ok_or_else(|| format!("Row index {row} is out of bounds for query of size {}", self.record_count))
    }

    /// The row at the 0-based `row_idx` as an ordered struct keyed by column name.
    fn row_struct(&self, vm: &mut dyn BxVM, row_idx: usize) -> BxValue {
        let struct_id = vm.struct_new_ordered();
        for (col_idx, col) in self.columns.iter().enumerate() {
            let value = self.data.get(col_idx).and_then(|column| column.get(row_idx)).cloned().unwrap_or(SqlValue::Null);
            let bx_value = sql_to_bx(vm, &value);
            vm.struct_set(struct_id, &col.name, bx_value);
        }
        BxValue::new_ptr(struct_id)
    }

    /// An ordered struct that holds, for each column, its cell in the current row. BoxLang's `getColumns()` and
    /// `cloneColumns()` hold its `QueryColumn` objects there, which read as that cell.
    fn column_struct(&self, vm: &mut dyn BxVM) -> BxValue {
        self.row_struct(vm, self.current_row.saturating_sub(1))
    }

    /// Adds `count` rows whose cells are all null.
    fn push_empty_rows(&mut self, count: usize) {
        for column in &mut self.data {
            column.resize(column.len() + count, SqlValue::Null);
        }
        self.record_count += count;
    }

    /// Adds one row whose cells are the values of the struct `struct_id` by column name; a column the struct lacks is null.
    fn push_row_from_struct(&mut self, vm: &mut dyn BxVM, struct_id: usize) {
        for (column_index, column) in self.columns.iter().enumerate() {
            let value = if vm.struct_key_exists(struct_id, &column.name) {
                let found = vm.struct_get(struct_id, &column.name);
                bx_to_sql(vm, found)
            } else {
                SqlValue::Null
            };
            if column_index < self.data.len() {
                self.data[column_index].push(value);
            }
        }
        self.record_count += 1;
    }

    pub fn new(columns: Vec<QueryColumn>) -> Self {
        let num_cols = columns.len();
        BxQuery {
            columns,
            data: vec![Vec::new(); num_cols],
            record_count: 0,
            current_row: 1,
        }
    }

    pub fn from_result(result: QueryResult) -> Self {
        let num_cols = result.columns.len();
        let mut data: Vec<Vec<SqlValue>> = vec![Vec::new(); num_cols];
        for row in &result.rows {
            for (col_idx, val) in row.iter().enumerate() {
                if col_idx < num_cols {
                    data[col_idx].push(val.clone());
                }
            }
        }
        let record_count = result.rows.len();
        BxQuery {
            columns: result.columns,
            data,
            record_count,
            current_row: 1,
        }
    }

    /// An owned copy of this query that holds no VM handles, for a cache that several VMs share.
    pub fn to_portable(&self) -> PortableQuery {
        let tag = |t: &QueryColumnType| match t {
            QueryColumnType::Other(name) => format!("other:{name}"),
            known => col_type_name(known).to_string(),
        };
        let cell = |v: &SqlValue| match v {
            SqlValue::Null => PortableCell::Null,
            SqlValue::Bool(b) => PortableCell::Bool(*b),
            SqlValue::Int(i) => PortableCell::Int(*i),
            SqlValue::Float(f) => PortableCell::Float(*f),
            SqlValue::Text(t) => PortableCell::Text(t.clone()),
            SqlValue::Bytes(b) => PortableCell::Bytes(b.clone()),
        };
        PortableQuery {
            columns: self.columns.iter().map(|c| (c.name.clone(), tag(&c.col_type))).collect(),
            data: self.data.iter().map(|column| column.iter().map(cell).collect()).collect(),
            record_count: self.record_count,
        }
    }

    /// Builds a query from the copy [`BxQuery::to_portable`] made. The current row starts at 1.
    pub fn from_portable(portable: &PortableQuery) -> Self {
        let col_type = |tag: &str| match tag.strip_prefix("other:") {
            Some(name) => QueryColumnType::Other(name.to_string()),
            None => parse_col_type(tag),
        };
        let cell = |c: &PortableCell| match c {
            PortableCell::Null => SqlValue::Null,
            PortableCell::Bool(b) => SqlValue::Bool(*b),
            PortableCell::Int(i) => SqlValue::Int(*i),
            PortableCell::Float(f) => SqlValue::Float(*f),
            PortableCell::Text(t) => SqlValue::Text(t.clone()),
            PortableCell::Bytes(b) => SqlValue::Bytes(b.clone()),
        };
        BxQuery {
            columns: portable.columns.iter().map(|(name, tag)| QueryColumn { name: name.clone(), col_type: col_type(tag) }).collect(),
            data: portable.data.iter().map(|column| column.iter().map(cell).collect()).collect(),
            record_count: portable.record_count,
            current_row: 1,
        }
    }

    /// The rows of this query as a driver result, so the code that builds a query from a result can
    /// rebuild one from a cached copy.
    pub fn to_result(&self) -> QueryResult {
        let rows = (0..self.record_count).map(|row| self.data.iter().map(|column| column[row].clone()).collect()).collect();
        QueryResult { columns: self.columns.clone(), rows, update_count: None, generated_key: None }
    }

    /// Returns the index of the column called `name` (case-insensitive), if the query has one.
    fn col_index(&self, name: &str) -> Option<usize> {
        let lower = name.to_lowercase();
        self.columns
            .iter()
            .position(|c| c.name.to_lowercase() == lower)
    }
}

/// A reference to one column of a query, the value behind `q.col` when it is the base of `q.col[ n ]`.
///
/// Only the VM creates it, for the bracket forms that need the column itself (`q.col[ 2 ]` and
/// `q.col[ 2 ] = v`). Every other `q.col` reads the cell of the current row, so the reference
/// never reaches user code as a stored value. `[ n ]` reads and writes row `n` (1-based).
pub struct BxQueryColumn {
    /// Heap id of the owning query object.
    query_id: usize,
    /// Name of the column, as the query spells it.
    column: String,
}

impl BxQueryColumn {
    /// Creates a reference to `column` of the query held at heap id `query_id`.
    pub fn new(query_id: usize, column: String) -> Self {
        BxQueryColumn { query_id, column }
    }
}

impl fmt::Debug for BxQueryColumn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<query column {}>", self.column)
    }
}

impl BxNativeObject for BxQueryColumn {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    /// Marks the object as a query column for the VM's index handling.
    fn native_data(&self, kind: &str) -> Option<*mut std::ffi::c_void> {
        (kind == "matchbox.query_column").then_some(self as *const Self as *mut std::ffi::c_void)
    }

    /// `getCell( row )` and `setCell( row, value )` address one row of the column; `columnData()`
    /// returns the whole column as an array.
    ///
    /// # Errors
    /// Fails when the method is unknown or the row is out of range.
    fn call_method(
        &mut self,
        vm: &mut dyn BxVM,
        _id: usize,
        name: &str,
        args: &[BxValue],
    ) -> Result<BxValue, String> {
        let column = BxValue::new_ptr(vm.string_new(self.column.clone()));
        match name.to_lowercase().as_str() {
            "getcell" if args.len() == 1 => {
                vm.native_object_call_method(self.query_id, "cell", &[column, args[0]])
            }
            "setcell" if args.len() == 2 => {
                vm.native_object_call_method(self.query_id, "setcell", &[column, args[1], args[0]])
            }
            "columndata" => vm.native_object_call_method(self.query_id, "columndata", &[column]),
            _ => Err(format!("Unknown query column method: {}", name)),
        }
    }
}

impl fmt::Debug for BxQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "<query recordCount={} columns={}>",
            self.record_count,
            self.columns.len()
        )
    }
}

impl BxNativeObject for BxQuery {
    fn native_data(&self, kind: &str) -> Option<*mut std::ffi::c_void> {
        (kind == QUERY_BRAND).then_some(self as *const Self as *mut std::ffi::c_void)
    }

    fn get_property(&self, name: &str) -> BxValue {
        match name.to_lowercase().as_str() {
            "recordcount" => BxValue::new_number(self.record_count as f64),
            "columncount" => BxValue::new_number(self.columns.len() as f64),
            "currentrow" => BxValue::new_number(self.current_row as f64),
            _ => BxValue::new_null(),
        }
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(
        &mut self,
        vm: &mut dyn BxVM,
        _id: usize,
        name: &str,
        args: &[BxValue],
    ) -> Result<BxValue, String> {
        match name.to_lowercase().as_str() {
            // The same operations under the names of BoxLang's `Query` class.
            "getcolumndata" | "getcolumndataasarray" => self.call_method(vm, _id, "columndata", args),
            // BoxLang answers a `QueryColumn`, which scripts use as an array of the column's values
            // (`isArray`, `arrayLen`, `col[ n ]`, `arrayMap`, `jsonSerialize`). Here it is that array, a copy
            // taken now: it does not follow rows added later and writing to it does not change the query.
            "getcolumn" => {
                let column = args.first().map(|name| vm.to_string(*name)).unwrap_or_default();
                if self.col_index(&column).is_none() {
                    return Err(format!("Column '{column}' does not exist in query"));
                }
                self.call_method(vm, _id, "columndata", args)
            }
            "getcolumnarray" => self.call_method(vm, _id, "columnarray", args),
            // 1-based, like BoxLang. A row past the end has a message of its own there, and one before the
            // start names the 0-based index.
            "rowdata" => {
                let row = args.first().ok_or_else(|| "rowData() requires a row number argument (1-based)".to_string())?.as_number() as i64;
                if row > self.record_count as i64 {
                    return Err("Row number outside of query row range.".to_string());
                }
                let row_idx = usize::try_from(row - 1)
                    .map_err(|_| format!("Row index {} is out of bounds for query of size {}", row - 1, self.record_count))?;
                Ok(self.row_struct(vm, row_idx))
            }
            "addemptyrow" | "addrows" | "adddata" => self.call_method(vm, _id, "addrow", args),
            "hascolumn" => self.call_method(vm, _id, "columnexists", args),
            "hascolumns" => Ok(BxValue::new_bool(!self.columns.is_empty())),
            "getboxtypename" => Ok(BxValue::new_ptr(vm.string_new("Query".to_string()))),
            // `getColumnIndex` counts from 0 and answers -1 for an unknown column, `findColumn` counts
            // from 1 and answers 0, like BoxLang's Query.
            "getcolumnindex" | "findcolumn" => {
                let column = args.first().map(|name| vm.to_string(*name)).unwrap_or_default();
                let find = name.eq_ignore_ascii_case("findcolumn");
                Ok(BxValue::new_integer(match self.col_index(&column) {
                    Some(index) => index as i64 + i64::from(find),
                    None => if find { 0 } else { -1 },
                }))
            }
            // A copy: changing it leaves this query as it was.
            "duplicate" | "tomodifiable" | "tounmodifiable" => {
                let copy = BxQuery { columns: self.columns.clone(), data: self.data.clone(), record_count: self.record_count, current_row: 1 };
                Ok(BxValue::new_ptr(vm.native_object_new(std::rc::Rc::new(std::cell::RefCell::new(copy)))))
            }
            // Renames the columns, in order, to the names in the array.
            "setcolumnnames" => {
                let names_id = args.first().and_then(|names| names.as_gc_id()).filter(|_| args.first().is_some_and(|names| vm.is_array_value(*names))).ok_or_else(|| "setColumnNames() requires an array of names".to_string())?;
                for index in 0..self.columns.len().min(vm.array_len(names_id)) {
                    self.columns[index].name = vm.to_string(vm.array_get(names_id, index));
                }
                Ok(BxValue::new_ptr(_id))
            }
            "len" | "length" | "size" => Ok(BxValue::new_number(self.record_count as f64)),
            "toset" => {
                let set_id = vm.array_new();
                for row_idx in 0..self.record_count {
                    let row_id = vm.struct_new_ordered();
                    for (col_idx, column) in self.columns.iter().enumerate() {
                        let value = self
                            .data
                            .get(col_idx)
                            .and_then(|column_data| column_data.get(row_idx))
                            .map(|value| sql_to_bx(vm, value))
                            .unwrap_or_else(BxValue::new_null);
                        vm.struct_set(row_id, &column.name, value);
                    }
                    vm.array_push(set_id, BxValue::new_ptr(row_id));
                }
                Ok(BxValue::new_ptr(set_id))
            }
            "columnlist" | "getcolumnlist" => {
                let list: String = self
                    .columns
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                Ok(BxValue::new_ptr(vm.string_new(list)))
            }
            "columndata" => {
                if args.is_empty() {
                    return Err("columnData() requires a column name argument".to_string());
                }
                let col_name = vm.to_string(args[0]);
                let col_idx = self
                    .col_index(&col_name)
                    .ok_or_else(|| format!("Column '{}' not found", col_name))?;
                let arr_id = vm.array_new();
                for val in &self.data[col_idx] {
                    let bx = sql_to_bx(vm, val);
                    vm.array_push(arr_id, bx);
                }
                Ok(BxValue::new_ptr(arr_id))
            }
            "setcurrentrow" => {
                // Internal: the VM moves the row while a `for` loop walks the query.
                let row = args.first().map_or(1.0, |row| row.as_number()) as usize;
                self.current_row = row.max(1);
                Ok(BxValue::new_null())
            }
            "cell" => {
                // Internal: `q.col` and `q.col[ n ]`. BoxLang gives an empty string for a row the query
                // does not have (an empty query, or `q.col[ 9 ]`), where `getCell` throws.
                let col_name = vm.to_string(args[0]);
                let col_idx = self
                    .col_index(&col_name)
                    .ok_or_else(|| format!("Column '{}' not found", col_name))?;
                let row_num = args.get(1).map_or(self.current_row, |row| row.as_number() as usize);
                match row_num.checked_sub(1).and_then(|row| self.data[col_idx].get(row)) {
                    Some(value) => {
                        let value = value.clone();
                        Ok(sql_to_bx(vm, &value))
                    }
                    None => Ok(BxValue::new_ptr(vm.string_new(String::new()))),
                }
            }
            "columnref" => {
                if args.is_empty() {
                    return Err("columnRef() requires a column name argument".to_string());
                }
                let col_name = vm.to_string(args[0]);
                let col_idx = self
                    .col_index(&col_name)
                    .ok_or_else(|| format!("Column '{}' not found", col_name))?;
                let column = BxQueryColumn::new(_id, self.columns[col_idx].name.clone());
                Ok(BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(column)))))
            }
            "getrow" => {
                if args.is_empty() {
                    return Err("getRow() requires a row number argument (1-based)".to_string());
                }
                let row_num = args[0].as_number() as usize;
                if row_num == 0 || row_num > self.record_count {
                    return Err(format!(
                        "Row {} out of range (1..{})",
                        row_num, self.record_count
                    ));
                }
                let row_idx = row_num - 1;
                let struct_id = vm.struct_new_ordered();
                for (col_idx, col) in self.columns.iter().enumerate() {
                    let val = self
                        .data
                        .get(col_idx)
                        .and_then(|col_data| col_data.get(row_idx))
                        .cloned()
                        .unwrap_or(SqlValue::Null);
                    let bx = sql_to_bx(vm, &val);
                    vm.struct_set(struct_id, &col.name, bx);
                }
                Ok(BxValue::new_ptr(struct_id))
            }
            // 0-based, like BoxLang: `getRowAsStruct( 0 )` is the first row.
            "getrowasstruct" | "getrowasstructraw" => {
                let row = args.first().copied().ok_or_else(|| "getRowAsStruct() requires a row number argument (0-based)".to_string())?;
                let row_idx = self.row_index(row)?;
                Ok(self.row_struct(vm, row_idx))
            }
            // The columns as a struct: each name holds the column's cell in the current row.
            "getcolumns" | "clonecolumns" => Ok(self.column_struct(vm)),
            // Swaps two rows, 0-based, and answers the query.
            "swaprow" => {
                if args.len() < 2 {
                    return Err("swapRow() requires 2 arguments: (row, row)".to_string());
                }
                let (first, second) = (self.row_index(args[0])?, self.row_index(args[1])?);
                for column in &mut self.data {
                    column.swap(first, second);
                }
                Ok(BxValue::new_ptr(_id))
            }
            // Adds one row from a struct, like `addRow( struct )`, and answers true as a Java list does.
            "add" => {
                let row = args.first().copied().filter(|row| vm.is_struct_value(*row)).ok_or_else(|| "add() requires a struct".to_string())?;
                self.push_row_from_struct(vm, row.as_gc_id().unwrap());
                Ok(BxValue::new_bool(true))
            }
            // Inserts the rows of a query at a 0-based index, in order, and answers this query.
            "insertqueryat" => {
                if args.len() < 2 {
                    return Err("insertQueryAt() requires 2 arguments: (index, query)".to_string());
                }
                let index = args[0].as_number() as i64;
                let position = usize::try_from(index)
                    .ok()
                    .filter(|index| *index <= self.record_count)
                    .ok_or_else(|| format!("Index {index} is out of bounds for insertQueryAt (valid insert range: 0 to {})", self.record_count))?;
                self.call_method(vm, _id, "insertat", &[args[1], BxValue::new_number((position + 1) as f64)])
            }
            // A query holds rows, and no value a script can pass equals one, so as in BoxLang nothing is contained,
            // except that every element of an empty collection is.
            "contains" => Ok(BxValue::new_bool(false)),
            "containsall" => {
                let empty = args.first().and_then(|list| list.as_gc_id()).is_some_and(|id| vm.is_array_value(args[0]) && vm.array_len(id) == 0);
                Ok(BxValue::new_bool(empty))
            }
            // The details of the query itself, as BoxLang's `getMetaData()` gives them.
            "getmetadata" => Ok(metadata(vm, &self.columns, self.record_count)),
            "addrow" => {
                // As in BoxLang: no argument adds one empty row, a number adds that many empty rows, a struct adds a row of
                // its values by column name, an array of values adds a row by position and an array of structs adds a row
                // for each. The result is the number of rows the query has afterwards.
                let rows_before = self.record_count;
                match args.first().copied() {
                    None => self.push_empty_rows(1),
                    Some(value) if value.is_number() || value.is_int() => self.push_empty_rows(value.as_number().max(0.0) as usize),
                    Some(value) => {
                        let id = value.as_gc_id().ok_or_else(|| "addRow() argument must be a struct, an array or a number".to_string())?;
                        if vm.is_array_value(value) {
                            let items: Vec<BxValue> = (0..vm.array_len(id)).map(|index| vm.array_get(id, index)).collect();
                            if !items.is_empty() && items.iter().all(|item| vm.is_struct_value(*item)) {
                                for item in items {
                                    self.push_row_from_struct(vm, item.as_gc_id().unwrap());
                                }
                            } else {
                                let values: Vec<SqlValue> = items.into_iter().map(|item| bx_to_sql(vm, item)).collect();
                                for (column_index, column) in self.data.iter_mut().enumerate() {
                                    column.push(values.get(column_index).cloned().unwrap_or(SqlValue::Null));
                                }
                                self.record_count += 1;
                            }
                        } else {
                            self.push_row_from_struct(vm, id);
                        }
                    }
                }
                debug_assert!(self.record_count >= rows_before);
                Ok(BxValue::new_integer(self.record_count as i64))
            }
            "clear" => {
                for col_data in &mut self.data {
                    col_data.clear();
                }
                self.record_count = 0;
                Ok(BxValue::new_ptr(_id)) // return the query itself
            }
            "columnarray" | "getcolumnnames" => {
                let arr_id = vm.array_new();
                for col in &self.columns {
                    let s_id = vm.string_new(col.name.clone());
                    vm.array_push(arr_id, BxValue::new_ptr(s_id));
                }
                Ok(BxValue::new_ptr(arr_id))
            }
            "toarray" => {
                // The rows, each as an array of its cells.
                let arr_id = vm.array_new();
                for row_idx in 0..self.record_count {
                    let row_id = vm.array_new();
                    for column in &self.data {
                        let value = column.get(row_idx).map_or(BxValue::new_null(), |value| sql_to_bx(vm, value));
                        vm.array_push(row_id, value);
                    }
                    vm.array_push(arr_id, BxValue::new_ptr(row_id));
                }
                Ok(BxValue::new_ptr(arr_id))
            }
            "isempty" => Ok(BxValue::new_bool(self.record_count == 0)),
            "toarrayofstructs" => {
                let arr_id = vm.array_new();
                for row_idx in 0..self.record_count {
                    let struct_id = vm.struct_new_ordered();
                    for (col_idx, col) in self.columns.iter().enumerate() {
                        let value = self
                            .data
                            .get(col_idx)
                            .and_then(|column| column.get(row_idx))
                            .cloned()
                            .unwrap_or(SqlValue::Null);
                        let bx_value = sql_to_bx(vm, &value);
                        vm.struct_set(struct_id, &col.name, bx_value);
                    }
                    vm.array_push(arr_id, BxValue::new_ptr(struct_id));
                }
                Ok(BxValue::new_ptr(arr_id))
            }
            "getcolumnmeta" => {
                let meta_id = vm.struct_new();
                for col in &self.columns {
                    let info_id = vm.struct_new();
                    let type_name = vm.string_new(col_type_name(&col.col_type).to_string());
                    vm.struct_set(info_id, "type", BxValue::new_ptr(type_name));
                    vm.struct_set(info_id, "nullable", BxValue::new_bool(true));
                    vm.struct_set(info_id, "readOnly", BxValue::new_bool(false));
                    vm.struct_set(info_id, "decimals", BxValue::new_number(0.0));
                    vm.struct_set(info_id, "maxLength", BxValue::new_number(0.0));
                    vm.struct_set(meta_id, &col.name, BxValue::new_ptr(info_id));
                }
                Ok(BxValue::new_ptr(meta_id))
            }
            "columncount" => Ok(BxValue::new_number(self.columns.len() as f64)),
            "columnexists" => {
                if args.is_empty() {
                    return Err("columnExists() requires a column name argument".to_string());
                }
                let col_name = vm.to_string(args[0]);
                Ok(BxValue::new_bool(self.col_index(&col_name).is_some()))
            }
            "keyexists" => {
                if args.is_empty() {
                    return Err("keyExists() requires a column name argument".to_string());
                }
                let col_name = vm.to_string(args[0]);
                Ok(BxValue::new_bool(self.col_index(&col_name).is_some()))
            }
            "recordcount" => Ok(BxValue::new_number(self.record_count as f64)),
            "currentrow" => Ok(BxValue::new_number(self.current_row as f64)),
            "reverse" => {
                for col_data in &mut self.data {
                    col_data.reverse();
                }
                Ok(BxValue::new_ptr(_id))
            }
            "rowswap" => {
                if args.len() < 2 {
                    return Err("rowSwap() requires 2 arguments: (sourceRow, destRow)".to_string());
                }
                let src = args[0].as_number() as usize;
                let dst = args[1].as_number() as usize;
                if src == 0 || src > self.record_count || dst == 0 || dst > self.record_count {
                    return Err(format!(
                        "rowSwap() rows out of range (1..{})",
                        self.record_count
                    ));
                }
                let src_idx = src - 1;
                let dst_idx = dst - 1;
                for col_data in &mut self.data {
                    col_data.swap(src_idx, dst_idx);
                }
                Ok(BxValue::new_ptr(_id))
            }
            "slice" => {
                if args.is_empty() {
                    return Err(
                        "slice() requires at least 1 argument: (offset [, length])".to_string()
                    );
                }
                let offset = args[0].as_number() as isize;
                let mut start_idx = offset - 1;
                if start_idx < 0 {
                    start_idx += self.record_count as isize;
                }
                if start_idx < 0 || start_idx >= self.record_count as isize {
                    return Err(format!(
                        "slice() offset out of range (1..{})",
                        self.record_count
                    ));
                }
                let length = if args.len() > 1 {
                    args[1].as_number() as isize
                } else {
                    0
                };
                if length < 0 || (length > 0 && start_idx + length > self.record_count as isize) {
                    return Err("slice() length is outside the query row range".to_string());
                }
                let end_idx = if length > 0 {
                    start_idx + length
                } else {
                    self.record_count as isize
                };

                let mut new_query = BxQuery {
                    columns: self.columns.clone(),
                    data: Vec::with_capacity(self.columns.len()),
                    record_count: 0,
                    current_row: 1,
                };
                for col_data in &self.data {
                    let sliced: Vec<SqlValue> =
                        col_data[start_idx as usize..end_idx as usize].to_vec();
                    new_query.data.push(sliced);
                }
                new_query.record_count = (end_idx - start_idx) as usize;

                let id = vm.native_object_new(Rc::new(RefCell::new(new_query)));
                Ok(BxValue::new_ptr(id))
            }
            "deletecolumn" => {
                if args.is_empty() {
                    return Err("deleteColumn() requires a column name argument".to_string());
                }
                let col_name = vm.to_string(args[0]);
                let col_idx = self
                    .col_index(&col_name)
                    .ok_or_else(|| format!("Column '{}' not found", col_name))?;
                self.columns.remove(col_idx);
                self.data.remove(col_idx);
                Ok(BxValue::new_ptr(_id))
            }
            "deleterow" => {
                if args.is_empty() {
                    return Err("deleteRow() requires a row number argument (1-based)".to_string());
                }
                let row_num = args[0].as_number() as usize;
                if row_num == 0 || row_num > self.record_count {
                    return Err(format!(
                        "deleteRow() row {} out of range (1..{})",
                        row_num, self.record_count
                    ));
                }
                let row_idx = row_num - 1;
                for col_data in &mut self.data {
                    col_data.remove(row_idx);
                }
                self.record_count -= 1;
                Ok(BxValue::new_ptr(_id))
            }
            "addcolumn" => {
                if args.is_empty() {
                    return Err("addColumn() requires a column name: (columnName [, datatype] [, arrayData])".to_string());
                }
                // `addColumn( name, data )` and `addColumn( name, type, data )`: a second argument that is an array is the data.
                let (type_arg, data_arg) = match args.get(1).copied() {
                    Some(second) if vm.is_array_value(second) => (None, Some(second)),
                    other => (other, args.get(2).copied()),
                };
                let args: Vec<BxValue> = vec![
                    args[0],
                    type_arg.unwrap_or_else(|| BxValue::new_ptr(vm.string_new("object".to_string()))),
                    data_arg.unwrap_or_else(BxValue::new_null),
                ];
                let col_name = vm.to_string(args[0]);
                let col_type_str = vm.to_string(args[1]);
                let col_type = parse_col_type(&col_type_str);
                self.columns.push(QueryColumn {
                    name: col_name.clone(),
                    col_type,
                });
                let default_data: Vec<SqlValue> = if args.len() > 2 && !args[2].is_null() {
                    if let Some(arr_id) = args[2].as_gc_id() {
                        let len = vm.array_len(arr_id);
                        (0..len)
                            .map(|i| bx_to_sql(vm, vm.array_get(arr_id, i)))
                            .collect()
                    } else {
                        vec![SqlValue::Null; self.record_count]
                    }
                } else {
                    vec![SqlValue::Null; self.record_count]
                };
                if default_data.len() > self.record_count {
                    for column in &mut self.data {
                        column.resize(default_data.len(), SqlValue::Null);
                    }
                    self.record_count = default_data.len();
                }
                self.data.push(default_data);
                // As in BoxLang, the result is the position of the new column.
                Ok(BxValue::new_integer(self.columns.len() as i64))
            }
            "append" => {
                if args.is_empty() {
                    return Err("append() requires a query argument".to_string());
                }
                let source_id = args[0]
                    .as_gc_id()
                    .ok_or_else(|| "append() argument must be a query object".to_string())?;
                let source_cols = vm
                    .native_object_query_columns(source_id)
                    .ok_or_else(|| "append() argument is not a query object".to_string())?;
                let source_row_count = vm
                    .native_object_query_row_count(source_id)
                    .ok_or_else(|| "append() argument is not a query object".to_string())?;
                for row_idx in 0..source_row_count {
                    for (col_idx, col) in self.columns.iter().enumerate() {
                        if let Some(src_col_idx) = source_cols
                            .iter()
                            .position(|c| c.name.to_lowercase() == col.name.to_lowercase())
                        {
                            let val = vm
                                .native_object_query_cell(source_id, row_idx, src_col_idx)
                                .unwrap_or(SqlValue::Null);
                            self.data[col_idx].push(val);
                        } else {
                            self.data[col_idx].push(SqlValue::Null);
                        }
                    }
                    self.record_count += 1;
                }
                Ok(BxValue::new_ptr(_id))
            }
            "prepend" => {
                if args.is_empty() {
                    return Err("prepend() requires a query argument".to_string());
                }
                let source_id = args[0]
                    .as_gc_id()
                    .ok_or_else(|| "prepend() argument must be a query object".to_string())?;
                let source_cols = vm
                    .native_object_query_columns(source_id)
                    .ok_or_else(|| "prepend() argument is not a query object".to_string())?;
                let source_row_count = vm
                    .native_object_query_row_count(source_id)
                    .ok_or_else(|| "prepend() argument is not a query object".to_string())?;
                for row_idx in (0..source_row_count).rev() {
                    for (col_idx, col) in self.columns.iter().enumerate() {
                        if let Some(src_col_idx) = source_cols
                            .iter()
                            .position(|c| c.name.to_lowercase() == col.name.to_lowercase())
                        {
                            let val = vm
                                .native_object_query_cell(source_id, row_idx, src_col_idx)
                                .unwrap_or(SqlValue::Null);
                            self.data[col_idx].insert(0, val);
                        } else {
                            self.data[col_idx].insert(0, SqlValue::Null);
                        }
                    }
                    self.record_count += 1;
                }
                Ok(BxValue::new_ptr(_id))
            }
            "getcell" => {
                if args.is_empty() {
                    return Err(
                        "getCell() requires at least 1 argument: (columnName [, rowNumber])"
                            .to_string(),
                    );
                }
                let col_name = vm.to_string(args[0]);
                let col_idx = self
                    .col_index(&col_name)
                    .ok_or_else(|| format!("Column '{}' not found", col_name))?;
                let row_num = if args.len() > 1 && !args[1].is_null() {
                    args[1].as_number() as usize
                } else {
                    self.current_row
                };
                if row_num == 0 || row_num > self.record_count {
                    return Err(format!(
                        "getCell() row {} out of range (1..{})",
                        row_num, self.record_count
                    ));
                }
                let val = self.data[col_idx][row_num - 1].clone();
                Ok(sql_to_bx(vm, &val))
            }
            "setcell" => {
                if args.len() < 2 {
                    return Err("setCell() requires at least 2 arguments: (columnName, value [, rowNumber])".to_string());
                }
                let col_name = vm.to_string(args[0]);
                let col_idx = self
                    .col_index(&col_name)
                    .ok_or_else(|| format!("Column '{}' not found", col_name))?;
                let val = args[1];
                let sql_val = bx_to_sql(vm, val);
                let row_num = if args.len() > 2 && !args[2].is_null() {
                    args[2].as_number() as usize
                } else {
                    self.current_row
                };
                if row_num == 0 || row_num > self.record_count {
                    return Err(format!(
                        "setCell() row {} out of range (1..{})",
                        row_num, self.record_count
                    ));
                }
                self.data[col_idx][row_num - 1] = sql_val;
                Ok(BxValue::new_ptr(_id))
            }
            "insertat" => {
                if args.len() < 2 {
                    return Err(
                        "insertAt() requires at least 2 arguments: (sourceQuery, position)"
                            .to_string(),
                    );
                }
                let position = if args[0].is_number() {
                    args[0].as_number() as usize
                } else {
                    args[1].as_number() as usize
                };
                if position == 0 || position > self.record_count + 1 {
                    return Err(format!(
                        "insertAt() position {} out of range (1..{})",
                        position,
                        self.record_count + 1
                    ));
                }
                if args[0].is_number() {
                    let row_id = args[1]
                        .as_gc_id()
                        .filter(|_| vm.is_struct_value(args[1]))
                        .ok_or_else(|| "insertAt() row must be a struct".to_string())?;
                    let insert_idx = position - 1;
                    for (col_idx, col) in self.columns.iter().enumerate() {
                        let value = bx_to_sql(vm, vm.struct_get(row_id, &col.name));
                        self.data[col_idx].insert(insert_idx, value);
                    }
                    self.record_count += 1;
                    return Ok(BxValue::new_ptr(_id));
                }
                let source_id = args[0].as_gc_id().ok_or_else(|| {
                    "insertAt() first argument must be a query object".to_string()
                })?;
                let source_cols = vm
                    .native_object_query_columns(source_id)
                    .ok_or_else(|| "insertAt() source is not a query object".to_string())?;
                let source_row_count = vm
                    .native_object_query_row_count(source_id)
                    .ok_or_else(|| "insertAt() source is not a query object".to_string())?;
                let insert_idx = position - 1;
                for row_idx in (0..source_row_count).rev() {
                    for (col_idx, col) in self.columns.iter().enumerate() {
                        if let Some(src_col_idx) = source_cols
                            .iter()
                            .position(|c| c.name.to_lowercase() == col.name.to_lowercase())
                        {
                            let val = vm
                                .native_object_query_cell(source_id, row_idx, src_col_idx)
                                .unwrap_or(SqlValue::Null);
                            self.data[col_idx].insert(insert_idx, val);
                        } else {
                            self.data[col_idx].insert(insert_idx, SqlValue::Null);
                        }
                    }
                    self.record_count += 1;
                }
                Ok(BxValue::new_ptr(_id))
            }
            "reorder" => {
                // Internal: put the rows in the order of the 1-based row numbers in args[0].
                let array = args.first().and_then(|value| value.as_gc_id()).ok_or("reorder() requires an array of row numbers")?;
                let order: Vec<usize> = (0..vm.array_len(array))
                    .map(|index| vm.array_get(array, index).as_number() as usize - 1)
                    .collect();
                for column in &mut self.data {
                    *column = order.iter().map(|row| column[*row].clone()).collect();
                }
                Ok(BxValue::new_ptr(_id))
            }
            "sortcolumn" => {
                if args.is_empty() {
                    return Err("sort() requires a column name".to_string());
                }
                let col_name = vm.to_string(args[0]);
                let col_idx = self
                    .col_index(&col_name)
                    .ok_or_else(|| format!("Column '{}' not found", col_name))?;
                let descending = args
                    .get(1)
                    .map(|value| vm.to_string(*value).eq_ignore_ascii_case("desc"))
                    .unwrap_or(false);
                let numeric = args
                    .get(2)
                    .map(|value| vm.to_string(*value).eq_ignore_ascii_case("numeric"))
                    .unwrap_or(false);
                let mut order: Vec<usize> = (0..self.record_count).collect();
                order.sort_by(|left, right| {
                    let lhs = self.data[col_idx].get(*left).unwrap_or(&SqlValue::Null);
                    let rhs = self.data[col_idx].get(*right).unwrap_or(&SqlValue::Null);
                    let ordering = if numeric {
                        sql_number(lhs)
                            .partial_cmp(&sql_number(rhs))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    } else {
                        sql_text(lhs).cmp(&sql_text(rhs))
                    };
                    if descending {
                        ordering.reverse()
                    } else {
                        ordering
                    }
                });
                for column in &mut self.data {
                    let old = column.clone();
                    for (new_index, old_index) in order.iter().enumerate() {
                        column[new_index] = old[*old_index].clone();
                    }
                }
                Ok(BxValue::new_ptr(_id))
            }
            "setrow" => {
                if args.is_empty() {
                    return Err(
                        "setRow() requires at least 1 argument: (rowData [, rowNumber])"
                            .to_string(),
                    );
                }
                // Determine if first arg is rowNumber or rowData
                let (row_num, row_data) =
                    if args.len() >= 2 && args[0].is_number() && vm.is_struct_value(args[1]) {
                        (args[0].as_number() as usize, args[1])
                    } else if args.len() >= 2 && args[0].is_number() && !vm.is_struct_value(args[1])
                    {
                        // rowNumber, rowData (non-struct): treat as append with specified position
                        (args[0].as_number() as usize, args[1])
                    } else if args.len() == 2 && vm.is_struct_value(args[0]) {
                        // rowData, rowNumber
                        (args[1].as_number() as usize, args[0])
                    } else if args.len() == 1 && vm.is_struct_value(args[0]) {
                        // Just rowData: append
                        (0, args[0])
                    } else if args.len() == 1 {
                        // Single scalar for single-column query
                        (0, args[0])
                    } else {
                        return Err("setRow() invalid arguments".to_string());
                    };

                if row_num == 0 {
                    // Append
                    if let Some(struct_id) =
                        row_data.as_gc_id().filter(|_| vm.is_struct_value(row_data))
                    {
                        for (col_idx, col) in self.columns.iter().enumerate() {
                            let bx_val = vm.struct_get(struct_id, &col.name);
                            self.data[col_idx].push(bx_to_sql(vm, bx_val));
                        }
                    } else if vm.is_array_value(row_data) {
                        let arr_id = row_data.as_gc_id().unwrap();
                        for col_idx in 0..self.columns.len() {
                            let bx_val = if col_idx < vm.array_len(arr_id) {
                                vm.array_get(arr_id, col_idx)
                            } else {
                                BxValue::new_null()
                            };
                            self.data[col_idx].push(bx_to_sql(vm, bx_val));
                        }
                    } else if self.columns.len() == 1 {
                        self.data[0].push(bx_to_sql(vm, row_data));
                    } else {
                        return Err("setRow() rowData must be a struct or array".to_string());
                    }
                    self.record_count += 1;
                } else if row_num > 0 && row_num <= self.record_count {
                    // Update existing row
                    let row_idx = row_num - 1;
                    if let Some(struct_id) =
                        row_data.as_gc_id().filter(|_| vm.is_struct_value(row_data))
                    {
                        for (col_idx, col) in self.columns.iter().enumerate() {
                            let bx_val = vm.struct_get(struct_id, &col.name);
                            self.data[col_idx][row_idx] = bx_to_sql(vm, bx_val);
                        }
                    } else {
                        return Err(
                            "setRow() rowData must be a struct for updating existing rows"
                                .to_string(),
                        );
                    }
                } else {
                    return Err(format!("setRow() row {} out of range", row_num));
                }
                Ok(BxValue::new_ptr(_id))
            }
            "getresult" => {
                let struct_id = vm.struct_new();
                vm.struct_set(
                    struct_id,
                    "recordCount",
                    BxValue::new_number(self.record_count as f64),
                );
                let col_list: String = self
                    .columns
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                let col_list_id = vm.string_new(col_list);
                vm.struct_set(struct_id, "columnList", BxValue::new_ptr(col_list_id));
                Ok(BxValue::new_ptr(struct_id))
            }
            _ => Err(format!("Unknown query method: {}", name)),
        }
    }

    fn query_result(&self) -> Option<QueryResult> {
        let rows = (0..self.record_count)
            .map(|row_idx| {
                self.data
                    .iter()
                    .map(|col| col.get(row_idx).cloned().unwrap_or(SqlValue::Null))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        Some(QueryResult {
            columns: self.columns.clone(),
            rows, ..Default::default() })
    }

    fn query_columns(&self) -> Option<Vec<QueryColumn>> {
        Some(self.columns.clone())
    }

    fn query_row_count(&self) -> Option<usize> {
        Some(self.record_count)
    }

    fn query_cell(&self, row_idx: usize, col_idx: usize) -> Option<SqlValue> {
        if row_idx >= self.record_count || col_idx >= self.columns.len() {
            return None;
        }
        Some(
            self.data
                .get(col_idx)
                .and_then(|column| column.get(row_idx))
                .cloned()
                .unwrap_or(SqlValue::Null),
        )
    }
}

/// A cell as a number; null, binary and text that is not a number are NaN.
fn sql_number(value: &SqlValue) -> f64 {
    match value {
        SqlValue::Int(value) => *value as f64,
        SqlValue::Float(value) => *value,
        SqlValue::Bool(value) => *value as u8 as f64,
        SqlValue::Text(value) => value.parse::<f64>().unwrap_or(f64::NAN),
        SqlValue::Null | SqlValue::Bytes(_) => f64::NAN,
    }
}

/// A cell as text.
fn sql_text(value: &SqlValue) -> String {
    match value {
        SqlValue::Null => String::new(),
        SqlValue::Bool(value) => value.to_string(),
        SqlValue::Int(value) => value.to_string(),
        SqlValue::Float(value) => value.to_string(),
        SqlValue::Text(value) => value.clone(),
        SqlValue::Bytes(value) => String::from_utf8_lossy(value).into_owned(),
    }
}

/// A cell as a VM value: null, boolean, number, string or binary.
pub fn sql_to_bx(vm: &mut dyn BxVM, val: &SqlValue) -> BxValue {
    match val {
        SqlValue::Null => BxValue::new_null(),
        SqlValue::Bool(b) => BxValue::new_bool(*b),
        SqlValue::Int(i) => BxValue::new_number(*i as f64),
        SqlValue::Float(f) => BxValue::new_number(*f),
        SqlValue::Text(s) => BxValue::new_ptr(vm.string_new(s.clone())),
        SqlValue::Bytes(_) => BxValue::new_null(), // blobs not representable directly
    }
}

/// A VM value as a cell.
pub fn bx_to_sql(vm: &dyn BxVM, val: BxValue) -> SqlValue {
    if val.is_null() {
        SqlValue::Null
    } else if val.is_bool() {
        SqlValue::Bool(val.as_bool())
    } else if val.is_int() {
        SqlValue::Int(val.as_int() as i64)
    } else if val.is_number() {
        SqlValue::Float(val.as_number())
    } else {
        SqlValue::Text(vm.to_string(val))
    }
}

/// The BoxLang name of a column type, as `getColumnTypes()` reports it.
pub fn col_type_name(ct: &QueryColumnType) -> &'static str {
    match ct {
        QueryColumnType::Varchar => "varchar",
        QueryColumnType::Integer => "integer",
        QueryColumnType::BigInt => "bigint",
        QueryColumnType::Double => "double",
        QueryColumnType::Decimal => "decimal",
        QueryColumnType::Boolean => "boolean",
        QueryColumnType::Date => "date",
        QueryColumnType::Timestamp => "timestamp",
        QueryColumnType::Blob => "blob",
        QueryColumnType::Null => "null",
        QueryColumnType::Other(_) => "other",
    }
}

/// The column type a type name stands for; `object` is text.
pub fn parse_col_type(s: &str) -> QueryColumnType {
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
        "object" => QueryColumnType::Varchar, // default to varchar for "object" type
        other => QueryColumnType::Other(other.to_string()),
    }
}

/// The struct `getMetaData()` of a query gives: `executionTime`, `recordCount`, `columnMetadata`, `hashcode`, the
/// cache settings, `type` and `columnList`, in BoxLang's order. A query that was not run by a statement has no
/// cache key or provider and was not cached.
fn metadata(vm: &mut dyn BxVM, columns: &[QueryColumn], record_count: usize) -> BxValue {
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
pub(crate) fn column_type_details(column_type: &QueryColumnType) -> (i32, &'static str) {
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
pub(crate) fn java_string_hash(text: &str) -> i32 {
    text.encode_utf16().fold(0i32, |hash, unit| hash.wrapping_mul(31).wrapping_add(i32::from(unit)))
}

#[cfg(test)]
mod portable_tests {
    use super::*;

    /// A query keeps its columns, types, cells and row count through the copy a shared cache holds.
    #[test]
    fn a_query_survives_the_portable_copy() {
        let mut query = BxQuery::new(vec![
            QueryColumn { name: "id".into(), col_type: QueryColumnType::Integer },
            QueryColumn { name: "odd".into(), col_type: QueryColumnType::Other("geometry".into()) },
        ]);
        query.data = vec![vec![SqlValue::Int(1), SqlValue::Int(2)], vec![SqlValue::Text("a".into()), SqlValue::Null]];
        query.record_count = 2;
        let back = BxQuery::from_portable(&query.to_portable());
        assert_eq!(back.record_count, 2);
        assert_eq!(back.data, query.data);
        assert_eq!(back.columns[0].col_type, QueryColumnType::Integer);
        assert_eq!(back.columns[1].col_type, QueryColumnType::Other("geometry".into()));
        assert_eq!(back.to_result().rows.len(), 2);
        assert_eq!(back.to_result().rows[1], vec![SqlValue::Int(2), SqlValue::Null]);
    }
}
