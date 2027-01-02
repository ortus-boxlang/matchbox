//! Values that can leave a VM: an owned copy of data a cache can share between VMs.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The deepest nesting a copy follows. A deeper value, or a value that contains itself, is rejected.
pub const MAX_DEPTH: usize = 128;

/// An owned deep copy of a BoxLang value. It holds no VM handles, so it can be stored in a cache
/// that several VMs on different threads share.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PortableValue {
    /// `null`.
    Null,
    /// A boolean.
    Bool(bool),
    /// A whole number that BoxLang shows as `5`.
    Int(i32),
    /// A decimal number.
    Number(f64),
    /// A string.
    Str(String),
    /// A date with the time zone name it was created with, when it has one.
    Date {
        /// The instant in UTC.
        instant: DateTime<Utc>,
        /// The zone name, `None` for UTC.
        zone: Option<String>,
    },
    /// Binary data.
    Bytes(Vec<u8>),
    /// An array.
    Array(Vec<PortableValue>),
    /// A query result: its columns and rows as plain data.
    Query(Box<PortableQuery>),
    /// A struct with its key order and case flags.
    Struct {
        /// Whether the struct keeps insertion order.
        ordered: bool,
        /// Whether key case matters.
        case_sensitive: bool,
        /// Keys and values in the struct's own order.
        entries: Vec<(String, PortableValue)>,
    },
}

/// One cell of a [`PortableQuery`]. It mirrors what a database driver hands back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PortableCell {
    /// `NULL`.
    Null,
    /// A boolean.
    Bool(bool),
    /// An integer of any width the driver returns.
    Int(i64),
    /// A floating point number.
    Float(f64),
    /// Text.
    Text(String),
    /// Binary data.
    Bytes(Vec<u8>),
}

/// An owned copy of a query result, so a cache shared between VMs can hold it.
///
/// Rows are stored column by column, as the VM's query object keeps them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortableQuery {
    /// Column names with the tag of their type, as [`crate::query::BxQuery::to_portable`] writes it.
    pub columns: Vec<(String, String)>,
    /// The cells, `data[column][row]`.
    pub data: Vec<Vec<PortableCell>>,
    /// The number of rows.
    pub record_count: usize,
}

impl PortableValue {
    /// True for `null`, which a cache treats as a missing value.
    pub fn is_null(&self) -> bool {
        matches!(self, PortableValue::Null)
    }
}

/// The error for a value that cannot be copied, such as a closure or an object.
///
/// # Examples
///
/// ```
/// use matchbox_vm::cache::portable::not_portable;
/// assert_eq!(
///     not_portable("a function"),
///     "A shared cache can only hold plain data, not a function. Strings, numbers, booleans, dates, binary, arrays and structs of those can be cached."
/// );
/// ```
pub fn not_portable(kind: &str) -> String {
    format!(
        "A shared cache can only hold plain data, not {kind}. Strings, numbers, booleans, dates, binary, arrays and structs of those can be cached."
    )
}

/// The error for a value nested deeper than [`MAX_DEPTH`] or containing itself.
pub fn too_deep() -> String {
    format!("A shared cache cannot hold a value nested deeper than {MAX_DEPTH} levels, or one that contains itself.")
}
