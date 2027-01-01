//! The SQL Server driver, with the settings and defaults of the `bx-mssql` module.
//!
//! `tiberius` is asynchronous, so the driver owns a small runtime and blocks on it. Connections are
//! kept in a free list, so a query takes one, runs, and puts it back.

use crate::datasource::traits::{Canceller, DatasourceConfig, DbConnection, DbDriver, QueryParam};

use crate::query::{QueryColumn, QueryColumnType, QueryResult, SqlValue};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use std::sync::{Arc, Mutex};
use tiberius::{AuthMethod, Client, ColumnData, ColumnType, Config, FromSql, SqlBrowser, ToSql};
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

/// The port SQL Server listens on.
const DEFAULT_PORT: u16 = 1433;
/// First words of a statement that returns rows. Anything else runs as a command and reports the rows it changed.
const QUERY_WORDS: [&str; 5] = ["select", "with", "exec", "execute", "values"];

/// A connection to SQL Server.
type Connection = Client<Compat<TcpStream>>;

/// The state a [`MssqlDriver`] shares with the connections it hands out.
struct Shared {
    /// Runs the asynchronous client.
    runtime: Runtime,
    /// How to connect.
    config: Config,
    /// Whether to find the port through the SQL Server Browser, which a named instance needs when no port is given.
    named_instance: bool,
    /// Connections that are not in use, at most `max_idle` of them.
    idle: Mutex<Vec<Connection>>,
    /// The most connections kept open between queries.
    max_idle: usize,
}

/// A pool of connections to a SQL Server database.
pub struct MssqlDriver {
    /// The runtime, settings and idle connections.
    shared: Arc<Shared>,
}

impl MssqlDriver {
    /// Opens a pool from the datasource settings, with the checks of the Java module, and connects once to prove the settings work.
    ///
    /// Settings: `instanceName` selects a named instance, and then `port` is optional. `trustServerCertificate`
    /// defaults to true, as in the module.
    ///
    /// # Errors
    ///
    /// Fails with the module's message when `database` is missing, and when the server cannot be reached.
    pub fn new(config: &DatasourceConfig) -> Result<Self, String> {
        if config.database.is_empty() {
            return Err("The database property is required for the Microsoft JDBC Driver".to_string());
        }
        let mut client_config = Config::new();
        client_config.host(config.host_or_localhost());
        client_config.database(&config.database);
        client_config.authentication(AuthMethod::sql_server(&config.username, &config.password));
        let instance = config.property("instanceName");
        if let Some(instance) = instance {
            client_config.instance_name(instance);
        }
        // With an instance name the port is optional: the SQL Server Browser knows it.
        let named_instance = instance.is_some() && config.port == 0;
        if !named_instance {
            client_config.port(config.port_or(DEFAULT_PORT));
        }
        let trust = config.property("trustServerCertificate").is_none_or(|v| !v.eq_ignore_ascii_case("false"));
        if trust {
            client_config.trust_cert();
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|e| format!("Failed to start the SQL Server client: {e}"))?;
        let shared = Shared { runtime, config: client_config, named_instance, idle: Mutex::new(Vec::new()), max_idle: config.max_connections.max(1) as usize };
        let first = shared.open()?;
        shared.give_back(first);
        Ok(Self { shared: Arc::new(shared) })
    }
}

impl Shared {

    /// Opens a connection.
    fn open(&self) -> Result<Connection, String> {
        self.runtime.block_on(async {
            let tcp = if self.named_instance {
                TcpStream::connect_named(&self.config).await.map_err(|e| e.to_string())
            } else {
                TcpStream::connect(self.config.get_addr()).await.map_err(|e| e.to_string())
            }
            .map_err(|e| format!("Failed to get connection: {e}"))?;
            tcp.set_nodelay(true).map_err(|e| e.to_string())?;
            Client::connect(self.config.clone(), tcp.compat_write()).await.map_err(|e| format!("Failed to get connection: {e}"))
        })
    }

    /// A free connection, or a new one.
    fn take(&self) -> Result<Connection, String> {
        let idle = self.idle.lock().unwrap_or_else(|p| p.into_inner()).pop();
        match idle {
            Some(connection) => Ok(connection),
            None => self.open(),
        }
    }

