//! `bx:dbInfo` for SQLite, in the shape of the `DatabaseMetaData` of the `sqlite-jdbc` driver that BoxLang's
//! `bx-sqlite` module uses: the same columns, the same order of rows, and its habits (a column's size is
//! 2000000000 unless it is declared with one, `foreignkeys` lists the keys that point at a table).

use crate::datasource::traits::{InfoKind, InfoRequest};

use crate::query::{QueryColumn, QueryColumnType, QueryResult, SqlValue};
use rusqlite::Connection;

/// The size `sqlite-jdbc` gives a column that is not declared with one.
const UNLIMITED: i64 = 2_000_000_000;

/// A text value, or null for `None`.
fn text(value: Option<&str>) -> SqlValue {
    value.map_or(SqlValue::Null, |v| SqlValue::Text(v.to_string()))
}

/// A result with the named columns: `(name, type)`.
fn result(columns: &[(&str, QueryColumnType)], rows: Vec<Vec<SqlValue>>) -> QueryResult {
    QueryResult {
        columns: columns.iter().map(|(name, col_type)| QueryColumn { name: (*name).to_string(), col_type: col_type.clone() }).collect(),
        rows,
        ..Default::default()
    }
}

/// Runs a `bx:dbInfo` request.
///
/// # Errors
///
/// Fails with BoxLang's message when the table does not exist, and with SQLite's when a query fails.
pub fn run(conn: &Connection, request: &InfoRequest) -> Result<QueryResult, String> {
    match request.kind {
        InfoKind::Tables => tables(conn, request),
        InfoKind::Columns => columns(conn, request),
        InfoKind::Index => indexes(conn, request),
        InfoKind::ForeignKeys => foreign_keys(conn, request),
        InfoKind::DbNames => Ok(result(&[("DBNAME", QueryColumnType::Varchar), ("type", QueryColumnType::Varchar)], Vec::new())),
        InfoKind::Procedures => Ok(result(
            &[
                ("PROCEDURE_CAT", QueryColumnType::Varchar),
                ("PROCEDURE_SCHEM", QueryColumnType::Varchar),
                ("PROCEDURE_NAME", QueryColumnType::Varchar),
                ("UNDEF1", QueryColumnType::Varchar),
                ("UNDEF2", QueryColumnType::Varchar),
                ("UNDEF3", QueryColumnType::Varchar),
                ("REMARKS", QueryColumnType::Varchar),
                ("PROCEDURE_TYPE", QueryColumnType::Integer),
            ],
            Vec::new(),
        )),
        InfoKind::Version => Ok(result(
            &[
                ("DATABASE_PRODUCTNAME", QueryColumnType::Varchar),
                ("DATABASE_VERSION", QueryColumnType::Varchar),
                ("DRIVER_NAME", QueryColumnType::Varchar),
                ("DRIVER_VERSION", QueryColumnType::Varchar),
                ("JDBC_MAJOR_VERSION", QueryColumnType::Integer),
                ("JDBC_MINOR_VERSION", QueryColumnType::Integer),
            ],
            vec![vec![
                SqlValue::Text("SQLite".into()),
                SqlValue::Text(rusqlite::version().into()),
                SqlValue::Text("rusqlite".into()),
                SqlValue::Text(rusqlite::version().into()),
                SqlValue::Int(4),
                SqlValue::Int(2),
            ]],
        )),
    }
}

