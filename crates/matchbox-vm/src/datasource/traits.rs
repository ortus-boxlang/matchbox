#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryColumnType {
    Varchar,
    Integer,
    BigInt,
    Double,
    Decimal,
    Boolean,
    Date,
    Timestamp,
    Blob,
    Null,
    Other(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
}

#[derive(Debug, Clone)]
pub struct QueryParam {
    pub value: SqlValue,
    /// Optional CF-style SQL type hint: "CF_SQL_VARCHAR", "CF_SQL_INTEGER", etc.
    pub sql_type: Option<String>,
}

#[derive(Debug, Clone)]
pub struct QueryColumn {
    pub name: String,
    pub col_type: QueryColumnType,
}

/// What a statement returned: the rows of a query, or how many rows a statement changed.
#[derive(Debug, Clone, Default)]
pub struct QueryResult {
    pub columns: Vec<QueryColumn>,
    /// Row-major: `rows[row_idx][col_idx]`
    pub rows: Vec<Vec<SqlValue>>,
    /// Rows changed by an `INSERT`, `UPDATE` or `DELETE`; `None` for a statement that returns rows.
    pub update_count: Option<usize>,
    /// The key the database generated for an `INSERT`, when the driver can tell.
    pub generated_key: Option<SqlValue>,
}

/// The settings of one datasource, as `datasourceRegister()`, `this.datasources` or `matchbox.toml` give them.
#[derive(Debug, Clone)]
pub struct DatasourceConfig {
    /// The driver name, such as `postgresql`, `sqlite`, `mysql`, `mariadb` or `mssql`.
    pub driver: String,
    /// The host name. Empty means `localhost`.
    pub host: String,
    /// The port. 0 means the driver's default.
    pub port: u16,
    /// The database name, or the file of an SQLite database.
    pub database: String,
    /// The user name.
    pub username: String,
    /// The password.
    pub password: String,
    /// The largest number of connections the pool opens.
    pub max_connections: u32,
    /// Settings only some drivers read, such as `instanceName` or `protocol`, in the order given.
    pub properties: Vec<(String, String)>,
}

impl DatasourceConfig {
    /// A driver specific setting, matched ignoring case. `None` when it is missing or empty.
    pub fn property(&self, name: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }

    /// The host, `localhost` when none was given.
    pub fn host_or_localhost(&self) -> &str {
        if self.host.is_empty() { "localhost" } else { &self.host }
    }

    /// The port, or the driver's default when none was given.
    pub fn port_or(&self, default: u16) -> u16 {
        if self.port == 0 { default } else { self.port }
    }
}

/// What `bx:dbInfo` asks a driver for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoKind {
    /// The databases and schemas of the connection.
    DbNames,
    /// The tables, views and system tables.
    Tables,
    /// The columns of the tables that match.
    Columns,
    /// The foreign keys that point at a table, as JDBC's exported keys do.
    ForeignKeys,
    /// The indexes of a table.
    Index,
    /// The stored procedures.
    Procedures,
    /// The versions of the database and the driver.
    Version,
}

/// One `bx:dbInfo` request.
#[derive(Debug, Clone)]
pub struct InfoRequest {
    /// What to list.
    pub kind: InfoKind,
    /// The `table` attribute: a name, or a pattern with `%` and `_`.
    pub table: Option<String>,
    /// The `pattern` attribute, which filters table and procedure names.
    pub pattern: Option<String>,
    /// The `filter` attribute: a table type (`TABLE`, `VIEW`, `SYSTEM TABLE` or `GLOBAL TEMPORARY`).
    pub filter: Option<String>,
    /// The `dbname` attribute.
    pub dbname: Option<String>,
}

/// One connection to a database, checked out of a driver. It is what a transaction pins, and what a
/// statement with a `timeout` runs on, so the statement can be interrupted from another thread.
pub trait DbConnection: Send {
    /// Runs one statement on this connection.
    ///
    /// # Errors
    ///
    /// Fails with the driver's message when the statement cannot be prepared or run.
    fn execute(&mut self, sql: &str, params: &[QueryParam]) -> Result<QueryResult, String>;

    /// Gives the driver the statement `timeout` of a call. Returns `true` when the driver applies it
    /// itself, and `false` when the caller has to enforce it by calling [`DbConnection::canceller`] once
    /// the time is up. The default leaves it to the caller.
    fn set_query_timeout(&mut self, _timeout: std::time::Duration) -> bool {
        false
    }

    /// A function that interrupts the statement this connection is running, safe to call from any
    /// thread. It does nothing when the driver cannot interrupt a statement.
    fn canceller(&self) -> Canceller;
}

/// Interrupts the statement a connection is running. See [`DbConnection::canceller`].
pub type Canceller = Box<dyn Fn() + Send + Sync>;

/// The driver trait: implement it per database engine.
pub trait DbDriver: Send + Sync {
    /// The driver name, such as `sqlite` or `postgresql`.
    fn name(&self) -> &str;

    /// Checks a connection out of the driver. The connection goes back to the pool when it is dropped.
    ///
    /// # Errors
    ///
    /// Fails when no connection can be opened.
    fn connect(&self) -> Result<Box<dyn DbConnection>, String>;

    /// The metadata `bx:dbInfo` shows, in the shape of the JDBC `DatabaseMetaData` method of that name.
    ///
    /// # Errors
    ///
    /// Fails with a message when the table does not exist or the driver cannot read the metadata. The default
    /// is for a driver that cannot.
    fn database_info(&self, _request: &InfoRequest) -> Result<QueryResult, String> {
        Err(format!("The {} driver does not support dbInfo", self.name()))
    }

    /// Runs one statement on a connection of its own.
    ///
    /// # Errors
    ///
    /// Fails when no connection can be opened or the statement fails.
    fn execute(&self, sql: &str, params: &[QueryParam]) -> Result<QueryResult, String> {
        self.connect()?.execute(sql, params)
    }
}
