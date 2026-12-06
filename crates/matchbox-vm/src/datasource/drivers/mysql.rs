//! The MySQL and MariaDB driver. Both speak the same protocol, so one client serves both and only
//! the name and the accepted `protocol` settings differ, as in the `bx-mysql` and `bx-mariadb` modules.

use crate::datasource::traits::{DatasourceConfig, DbDriver, QueryColumn, QueryColumnType, QueryParam, QueryResult, SqlValue};
use mysql::consts::ColumnType;
use mysql::prelude::Queryable;
use mysql::{OptsBuilder, Pool, PoolConstraints, PoolOpts, Value};

/// The port MySQL and MariaDB listen on.
const DEFAULT_PORT: u16 = 3306;
/// Character set number MySQL reports for binary columns.
const BINARY_CHARSET: u16 = 63;

/// Which of the two databases a driver talks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// MySQL, the `bx-mysql` module.
    MySql,
    /// MariaDB, the `bx-mariadb` module.
    MariaDb,
}

impl Flavor {
    /// The name the module gives the driver, used in its error messages.
    fn label(self) -> &'static str {
        match self {
            Self::MySql => "MySQL",
            Self::MariaDb => "MariaDB",
        }
    }

    /// The `protocol` values the module accepts, which pick client side load balancing and replication.
    fn protocols(self) -> &'static [&'static str] {
        match self {
            Self::MySql => &["loadbalance", "replication"],
            Self::MariaDb => &["failover", "loadbalance", "replication", "sequential"],
        }
    }
}

/// A pool of connections to a MySQL or MariaDB database.
pub struct MysqlDriver {
    /// Which database this is.
    flavor: Flavor,
    /// The connection pool.
    pool: Pool,
}

impl MysqlDriver {
    /// Opens a pool from the datasource settings, with the checks of the Java module.
    ///
    /// # Errors
    ///
    /// Fails with the module's messages when `database` is missing or `protocol` is not valid, when
    /// `protocol` asks for client side load balancing or replication (which MatchBox does not do),
    /// and when the server cannot be reached.
    pub fn new(config: &DatasourceConfig, flavor: Flavor) -> Result<Self, String> {
        let label = flavor.label();
        if config.database.is_empty() {
            return Err(format!("The database property is required for the {label} JDBC Driver"));
        }
        if let Some(protocol) = config.property("protocol") {
            if !flavor.protocols().contains(&protocol) {
                return Err(format!(
                    "The protocol '{protocol}' is not valid for the {label} Driver. Available protocols are [{}]",
                    flavor.protocols().join(", ")
                ));
            }
            return Err(format!("The protocol '{protocol}' needs client side {label} balancing, which MatchBox does not do. Connect to one server, or put a proxy in front."));
        }
        let constraints = PoolConstraints::new(1, config.max_connections.max(1) as usize).ok_or("maxConnections must be at least 1")?;
        let opts = OptsBuilder::new()
            .ip_or_hostname(Some(config.host_or_localhost()))
            .tcp_port(config.port_or(DEFAULT_PORT))
            .db_name(Some(config.database.as_str()))
            .user(Some(config.username.as_str()))
            .pass(Some(config.password.as_str()))
            .stmt_cache_size(250)
            .pool_opts(PoolOpts::default().with_constraints(constraints));
        let pool = Pool::new(opts).map_err(|e| format!("Failed to create connection pool: {e}"))?;
        Ok(Self { flavor, pool })
    }
}

impl DbDriver for MysqlDriver {
    fn name(&self) -> &str {
        match self.flavor {
            Flavor::MySql => "mysql",
            Flavor::MariaDb => "mariadb",
        }
    }

    fn execute(&self, sql: &str, params: &[QueryParam]) -> Result<QueryResult, String> {
        let mut conn = self.pool.get_conn().map_err(|e| format!("Failed to get connection: {e}"))?;
        let statement = conn.prep(sql).map_err(|e| format!("Query failed: {e}"))?;
        let values: Vec<Value> = params.iter().map(|p| to_mysql(&p.value)).collect();
        let mut result = conn.exec_iter(&statement, values).map_err(|e| format!("Query failed: {e}"))?;
        let columns: Vec<QueryColumn> = result
            .columns()
            .as_ref()
            .iter()
            .map(|c| QueryColumn { name: c.name_str().into_owned(), col_type: column_type(c.column_type(), c.character_set()) })
            .collect();
        let binary: Vec<bool> = result.columns().as_ref().iter().map(|c| c.character_set() == BINARY_CHARSET).collect();
        if columns.is_empty() {
            let affected = result.affected_rows() as usize;
            return Ok(QueryResult { columns, rows: vec![vec![]; affected] });
        }
        let mut rows = Vec::new();
        for row in result.by_ref() {
            let row = row.map_err(|e| format!("Query failed: {e}"))?;
            rows.push(row.unwrap().into_iter().enumerate().map(|(i, v)| from_mysql(v, binary.get(i).copied().unwrap_or(false))).collect());
        }
        Ok(QueryResult { columns, rows })
    }
}