/// The names of the tables and views that match `pattern` (a `LIKE` pattern, case insensitive), with their type, ordered
/// like `sqlite-jdbc` orders them: by type, then name. The `sqlite_` ones, indexes of keys included, are system tables.
fn table_entries(conn: &Connection, pattern: Option<&str>, filter: Option<&str>) -> Result<Vec<(String, &'static str)>, String> {
    let pattern = pattern.unwrap_or("%");
    let mut statement = conn
        .prepare("SELECT name, type FROM sqlite_master WHERE type IN ('table', 'view', 'index') AND name LIKE ?1 AND (type != 'index' OR name LIKE 'sqlite\\_%' ESCAPE '\\')")
        .map_err(|e| e.to_string())?;
    let found: Vec<(String, String)> = statement
        .query_map([pattern], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let mut entries: Vec<(String, &'static str)> = found
        .into_iter()
        .map(|(name, kind)| {
            let table_type = if kind == "view" { "VIEW" } else if name.to_ascii_lowercase().starts_with("sqlite_") { "SYSTEM TABLE" } else { "TABLE" };
            (name, table_type)
        })
        .collect();
    // `sqlite_schema` is not a row of itself, but the driver lists it.
    let schema: i64 = conn.query_row("SELECT 'sqlite_schema' LIKE ?1", [pattern], |row| row.get(0)).map_err(|e| e.to_string())?;
    if schema == 1 && !entries.iter().any(|(name, _)| name == "sqlite_schema") {
        entries.push(("sqlite_schema".to_string(), "SYSTEM TABLE"));
    }
    if let Some(filter) = filter {
        entries.retain(|(_, table_type)| *table_type == filter);
    }
    entries.sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
    Ok(entries)
}

/// `type="tables"`.
fn tables(conn: &Connection, request: &InfoRequest) -> Result<QueryResult, String> {
    let entries = table_entries(conn, request.pattern.as_deref(), request.filter.as_deref())?;
    let rows = entries
        .into_iter()
        .map(|(name, table_type)| {
            vec![
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Text(name),
                SqlValue::Text(table_type.to_string()),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
            ]
        })
        .collect();
    Ok(result(
        &["TABLE_CAT", "TABLE_SCHEM", "TABLE_NAME", "TABLE_TYPE", "REMARKS", "TYPE_CAT", "TYPE_SCHEM", "TYPE_NAME", "SELF_REFERENCING_COL_NAME", "REF_GENERATION"]
            .map(|name| (name, QueryColumnType::Varchar)),
        rows,
    ))
}

/// The error of a table that does not exist, as BoxLang words it.
fn missing_table(table: &str) -> String {
    format!("Table not found for pattern [{table}] on schema [null]")
}

/// The tables (not views of system tables) that match the `table` attribute, in name order.
fn matching_tables(conn: &Connection, table: &str) -> Result<Vec<String>, String> {
    let names: Vec<String> = table_entries(conn, Some(table), None)?.into_iter().filter(|(_, t)| *t != "SYSTEM TABLE").map(|(name, _)| name).collect();
    let mut names = names;
    names.sort();
    if names.is_empty() { Err(missing_table(table)) } else { Ok(names) }
}

/// The JDBC type code, the size and the decimal digits `sqlite-jdbc` reports for a declared column type.
///
/// # Examples
///
/// ```
/// use matchbox_vm::datasource::drivers::sqlite_info::describe_type;
/// assert_eq!(describe_type("VARCHAR(50)"), ("VARCHAR".to_string(), 12, 50, 0));
/// assert_eq!(describe_type("NUMERIC(10,2)"), ("NUMERIC".to_string(), 6, 12, 2));
/// assert_eq!(describe_type("integer"), ("INTEGER".to_string(), 4, 2_000_000_000, 0));
/// ```
pub fn describe_type(declared: &str) -> (String, i64, i64, i64) {
    let upper = declared.trim().to_ascii_uppercase();
    let (name, arguments) = match upper.split_once('(') {
        Some((name, rest)) => (name.trim().to_string(), Some(rest.trim_end_matches(')').to_string())),
        None => (upper.clone(), None),
    };
    let numbers: Vec<i64> = arguments.iter().flat_map(|a| a.split(',')).filter_map(|n| n.trim().parse().ok()).collect();
    let jdbc = if name.contains("INT") || name == "BOOLEAN" {
        4
    } else if ["REAL", "FLOA", "DOUB", "NUM", "DEC"].iter().any(|t| name.contains(t)) {
        6
    } else {
        12
    };
    let size = match numbers.as_slice() {
        [length] => *length,
        [precision, scale] => precision + scale,
        _ => UNLIMITED,
    };
    let digits = match numbers.as_slice() {
        [_, scale] => *scale,
        _ if jdbc == 4 || ["CHAR", "TEXT", "BLOB", "CLOB"].iter().any(|t| name.contains(t)) => 0,
        _ => 10,
    };
    (name, jdbc, size, digits)
}

/// `type="columns"`.
fn columns(conn: &Connection, request: &InfoRequest) -> Result<QueryResult, String> {
    let table = request.table.as_deref().unwrap_or("%");
    let mut rows = Vec::new();
    for name in matching_tables(conn, table)? {
        let quoted = name.replace('"', "\"\"");
        let sql: Option<String> = conn.query_row("SELECT sql FROM sqlite_master WHERE name = ?1", [&name], |row| row.get(0)).ok();
        let autoincrement = sql.is_some_and(|sql| sql.to_ascii_uppercase().contains("AUTOINCREMENT"));
        let mut foreign: Vec<(String, String, String)> = Vec::new();
        let mut statement = conn.prepare(&format!("PRAGMA foreign_key_list(\"{quoted}\")")).map_err(|e| e.to_string())?;
        let keys = statement
            .query_map([], |row| Ok((row.get::<_, String>(3)?, row.get::<_, String>(2)?, row.get::<_, Option<String>>(4)?)))
            .map_err(|e| e.to_string())?;
        for key in keys {
            let (from, parent, to) = key.map_err(|e| e.to_string())?;
            foreign.push((from, parent, to.unwrap_or_default()));
        }
        let mut statement = conn.prepare(&format!("PRAGMA table_info(\"{quoted}\")")).map_err(|e| e.to_string())?;
        let infos = statement
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, i64>(3)?, row.get::<_, Option<String>>(4)?, row.get::<_, i64>(5)?))
            })
            .map_err(|e| e.to_string())?;
        let mut integer_primary = 0;
        let mut collected = Vec::new();
        for info in infos {
            let info = info.map_err(|e| e.to_string())?;
            if info.5 > 0 {
                integer_primary += 1;
            }
            collected.push(info);
        }
        for (position, column, declared, not_null, default, primary) in collected {
            let (type_name, jdbc, size, digits) = describe_type(&declared);
            let foreign_key = foreign.iter().find(|(from, _, _)| from.eq_ignore_ascii_case(&column));
            rows.push(vec![
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Text(name.clone()),
                SqlValue::Text(column),
                SqlValue::Int(jdbc),
                SqlValue::Text(type_name),
                SqlValue::Int(size),
                SqlValue::Int(UNLIMITED),
                SqlValue::Int(digits),
                SqlValue::Int(10),
                SqlValue::Int(i64::from(not_null == 0)),
                SqlValue::Null,
                text(default.as_deref()),
                SqlValue::Int(0),
                SqlValue::Int(0),
                SqlValue::Int(UNLIMITED),
                SqlValue::Int(position + 1),
                SqlValue::Text(if not_null == 0 { "YES" } else { "NO" }.to_string()),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Text(if autoincrement && primary > 0 && integer_primary == 1 { "YES" } else { "NO" }.to_string()),
                SqlValue::Text("NO".to_string()),
                SqlValue::Bool(primary > 0),
                SqlValue::Bool(foreign_key.is_some()),
                SqlValue::Text(foreign_key.map_or("N/A".to_string(), |(_, _, to)| to.clone())),
                SqlValue::Text(foreign_key.map_or("N/A".to_string(), |(_, parent, _)| parent.clone())),
            ]);
        }
    }
    use QueryColumnType::{Boolean, Integer, Varchar};
    Ok(result(
        &[
            ("TABLE_CAT", Varchar),
            ("TABLE_SCHEM", Varchar),
            ("TABLE_NAME", Varchar),
            ("COLUMN_NAME", Varchar),
            ("DATA_TYPE", Integer),
            ("TYPE_NAME", Varchar),
            ("COLUMN_SIZE", Integer),
            ("BUFFER_LENGTH", Integer),
            ("DECIMAL_DIGITS", Integer),
            ("NUM_PREC_RADIX", Integer),
            ("NULLABLE", Integer),
            ("REMARKS", Varchar),
            ("COLUMN_DEF", Varchar),
            ("SQL_DATA_TYPE", Integer),
            ("SQL_DATETIME_SUB", Integer),
            ("CHAR_OCTET_LENGTH", Integer),
            ("ORDINAL_POSITION", Integer),
            ("IS_NULLABLE", Varchar),
            ("SCOPE_CATALOG", Varchar),
            ("SCOPE_SCHEMA", Varchar),
            ("SCOPE_TABLE", Varchar),
            ("SOURCE_DATA_TYPE", Integer),
            ("IS_AUTOINCREMENT", Varchar),
            ("IS_GENERATEDCOLUMN", Varchar),
            ("IS_PRIMARYKEY", Boolean),
            ("IS_FOREIGNKEY", Boolean),
            ("REFERENCED_PRIMARYKEY", Varchar),
            ("REFERENCED_PRIMARYKEY_TABLE", Varchar),
        ],
        rows,
    ))
}

