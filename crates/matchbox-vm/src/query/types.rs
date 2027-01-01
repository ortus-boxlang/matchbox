//! The data types of a query: its columns, their types and the cell values, shared by queries built in
//! memory, by query of queries and by database drivers.

/// The declared type of a query column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryColumnType {
    /// Text.
    Varchar,
    /// A 32-bit whole number.
    Integer,
    /// A 64-bit whole number.
    BigInt,
    /// A floating point number.
    Double,
    /// An exact decimal number.
    Decimal,
    /// True or false.
    Boolean,
    /// A date without a time.
    Date,
    /// A date and time.
    Timestamp,
    /// Binary data.
    Blob,
    /// The null type.
    Null,
    /// A type MatchBox has no variant for, by name.
    Other(String),
}

/// One cell of a query.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    /// No value.
    Null,
    /// A boolean.
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// A floating point number.
    Float(f64),
    /// Text.
    Text(String),
    /// Binary data.
    Bytes(Vec<u8>),
}

/// One column of a query: its name and declared type.
#[derive(Debug, Clone)]
pub struct QueryColumn {
    /// The column name.
    pub name: String,
    /// The declared type.
    pub col_type: QueryColumnType,
}

/// What a statement returned: the rows of a query, or how many rows a statement changed.
#[derive(Debug, Clone, Default)]
pub struct QueryResult {
    /// The columns, in order.
    pub columns: Vec<QueryColumn>,
    /// Row-major: `rows[row_idx][col_idx]`
    pub rows: Vec<Vec<SqlValue>>,
    /// Rows changed by an `INSERT`, `UPDATE` or `DELETE`; `None` for a statement that returns rows.
    pub update_count: Option<usize>,
    /// The key the database generated for an `INSERT`, when the driver can tell.
    pub generated_key: Option<SqlValue>,
}