/// A value to send as a statement parameter.
fn to_mysql(value: &SqlValue) -> Value {
    match value {
        SqlValue::Null => Value::NULL,
        SqlValue::Bool(b) => Value::Int(i64::from(*b)),
        SqlValue::Int(i) => Value::Int(*i),
        SqlValue::Float(f) => Value::Double(*f),
        SqlValue::Text(s) => Value::Bytes(s.clone().into_bytes()),
        SqlValue::Bytes(b) => Value::Bytes(b.clone()),
    }
}

/// A value read from a row. Dates and times become text like `2024-01-31 12:30:00`, bytes of a
/// binary column stay bytes and the rest is text.
fn from_mysql(value: Value, binary: bool) -> SqlValue {
    match value {
        Value::NULL => SqlValue::Null,
        Value::Bytes(bytes) if binary => SqlValue::Bytes(bytes),
        Value::Bytes(bytes) => SqlValue::Text(String::from_utf8_lossy(&bytes).into_owned()),
        Value::Int(i) => SqlValue::Int(i),
        Value::UInt(u) => i64::try_from(u).map_or_else(|_| SqlValue::Text(u.to_string()), SqlValue::Int),
        Value::Float(f) => SqlValue::Float(f64::from(f)),
        Value::Double(d) => SqlValue::Float(d),
        Value::Date(y, mo, d, h, mi, s, micro) => {
            let date = format!("{y:04}-{mo:02}-{d:02}");
            if (h, mi, s, micro) == (0, 0, 0, 0) {
                SqlValue::Text(date)
            } else if micro == 0 {
                SqlValue::Text(format!("{date} {h:02}:{mi:02}:{s:02}"))
            } else {
                SqlValue::Text(format!("{date} {h:02}:{mi:02}:{s:02}.{micro:06}"))
            }
        }
        Value::Time(negative, days, h, mi, s, micro) => {
            let hours = u32::from(h) + days * 24;
            let sign = if negative { "-" } else { "" };
            if micro == 0 {
                SqlValue::Text(format!("{sign}{hours:02}:{mi:02}:{s:02}"))
            } else {
                SqlValue::Text(format!("{sign}{hours:02}:{mi:02}:{s:02}.{micro:06}"))
            }
        }
    }
}