/// `type="index"`: the indexes of one table, in the order SQLite lists them (newest first), one row for each column.
fn indexes(conn: &Connection, request: &InfoRequest) -> Result<QueryResult, String> {
    let table = request.table.as_deref().unwrap_or_default();
    let name = matching_tables(conn, table)?.into_iter().find(|name| name.eq_ignore_ascii_case(table)).ok_or_else(|| missing_table(table))?;
    let quoted = name.replace('"', "\"\"");
    let mut statement = conn.prepare(&format!("PRAGMA index_list(\"{quoted}\")")).map_err(|e| e.to_string())?;
    let listed: Vec<(String, bool)> = statement
        .query_map([], |row| Ok((row.get::<_, String>(1)?, row.get::<_, i64>(2)? != 0)))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let mut rows = Vec::new();
    for (index, unique) in listed {
        let index_quoted = index.replace('"', "\"\"");
        let mut statement = conn.prepare(&format!("PRAGMA index_info(\"{index_quoted}\")")).map_err(|e| e.to_string())?;
        let columns: Vec<(i64, Option<String>)> = statement
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(2)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        for (sequence, column) in columns {
            let Some(column) = column else { continue };
            rows.push(vec![
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Text(name.clone()),
                SqlValue::Int(i64::from(!unique)),
                SqlValue::Null,
                SqlValue::Text(index.clone()),
                SqlValue::Text("Other Index".to_string()),
                SqlValue::Int(sequence + 1),
                SqlValue::Text(column),
                SqlValue::Null,
                SqlValue::Int(0),
                SqlValue::Int(0),
                SqlValue::Null,
            ]);
        }
    }
    use QueryColumnType::{Integer, Varchar};
    Ok(result(
        &[
            ("TABLE_CAT", Varchar),
            ("TABLE_SCHEM", Varchar),
            ("TABLE_NAME", Varchar),
            ("NON_UNIQUE", Integer),
            ("INDEX_QUALIFIER", Varchar),
            ("INDEX_NAME", Varchar),
            ("TYPE", Varchar),
            ("ORDINAL_POSITION", Integer),
            ("COLUMN_NAME", Varchar),
            ("ASC_OR_DESC", Varchar),
            ("CARDINALITY", Integer),
            ("PAGES", Integer),
            ("FILTER_CONDITION", Varchar),
        ],
        rows,
    ))
}