    /// Keeps a connection for the next query, unless enough are kept already.
    fn give_back(&self, connection: Connection) {
        let mut idle = self.idle.lock().unwrap_or_else(|p| p.into_inner());
        if idle.len() < self.max_idle {
            idle.push(connection);
        }
    }
}

impl DbDriver for MssqlDriver {
    fn name(&self) -> &str {
        "mssql"
    }

    fn database_info(&self, request: &crate::datasource::traits::InfoRequest) -> Result<QueryResult, String> {
        super::info_sql::run(self, super::info_sql::Dialect::Mssql, request)
    }

    fn connect(&self) -> Result<Box<dyn DbConnection>, String> {
        Ok(Box::new(MssqlConnection { shared: self.shared.clone(), connection: Some(self.shared.take()?) }))
    }
}

/// A connection checked out of an [`MssqlDriver`]. A good connection goes back to the pool when this drops.
struct MssqlConnection {
    /// The pool the connection returns to.
    shared: Arc<Shared>,
    /// The connection; `None` after a statement failed, because it may be broken.
    connection: Option<Connection>,
}

impl Drop for MssqlConnection {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            self.shared.give_back(connection);
        }
    }
}

impl DbConnection for MssqlConnection {
    /// SQL Server connections cannot be interrupted from outside, so the call does nothing and a
    /// statement with a `timeout` is given up on instead.
    fn canceller(&self) -> Canceller {
        Box::new(|| {})
    }

    fn execute(&mut self, sql: &str, params: &[QueryParam]) -> Result<QueryResult, String> {
        let Some(mut connection) = self.connection.take() else { return Err("The connection is closed".to_string()) };
        let sql = convert_placeholders(sql);
        let values: Vec<Box<dyn ToSql>> = params.iter().map(|p| to_sql(&p.value)).collect();
        let refs: Vec<&dyn ToSql> = values.iter().map(|v| v.as_ref()).collect();
        let returns_rows = sql.split_whitespace().next().is_some_and(|w| QUERY_WORDS.contains(&w.to_ascii_lowercase().as_str()));
        let result: Result<QueryResult, tiberius::error::Error> = self.shared.runtime.block_on(async {
            if !returns_rows {
                let done = connection.execute(sql.as_str(), &refs).await?;
                let total = done.total() as usize;
                return Ok(QueryResult { columns: vec![], rows: vec![vec![]; total], update_count: Some(total), ..Default::default() });
            }
            let mut stream = connection.query(sql.as_str(), &refs).await?;
            let columns: Vec<QueryColumn> = stream
                .columns()
                .await?
                .unwrap_or_default()
                .iter()
                .map(|c| QueryColumn { name: c.name().to_string(), col_type: column_type(c.column_type()) })
                .collect();
            let rows = stream.into_first_result().await?;
            Ok(QueryResult { columns, rows: rows.into_iter().map(|row| row.into_iter().map(from_sql).collect()).collect(), ..Default::default() })
        });
        // An error the server reported (a bad statement, a constraint) leaves the connection usable, which a
        // transaction relies on. Any other error may have broken it, so the connection is dropped.
        match result {
            Ok(result) => {
                self.connection = Some(connection);
                Ok(result)
            }
            Err(error) => {
                if matches!(error, tiberius::error::Error::Server(_)) {
                    self.connection = Some(connection);
                }
                Err(format!("Query failed: {error}"))
            }
        }
    }
}

/// Replaces `?` placeholders outside string literals with `@P1`, `@P2`, ...
fn convert_placeholders(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len() + 8);
    let (mut n, mut in_string) = (1, false);
    for c in sql.chars() {
        match c {
            '\'' => {
                in_string = !in_string;
                out.push(c);
            }
            '?' if !in_string => {
                out.push_str(&format!("@P{n}"));
                n += 1;
            }
            _ => out.push(c),
        }
    }
    out
}

/// A statement parameter. A null goes as text, which SQL Server converts to the column's type.
fn to_sql(value: &SqlValue) -> Box<dyn ToSql> {
    match value {
        SqlValue::Null => Box::new(Option::<String>::None),
        SqlValue::Bool(b) => Box::new(*b),
        SqlValue::Int(i) => Box::new(*i),
        SqlValue::Float(f) => Box::new(*f),
        SqlValue::Text(s) => Box::new(s.clone()),
        SqlValue::Bytes(b) => Box::new(b.clone()),
    }
}