/// The query column type of a MySQL column.
fn column_type(kind: ColumnType, charset: u16) -> QueryColumnType {
    use ColumnType::*;
    match kind {
        MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_INT24 | MYSQL_TYPE_LONG | MYSQL_TYPE_YEAR => QueryColumnType::Integer,
        MYSQL_TYPE_LONGLONG => QueryColumnType::BigInt,
        MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE => QueryColumnType::Double,
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => QueryColumnType::Decimal,
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => QueryColumnType::Date,
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_DATETIME | MYSQL_TYPE_TIMESTAMP2 | MYSQL_TYPE_DATETIME2 => QueryColumnType::Timestamp,
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB | MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING | MYSQL_TYPE_STRING
            if charset == BINARY_CHARSET =>
        {
            QueryColumnType::Blob
        }
        MYSQL_TYPE_NULL => QueryColumnType::Null,
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB | MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING | MYSQL_TYPE_STRING => {
            QueryColumnType::Varchar
        }
        other => QueryColumnType::Other(format!("{other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(database: &str, properties: &[(&str, &str)]) -> DatasourceConfig {
        DatasourceConfig {
            driver: "mysql".into(),
            host: String::new(),
            port: 0,
            database: database.into(),
            username: "u".into(),
            password: "p".into(),
            max_connections: 2,
            properties: properties.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        }
    }

    fn error(config: &DatasourceConfig, flavor: Flavor) -> String {
        MysqlDriver::new(config, flavor).err().expect("an error")
    }

    #[test]
    fn the_database_is_required() {
        assert_eq!(error(&config("", &[]), Flavor::MySql), "The database property is required for the MySQL JDBC Driver");
        assert_eq!(error(&config("", &[]), Flavor::MariaDb), "The database property is required for the MariaDB JDBC Driver");
    }

    #[test]
    fn protocols_are_checked_like_the_modules_and_refused_when_they_need_a_balancer() {
        assert_eq!(
            error(&config("db", &[("protocol", "failover")]), Flavor::MySql),
            "The protocol 'failover' is not valid for the MySQL Driver. Available protocols are [loadbalance, replication]"
        );
        assert!(error(&config("db", &[("Protocol", "replication")]), Flavor::MySql).contains("needs client side MySQL balancing"));
        assert!(error(&config("db", &[("protocol", "failover")]), Flavor::MariaDb).contains("needs client side MariaDB balancing"));
    }

    #[test]
    fn values_read_like_the_jdbc_driver() {
        assert_eq!(from_mysql(Value::Date(2024, 1, 31, 0, 0, 0, 0), false), SqlValue::Text("2024-01-31".into()));
        assert_eq!(from_mysql(Value::Date(2024, 1, 31, 12, 30, 5, 0), false), SqlValue::Text("2024-01-31 12:30:05".into()));
        assert_eq!(from_mysql(Value::Time(true, 1, 2, 3, 4, 0), false), SqlValue::Text("-26:03:04".into()));
        assert_eq!(from_mysql(Value::Bytes(vec![1, 2]), true), SqlValue::Bytes(vec![1, 2]));
        assert_eq!(from_mysql(Value::Bytes(b"hi".to_vec()), false), SqlValue::Text("hi".into()));
        assert_eq!(from_mysql(Value::UInt(u64::MAX), false), SqlValue::Text(u64::MAX.to_string()));
        assert_eq!(column_type(ColumnType::MYSQL_TYPE_LONGLONG, 63), QueryColumnType::BigInt);
        assert_eq!(column_type(ColumnType::MYSQL_TYPE_BLOB, 63), QueryColumnType::Blob);
        assert_eq!(column_type(ColumnType::MYSQL_TYPE_BLOB, 45), QueryColumnType::Varchar);
    }

    /// The datasource named by `MATCHBOX_TEST_MYSQL` as `host,port,database,user,password`, if set.
    /// Live tests need a running server, so they only run when it is.
    fn live(flavor: &str) -> Option<DatasourceConfig> {
        let setting = std::env::var("MATCHBOX_TEST_MYSQL").ok()?;
        let [host, port, database, user, password] = setting.split(',').collect::<Vec<_>>()[..] else { return None };
        Some(DatasourceConfig {
            driver: flavor.into(),
            host: host.into(),
            port: port.parse().ok()?,
            database: database.into(),
            username: user.into(),
            password: password.into(),
            max_connections: 2,
            properties: Vec::new(),
        })
    }

    #[test]
    fn live_statements_parameters_and_types() {
        let Some(config) = live("mariadb") else { return };
        let driver = MysqlDriver::new(&config, Flavor::MariaDb).unwrap();
        let run = |sql: &str, params: Vec<SqlValue>| driver.execute(sql, &params.into_iter().map(|value| QueryParam { value, sql_type: None }).collect::<Vec<_>>());
        run("DROP TABLE IF EXISTS mb_driver_test", vec![]).unwrap();
        run("CREATE TABLE mb_driver_test (id BIGINT PRIMARY KEY, name VARCHAR(50), score DOUBLE, data LONGBLOB, at DATETIME)", vec![]).unwrap();
        let inserted = run(
            "INSERT INTO mb_driver_test VALUES (?, ?, ?, ?, ?)",
            vec![SqlValue::Int(1), SqlValue::Text("one".into()), SqlValue::Float(1.5), SqlValue::Bytes(vec![0, 1, 255]), SqlValue::Text("2024-01-31 12:30:05".into())],
        )
        .unwrap();
        assert_eq!(inserted.rows.len(), 1, "one affected row");
        run("INSERT INTO mb_driver_test VALUES (2, NULL, NULL, NULL, NULL)", vec![]).unwrap();
        let rows = run("SELECT * FROM mb_driver_test ORDER BY id", vec![]).unwrap();
        assert_eq!(rows.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "name", "score", "data", "at"]);
        assert_eq!(rows.columns[0].col_type, QueryColumnType::BigInt);
        assert_eq!(rows.columns[3].col_type, QueryColumnType::Blob);
        assert_eq!(
            rows.rows[0],
            vec![SqlValue::Int(1), SqlValue::Text("one".into()), SqlValue::Float(1.5), SqlValue::Bytes(vec![0, 1, 255]), SqlValue::Text("2024-01-31 12:30:05".into())]
        );
        assert_eq!(rows.rows[1], vec![SqlValue::Int(2), SqlValue::Null, SqlValue::Null, SqlValue::Null, SqlValue::Null]);
        let none = run("SELECT * FROM mb_driver_test WHERE id = ?", vec![SqlValue::Int(99)]).unwrap();
        assert!(none.rows.is_empty() && none.columns.len() == 5, "an empty result keeps its columns");
        assert_eq!(run("UPDATE mb_driver_test SET name = 'x'", vec![]).unwrap().rows.len(), 2);
        assert!(run("SELECT * FROM no_such_table", vec![]).unwrap_err().starts_with("Query failed:"));
        run("DROP TABLE mb_driver_test", vec![]).unwrap();
    }
}
