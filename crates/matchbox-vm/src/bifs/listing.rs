//! The pieces `directoryList()` and `resourceList()` share: the `filter` argument, the `sort`
//! directive and the query that `listInfo = "query"` returns.
//!
//! Both BIFs list entries of a tree (a directory on disk, the folders implied by resource keys) and
//! take the same arguments, so code moves between them unchanged. What differs is where the entries
//! come from; this module only knows how to filter, order and tabulate them.

use crate::types::{BxVM, BxValue};

#[cfg(feature = "bif-io")]
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

/// The `filter` argument of a listing (`directoryList()`, `directoryCopy()`, `resourceList()`).
pub(crate) enum EntryFilter {
    /// Keep every entry.
    All,
    /// Keep entries whose name matches any of the globs.
    #[cfg(feature = "bif-io")]
    Globs(GlobSet),
    /// Keep entries for which the closure, called with the full path, returns a truthy value.
    Closure(BxValue),
}

impl EntryFilter {
    /// Builds a filter from a BIF argument, following BoxLang's rules.
    ///
    /// A function becomes [`EntryFilter::Closure`]. A string is split on `|` into globs in Java
    /// syntax (`*`, `?`, `**`, `[abc]`, `[!abc]`, `{a,b}` and `\` escapes), matched
    /// case-sensitively against the entry name. As in BoxLang, a string of one character or fewer,
    /// such as `""` or `"*"`, is no filter; a blank string is no filter too. A missing or null
    /// argument is no filter.
    ///
    /// # Errors
    /// Returns an error when a glob is not valid, or when a glob is given in a build without the
    /// `bif-io` feature (a closure always works).
    pub(crate) fn from_argument(vm: &mut dyn BxVM, value: Option<&BxValue>) -> Result<Self, String> {
        let Some(value) = value.filter(|value| !value.is_null()) else {
            return Ok(Self::All);
        };
        if vm.value_matches_type_name(*value, "function") {
            return Ok(Self::Closure(*value));
        }
        let pattern = vm.to_string(*value);
        if pattern.chars().count() <= 1 || pattern.trim().is_empty() {
            return Ok(Self::All);
        }
        Self::globs(&pattern)
    }

    /// Builds the glob filter for `pattern` (globs separated by `|`).
    #[cfg(feature = "bif-io")]
    fn globs(pattern: &str) -> Result<Self, String> {
        let mut builder = GlobSetBuilder::new();
        for part in pattern.split('|').filter(|part| !part.is_empty()) {
            let glob = GlobBuilder::new(part)
                .literal_separator(true)
                .backslash_escape(true)
                .build()
                .map_err(|error| format!("The filter [{pattern}] is not a valid glob: {error}"))?;
            builder.add(glob);
        }
        builder
            .build()
            .map(Self::Globs)
            .map_err(|error| format!("The filter [{pattern}] is not a valid glob: {error}"))
    }

    /// Without `bif-io` there is no glob matcher.
    #[cfg(not(feature = "bif-io"))]
    fn globs(pattern: &str) -> Result<Self, String> {
        Err(format!("The glob filter [{pattern}] needs a build with the bif-io feature; pass a function instead"))
    }

    /// Reports whether an entry passes the filter.
    ///
    /// `name` is the entry's last path component (what a glob sees) and `full` its whole path (what
    /// a closure is called with).
    ///
    /// # Errors
    /// Returns an error when a closure filter fails or no code context is available to call it.
    pub(crate) fn matches(&self, vm: &mut dyn BxVM, name: &str, full: &str) -> Result<bool, String> {
        match self {
            Self::All => Ok(true),
            #[cfg(feature = "bif-io")]
            Self::Globs(globs) => Ok(globs.is_match(name)),
            Self::Closure(closure) => {
                let _ = name;
                let chunk = vm
                    .current_chunk()
                    .ok_or_else(|| "No code context is available to call the filter".to_string())?;
                let argument = vm.string_new(full.to_string());
                let result = vm.call_function_by_value(closure, vec![BxValue::new_ptr(argument)], chunk)?;
                Ok(vm.is_truthy(result))
            }
        }
    }
}