/// The JDBC code of a foreign key action (`importedKeyCascade` and the others).
fn key_rule(rule: &str) -> i64 {
    match rule.to_ascii_uppercase().as_str() {
        "CASCADE" => 0,
        "RESTRICT" => 1,
        "SET NULL" => 2,
        "SET DEFAULT" => 4,
        _ => 3,
    }
}

/// `type="foreignkeys"`: like `sqlite-jdbc`, the keys of other tables that point at the table.
fn foreign_keys(conn: &Connection, request: &InfoRequest) -> Result<QueryResult, String> {
    let table = request.table.as_deref().unwrap_or_default();
    let exists = table_entries(conn, Some(table), None)?.into_iter().any(|(name, _)| name.eq_ignore_ascii_case(table));
    if !exists {
        return Err("Unable to read foreignkeys metadata".to_string());
    }
    let mut rows = Vec::new();
    let mut referencing: Vec<String> = table_entries(conn, None, Some("TABLE"))?.into_iter().map(|(name, _)| name).collect();
    referencing.sort();
    for from_table in referencing {
        let quoted = from_table.replace('"', "\"\"");
        let mut statement = conn.prepare(&format!("PRAGMA foreign_key_list(\"{quoted}\")")).map_err(|e| e.to_string())?;
        let keys = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for key in keys {
            let (sequence, parent, from, to, on_update, on_delete) = key.map_err(|e| e.to_string())?;
            if !parent.eq_ignore_ascii_case(table) {
                continue;
            }
            rows.push(vec![
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Text(parent),
                text(to.as_deref()),
                SqlValue::Null,
                SqlValue::Null,
                SqlValue::Text(from_table.clone()),
                SqlValue::Text(from),
                SqlValue::Int(sequence + 1),
                SqlValue::Int(key_rule(&on_update)),
                SqlValue::Int(key_rule(&on_delete)),
                SqlValue::Text(String::new()),
                SqlValue::Text(String::new()),
                SqlValue::Int(5),
            ]);
        }
    }
    use QueryColumnType::{Integer, Varchar};
    Ok(result(
        &[
            ("PKTABLE_CAT", Varchar),
            ("PKTABLE_SCHEM", Varchar),
            ("PKTABLE_NAME", Varchar),
            ("PKCOLUMN_NAME", Varchar),
            ("FKTABLE_CAT", Varchar),
            ("FKTABLE_SCHEM", Varchar),
            ("FKTABLE_NAME", Varchar),
            ("FKCOLUMN_NAME", Varchar),
            ("KEY_SEQ", Integer),
            ("UPDATE_RULE", Integer),
            ("DELETE_RULE", Integer),
            ("FK_NAME", Varchar),
            ("PK_NAME", Varchar),
            ("DEFERRABILITY", Integer),
        ],
        rows,
    ))
}
