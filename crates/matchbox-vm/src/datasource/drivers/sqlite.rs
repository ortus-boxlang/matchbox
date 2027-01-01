//This is the driver for the implementation of SQLite.

use crate::datasource::traits::{Canceller, DatasourceConfig, DbConnection, DbDriver, QueryParam};

use crate::query::{QueryColumn, QueryColumnType, QueryResult, SqlValue};
use rusqlite::{
    Connection, OpenFlags,
    types::{Value, ValueRef},
};
use std::sync::{Arc, Mutex}; //Keeps code consistant, acts like a lock. //Takes matchbox's types to be converted to SQL

pub struct SqliteDriver {
    /// The one connection. Its lock keeps two statements from colliding.
    conn: Arc<Mutex<Connection>>,
}

//Build the driver: opens the db named in the config and creates a new db in RAM.
impl SqliteDriver {
    /// Opens the database named by the datasource, with the settings of the `bx-sqlite` module.
    ///
    /// # Errors
    ///
    /// Fails with the module's message when `database` is empty, and when the file cannot be opened.
    pub fn new(config: &DatasourceConfig) -> Result<Self, String> {
        if config.database.is_empty() {
            return Err("The database property is required for the SQLite JDBC Driver".to_string());
        }
        let target = open_target(&config.database);
        let conn = Connection::open_with_flags(&target, OpenFlags::default() | OpenFlags::SQLITE_OPEN_URI)
            .map_err(|e| format!("Failed to open SQLite database '{}': {}", config.database, e))?; //Fail: return specific error to user, instead of exiting suddenly.
        Ok(SqliteDriver {
            conn: Arc::new(Mutex::new(conn)),
        }) //Pass: return OK.
    }
}

/// What to open for a `database` setting, as the `bx-sqlite` module reads it: `:memory:` is a private
/// in-memory database, `memory:name` a named one that every connection to it shares, `file:` URIs
/// are left alone, and in a file path backslashes become forward slashes.
///
/// # Examples
///
/// ```
/// use matchbox_vm::datasource::drivers::sqlite::open_target;
/// assert_eq!(open_target("memory:cache;x=1"), "file:cache?mode=memory&cache=shared");
/// assert_eq!(open_target("memory:"), ":memory:");
/// assert_eq!(open_target("C:\\data\\app.db"), "C:/data/app.db");
/// ```
pub fn open_target(database: &str) -> String {
    if database == ":memory:" || database.starts_with("file:") {
        return database.to_string();
    }
    if let Some(name) = database.strip_prefix("memory:") {
        let name = name.split(';').next().unwrap_or_default();
        return if name.trim().is_empty() { ":memory:".to_string() } else { format!("file:{name}?mode=memory&cache=shared") };
    }
    database.replace('\\', "/")
}

fn sqlite_value_to_value(value: SqlValue) -> Value {
    match value {
        SqlValue::Null => Value::Null,
        SqlValue::Bool(value) => Value::Integer(if value { 1 } else { 0 }),
        SqlValue::Int(value) => Value::Integer(value),
        SqlValue::Float(value) => Value::Real(value),
        SqlValue::Text(value) => Value::Text(value),
        SqlValue::Bytes(value) => Value::Blob(value),
    }
}

fn sqlite_value_from_ref(value: ValueRef<'_>) -> Result<SqlValue, String> {
    match value {
        ValueRef::Null => Ok(SqlValue::Null),
        ValueRef::Integer(value) => Ok(SqlValue::Int(value)),
        ValueRef::Real(value) => Ok(SqlValue::Float(value)),
        ValueRef::Text(value) => Ok(SqlValue::Text(String::from_utf8_lossy(value).into_owned())),
        ValueRef::Blob(value) => Ok(SqlValue::Bytes(value.to_vec())),
    }
}

/// The column type for a declared SQLite type, by SQLite's own affinity rules.
fn sqlite_col_type(decl_type: &str) -> QueryColumnType {
    let declared = decl_type.to_ascii_uppercase();
    if declared.contains("INT") {
        QueryColumnType::Integer
    } else if declared.contains("CHAR") || declared.contains("CLOB") || declared.contains("TEXT") {
        QueryColumnType::Varchar
    } else if declared.contains("BLOB") {
        QueryColumnType::Blob
    } else if declared.contains("REAL") || declared.contains("FLOA") || declared.contains("DOUB") {
        QueryColumnType::Double
    } else if declared.contains("NUM") || declared.contains("DEC") {
        QueryColumnType::Decimal
    } else {
        QueryColumnType::Other("sqlite".to_string())
    }
}

//We have to make the SQLite driver fit into the rulebook of the DbDriver already set.

impl DbDriver for SqliteDriver {
    fn name(&self) -> &str {
        "sqlite"
    }