/// Reads an optional boolean argument, using `default` when it is missing or null.
///
/// A caller can pass null explicitly, and a named call skipping a parameter
/// with no declared default passes null, so null means "use the default"
/// rather than `false`.
pub(crate) fn optional_bool(value: Option<&BxValue>, default: bool) -> bool {
    value
        .filter(|value| !value.is_null())
        .map(|value| value.as_bool())
        .unwrap_or(default)
}

/// A parsed `sort` argument: `"size desc"` is the column `size`, descending.
pub(crate) struct SortDirective {
    /// The lowercase column: `size`, `date` (or `datelastmodified`), `type`, or `name` for anything else.
    pub(crate) column: String,
    /// Whether the second word is `desc`.
    pub(crate) descending: bool,
}

impl SortDirective {
    /// Parses a directive such as `"name"`, `"size desc"` or `"date asc"`; an empty one sorts by name.
    pub(crate) fn parse(sort: &str) -> Self {
        let mut words = sort.split_whitespace();
        let column = words.next().unwrap_or("name").to_lowercase();
        let descending = words.next().is_some_and(|direction| direction.eq_ignore_ascii_case("desc"));
        Self { column, descending }
    }

    /// Applies the direction to an ordering computed for ascending order.
    pub(crate) fn apply(&self, ordering: std::cmp::Ordering) -> std::cmp::Ordering {
        if self.descending {
            ordering.reverse()
        } else {
            ordering
        }
    }
}

/// One row of the query `listInfo = "query"` returns.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct ListingRow {
    /// The entry's name (last path component).
    pub(crate) name: String,
    /// Size in bytes (0 for a directory that has none).
    pub(crate) size: u64,
    /// Whether the entry is a directory (`type` is `Dir`, otherwise `File`).
    pub(crate) is_dir: bool,
    /// The last modified time as RFC 3339 text, or `None` when it is not known.
    pub(crate) modified: Option<String>,
    /// The attribute letters (`R`, `RW`), empty when unknown.
    pub(crate) attributes: String,
    /// The parent directory.
    pub(crate) directory: String,
}

/// Builds the query of a listing: `name`, `size`, `type`, `dateLastModified`, `attributes`, `mode`
/// and `directory`, the columns of BoxLang's `directoryList( listInfo = "query" )`. `mode` is empty.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn listing_query(rows: Vec<ListingRow>) -> crate::datasource::traits::QueryResult {
    use crate::datasource::traits::{QueryColumn, QueryColumnType, QueryResult, SqlValue};
    let column = |name: &str, col_type| QueryColumn { name: name.to_string(), col_type };
    let columns = vec![
        column("name", QueryColumnType::Varchar),
        column("size", QueryColumnType::BigInt),
        column("type", QueryColumnType::Varchar),
        column("dateLastModified", QueryColumnType::Timestamp),
        column("attributes", QueryColumnType::Varchar),
        column("mode", QueryColumnType::Varchar),
        column("directory", QueryColumnType::Varchar),
    ];
    let rows = rows
        .into_iter()
        .map(|row| {
            vec![
                SqlValue::Text(row.name),
                SqlValue::Int(row.size as i64),
                SqlValue::Text(if row.is_dir { "Dir" } else { "File" }.to_string()),
                row.modified.map_or(SqlValue::Null, SqlValue::Text),
                SqlValue::Text(row.attributes),
                SqlValue::Text(String::new()),
                SqlValue::Text(row.directory),
            ]
        })
        .collect();
    QueryResult { columns, rows, ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sort_directive_is_a_column_and_a_direction() {
        let sort = SortDirective::parse("Size DESC");
        assert_eq!((sort.column.as_str(), sort.descending), ("size", true));
        let sort = SortDirective::parse("");
        assert_eq!((sort.column.as_str(), sort.descending), ("name", false));
        assert_eq!(SortDirective::parse("date asc").apply(std::cmp::Ordering::Less), std::cmp::Ordering::Less);
        assert_eq!(SortDirective::parse("date desc").apply(std::cmp::Ordering::Less), std::cmp::Ordering::Greater);
    }

    #[test]
    fn a_listing_query_has_directory_lists_columns() {
        let row = ListingRow { name: "a.txt".into(), size: 3, is_dir: false, modified: None, attributes: "R".into(), directory: "d".into() };
        let query = listing_query(vec![row]);
        let names: Vec<_> = query.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["name", "size", "type", "dateLastModified", "attributes", "mode", "directory"]);
        assert_eq!(query.rows.len(), 1);
    }
}