/// A value read from a row. Dates and times become text like `2024-01-31 12:30:00`.
fn from_sql(data: ColumnData<'static>) -> SqlValue {
    let text = |value: Option<String>| value.map_or(SqlValue::Null, SqlValue::Text);
    match &data {
        ColumnData::U8(v) => v.map_or(SqlValue::Null, |v| SqlValue::Int(i64::from(v))),
        ColumnData::I16(v) => v.map_or(SqlValue::Null, |v| SqlValue::Int(i64::from(v))),
        ColumnData::I32(v) => v.map_or(SqlValue::Null, |v| SqlValue::Int(i64::from(v))),
        ColumnData::I64(v) => v.map_or(SqlValue::Null, SqlValue::Int),
        ColumnData::F32(v) => v.map_or(SqlValue::Null, |v| SqlValue::Float(f64::from(v))),
        ColumnData::F64(v) => v.map_or(SqlValue::Null, SqlValue::Float),
        ColumnData::Bit(v) => v.map_or(SqlValue::Null, SqlValue::Bool),
        ColumnData::String(v) => text(v.as_ref().map(|s| s.to_string())),
        ColumnData::Binary(v) => v.as_ref().map_or(SqlValue::Null, |b| SqlValue::Bytes(b.to_vec())),
        ColumnData::Guid(v) => text(v.map(|g| g.to_string())),
        ColumnData::Numeric(v) => v.map_or(SqlValue::Null, |n| SqlValue::Float(f64::from(n))),
        ColumnData::Xml(v) => text(v.as_ref().map(|x| x.to_string())),
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) | ColumnData::DateTime2(_) => {
            text(NaiveDateTime::from_sql(&data).ok().flatten().map(|d| d.format("%Y-%m-%d %H:%M:%S%.f").to_string()))
        }
        ColumnData::Date(_) => text(NaiveDate::from_sql(&data).ok().flatten().map(|d| d.to_string())),
        ColumnData::Time(_) => text(NaiveTime::from_sql(&data).ok().flatten().map(|t| t.format("%H:%M:%S%.f").to_string())),
        ColumnData::DateTimeOffset(_) => text(DateTime::<Utc>::from_sql(&data).ok().flatten().map(|d| d.to_rfc3339())),
    }
}

/// The query column type of a SQL Server column.
fn column_type(kind: ColumnType) -> QueryColumnType {
    match kind {
        ColumnType::Int1 | ColumnType::Int2 | ColumnType::Int4 | ColumnType::Intn => QueryColumnType::Integer,
        ColumnType::Int8 => QueryColumnType::BigInt,
        ColumnType::Float4 | ColumnType::Float8 | ColumnType::Floatn => QueryColumnType::Double,
        ColumnType::Decimaln | ColumnType::Numericn | ColumnType::Money | ColumnType::Money4 => QueryColumnType::Decimal,
        ColumnType::Bit | ColumnType::Bitn => QueryColumnType::Boolean,
        ColumnType::Daten => QueryColumnType::Date,
        ColumnType::Datetime | ColumnType::Datetime4 | ColumnType::Datetimen | ColumnType::Datetime2 | ColumnType::DatetimeOffsetn => QueryColumnType::Timestamp,
        ColumnType::BigVarBin | ColumnType::BigBinary | ColumnType::Image => QueryColumnType::Blob,
        ColumnType::Null => QueryColumnType::Null,
        ColumnType::BigVarChar | ColumnType::BigChar | ColumnType::NVarchar | ColumnType::NChar | ColumnType::Text | ColumnType::NText => QueryColumnType::Varchar,
        other => QueryColumnType::Other(format!("{other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_become_numbered_parameters_outside_strings() {
        assert_eq!(convert_placeholders("select * from t where a = ? and b = '?' and c = ?"), "select * from t where a = @P1 and b = '?' and c = @P2");
        assert_eq!(convert_placeholders("exec p @name=?"), "exec p @name=@P1");
    }

    #[test]
    fn the_database_is_required() {
        let config = DatasourceConfig {
            driver: "mssql".into(),
            host: String::new(),
            port: 0,
            database: String::new(),
            username: String::new(),
            password: String::new(),
            max_connections: 1,
            properties: Vec::new(),
        };
        assert_eq!(MssqlDriver::new(&config).err().unwrap(), "The database property is required for the Microsoft JDBC Driver");
    }
}