    fn connect(&self) -> Result<Box<dyn DbConnection>, String> {
        Ok(Box::new(SqliteConnection { conn: self.conn.clone() }))
    }

    fn database_info(&self, request: &crate::datasource::traits::InfoRequest) -> Result<QueryResult, String> {
        let conn = self.conn.lock().map_err(|_| "SQLite connection lock failed".to_string())?;
        super::sqlite_info::run(&conn, request)
    }
}

/// A handle on the one SQLite connection. Statements from every handle run one at a time.
struct SqliteConnection {
    /// The connection of the driver.
    conn: Arc<Mutex<Connection>>,
}

impl DbConnection for SqliteConnection {
    /// SQLite's JDBC driver reads a statement timeout as the time to wait for a lock held by another
    /// connection, and never stops a running statement, so this does the same: it sets the busy timeout.
    fn set_query_timeout(&mut self, timeout: std::time::Duration) -> bool {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.busy_timeout(timeout);
        }
        true
    }

    /// Interrupts the running statement through SQLite's interrupt handle. It does not wait for the
    /// statement lock, which the running statement holds.
    fn canceller(&self) -> Canceller {
        let handle = self.conn.lock().ok().map(|conn| conn.get_interrupt_handle());
        Box::new(move || {
            if let Some(handle) = &handle {
                handle.interrupt();
            }
        })
    }

    fn execute(&mut self, sql: &str, params: &[QueryParam]) -> Result<QueryResult, String> {
        let conn = self.conn.lock().map_err(|_| "SQLite connection lock failed".to_string())?;
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| format!("SQLite prepare failed: {}", e))?;

        let sqlite_params: Vec<Value> = params
            .iter()
            .map(|param| sqlite_value_to_value(param.value.clone()))
            .collect();

        let column_count = stmt.column_count();
        let columns: Vec<QueryColumn> = stmt
            .column_names()
            .into_iter()
            .into_iter()
            .zip(stmt.columns().into_iter().map(|column| column.decl_type().unwrap_or("").to_string()))
            .map(|(name, declared)| QueryColumn {
                name: name.to_string(),
                col_type: sqlite_col_type(&declared),
            })
            .collect();

        if column_count == 0 {
            let affected = if sqlite_params.is_empty() {
                stmt.execute([])
            } else {
                stmt.execute(rusqlite::params_from_iter(sqlite_params.iter()))
            }
            .map_err(|e| format!("SQLite execution failed: {}", e))?;
            // JDBC reports the key of the last inserted row; SQLite calls it the rowid.
            let generated_key = (affected > 0 && sql.trim_start().to_ascii_lowercase().starts_with("insert"))
                .then(|| SqlValue::Int(conn.last_insert_rowid()));
            return Ok(QueryResult {
                columns: Vec::new(),
                rows: vec![vec![]; affected as usize],
                update_count: Some(affected as usize),
                generated_key,
            });
        }

        let mut rows = if sqlite_params.is_empty() {
            stmt.query([])
        } else {
            stmt.query(rusqlite::params_from_iter(sqlite_params.iter()))
        }
        .map_err(|e| format!("SQLite query failed: {}", e))?;

        let mut result_rows = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|e| format!("SQLite row fetch failed: {}", e))?
        {
            let mut values = Vec::with_capacity(column_count);
            for index in 0..column_count {
                let raw_value = row
                    .get_ref(index)
                    .map_err(|e| format!("SQLite column {} conversion failed: {}", index, e))?;
                values.push(sqlite_value_from_ref(raw_value)?);
            }
            result_rows.push(values);
        }

        Ok(QueryResult {
            columns,
            rows: result_rows, ..Default::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::SqlValue;

    #[test]
    fn sqlite_select_returns_query_result() {
        let driver = SqliteDriver::new(&DatasourceConfig {
            driver: "sqlite".to_string(),
            host: String::new(),
            port: 0,
            database: ":memory:".to_string(),
            username: String::new(),
            password: String::new(),
            max_connections: 1,
            properties: Vec::new(),
        })
        .unwrap();

        let result = driver.execute("SELECT 1 AS val", &[]).unwrap();
        assert_eq!(result.columns.len(), 1);
        assert_eq!(result.columns[0].name, "val");
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0], vec![SqlValue::Int(1)]);
    }

    #[test]
    fn sqlite_blob_result_is_bytes() {
        let driver = SqliteDriver::new(&DatasourceConfig {
            driver: "sqlite".to_string(),
            host: String::new(),
            port: 0,
            database: ":memory:".to_string(),
            username: String::new(),
            password: String::new(),
            max_connections: 1,
            properties: Vec::new(),
        })
        .unwrap();

        let result = driver.execute("SELECT CAST(x'0102' AS BLOB) AS val", &[]).unwrap();
        assert_eq!(result.rows, vec![vec![SqlValue::Bytes(vec![1, 2])]]);
    }
}
