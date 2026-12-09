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

/// The driver trait — implement per DB engine.
pub trait DbDriver: Send + Sync {
    fn name(&self) -> &str;
    fn execute(&self, sql: &str, params: &[QueryParam]) -> Result<QueryResult, String>;
}
