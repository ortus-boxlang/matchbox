//! The database drivers MatchBox has built in, and [`create`], which picks one from a datasource's `driver` setting.

#[cfg(feature = "bif-datasource")]
pub mod info_sql;
#[cfg(feature = "bif-datasource")]
pub mod mssql;
#[cfg(feature = "bif-datasource")]
pub mod mysql;
#[cfg(feature = "bif-datasource")]
pub mod postgres;
#[cfg(feature = "bif-datasource")]
pub mod sqlite;
#[cfg(feature = "bif-datasource")]
pub mod sqlite_info;

#[cfg(feature = "bif-datasource")]
use super::traits::{DatasourceConfig, DbDriver};
#[cfg(feature = "bif-datasource")]
use std::sync::Arc;

/// Opens the driver a datasource's `driver` setting names, matched ignoring case.
///
/// # Errors
///
/// Fails when no built-in driver has that name, or the driver cannot open its pool.
#[cfg(feature = "bif-datasource")]
pub fn create(config: &DatasourceConfig) -> Result<Arc<dyn DbDriver>, String> {
    Ok(match config.driver.to_lowercase().as_str() {
        "postgresql" | "postgres" => Arc::new(postgres::PostgresDriver::new(config)?),
        "sqlite" => Arc::new(sqlite::SqliteDriver::new(config)?),
        "mysql" => Arc::new(mysql::MysqlDriver::new(config, mysql::Flavor::MySql)?),
        "mariadb" => Arc::new(mysql::MysqlDriver::new(config, mysql::Flavor::MariaDb)?),
        "mssql" => Arc::new(mssql::MssqlDriver::new(config)?),
        other => return Err(format!("Unknown datasource driver: '{other}'. Supported: postgresql, sqlite, mysql, mariadb, mssql")),
    })
}

/// Live tests against real database servers. Each engine is tested when its variable is set, so a
/// plain `cargo test` skips them and the `databases` workflow runs them against service containers.
#[cfg(all(test, feature = "bif-datasource"))]
pub(crate) mod live {
    use super::*;
    use crate::datasource::traits::{QueryParam};
    use crate::query::{SqlValue};

    /// The engines with a live test, which are the `driver` names too.
    pub(crate) const ENGINES: [&str; 4] = ["postgresql", "mysql", "mariadb", "mssql"];

    /// The datasource of an engine from `MATCHBOX_TEST_<ENGINE>`, set as `host,port,database,user,password`.
    pub(crate) fn config(engine: &str) -> Option<DatasourceConfig> {
        let setting = std::env::var(format!("MATCHBOX_TEST_{}", engine.to_uppercase())).ok()?;
        let [host, port, database, user, password] = setting.split(',').collect::<Vec<_>>()[..] else {
            panic!("MATCHBOX_TEST_{} must be host,port,database,user,password", engine.to_uppercase())
        };
        Some(DatasourceConfig {
            driver: engine.into(),
            host: host.into(),
            port: port.parse().expect("port"),
            database: database.into(),
            username: user.into(),
            password: password.into(),
            max_connections: 2,
            properties: Vec::new(),
        })
    }

    #[test]
    fn live_statements_parameters_and_results() {
        for engine in ENGINES {
            let Some(config) = config(engine) else { continue };
            let driver = create(&config).unwrap_or_else(|e| panic!("{engine}: {e}"));
            let (double, bytes) = match engine {
                "postgresql" => ("DOUBLE PRECISION", "BYTEA"),
                "mssql" => ("FLOAT", "VARBINARY(MAX)"),
                _ => ("DOUBLE", "LONGBLOB"),
            };
            let run = |sql: &str, params: Vec<SqlValue>| {
                driver.execute(sql, &params.into_iter().map(|value| QueryParam { value, sql_type: None }).collect::<Vec<_>>()).map_err(|e| format!("{engine}: {e}"))
            };
            run("DROP TABLE IF EXISTS mb_driver_test", vec![]).unwrap();
            run(&format!("CREATE TABLE mb_driver_test (id BIGINT PRIMARY KEY, name VARCHAR(50), score {double}, data {bytes})"), vec![]).unwrap();
            let inserted = run(
                "INSERT INTO mb_driver_test (id, name, score, data) VALUES (?, ?, ?, ?)",
                vec![SqlValue::Int(1), SqlValue::Text("one".into()), SqlValue::Float(1.5), SqlValue::Bytes(vec![0, 1, 255])],
            )
            .unwrap();
            assert_eq!(inserted.rows.len(), 1, "{engine}: one affected row");
            run("INSERT INTO mb_driver_test (id) VALUES (2)", vec![]).unwrap();
            let rows = run("SELECT id, name, score, data FROM mb_driver_test ORDER BY id", vec![]).unwrap();
            assert_eq!(rows.columns.iter().map(|c| c.name.to_lowercase()).collect::<Vec<_>>(), ["id", "name", "score", "data"], "{engine}");
            assert_eq!(rows.rows[0], vec![SqlValue::Int(1), SqlValue::Text("one".into()), SqlValue::Float(1.5), SqlValue::Bytes(vec![0, 1, 255])], "{engine}");
            assert_eq!(rows.rows[1], vec![SqlValue::Int(2), SqlValue::Null, SqlValue::Null, SqlValue::Null], "{engine}");
            let none = run("SELECT id FROM mb_driver_test WHERE id = ?", vec![SqlValue::Int(99)]).unwrap();
            assert!(none.rows.is_empty() && none.columns.len() == 1, "{engine}: an empty result keeps its columns");
            assert_eq!(run("UPDATE mb_driver_test SET name = 'x'", vec![]).unwrap().rows.len(), 2, "{engine}");
            assert!(run("SELECT * FROM no_such_table", vec![]).is_err(), "{engine}");
            run("DROP TABLE mb_driver_test", vec![]).unwrap();
        }
    }

    /// `bx:dbInfo` against each live server: a table with a primary key, a table that references it, and an index.
    #[test]
    fn live_database_info() {
        use crate::datasource::traits::{InfoKind, InfoRequest};
        for engine in ENGINES {
            let Some(config) = config(engine) else { continue };
            let driver = create(&config).unwrap_or_else(|e| panic!("{engine}: {e}"));
            let run = |sql: &str| driver.execute(sql, &[]).unwrap_or_else(|e| panic!("{engine}: {sql}: {e}"));
            run("DROP TABLE IF EXISTS mb_info_child");
            run("DROP TABLE IF EXISTS mb_info_parent");
            run("CREATE TABLE mb_info_parent (id INT PRIMARY KEY, name VARCHAR(50) NOT NULL)");
            run("CREATE TABLE mb_info_child (id INT PRIMARY KEY, pid INT NOT NULL, CONSTRAINT mb_info_fk FOREIGN KEY (pid) REFERENCES mb_info_parent (id))");
            run("CREATE INDEX mb_info_idx ON mb_info_child (pid)");
            let ask = |kind: InfoKind, table: Option<&str>, pattern: Option<&str>| {
                driver.database_info(&InfoRequest { kind, table: table.map(str::to_string), pattern: pattern.map(str::to_string), filter: None, dbname: None })
            };
            // The values of a column, by name, lower case.
            let values = |found: &crate::query::QueryResult, column: &str| -> Vec<String> {
                let index = found.columns.iter().position(|c| c.name.eq_ignore_ascii_case(column)).unwrap_or_else(|| panic!("{engine}: no column {column}"));
                found.rows.iter().map(|row| match &row[index] { SqlValue::Text(t) => t.to_lowercase(), other => format!("{other:?}").to_lowercase() }).collect()
            };
            let tables = ask(InfoKind::Tables, None, Some("mb_info_%")).unwrap_or_else(|e| panic!("{engine}: tables: {e}"));
            assert_eq!(values(&tables, "TABLE_NAME"), ["mb_info_child", "mb_info_parent"], "{engine}: tables");
            let columns = ask(InfoKind::Columns, Some("mb_info_child"), None).unwrap_or_else(|e| panic!("{engine}: columns: {e}"));
            assert_eq!(values(&columns, "COLUMN_NAME"), ["id", "pid"], "{engine}: columns");
            assert_eq!(values(&columns, "IS_PRIMARYKEY"), ["bool(true)", "bool(false)"], "{engine}: primary key");
            assert_eq!(values(&columns, "REFERENCED_PRIMARYKEY_TABLE"), ["n/a", "mb_info_parent"], "{engine}: referenced table");
            let keys = ask(InfoKind::ForeignKeys, Some("mb_info_parent"), None).unwrap_or_else(|e| panic!("{engine}: foreignkeys: {e}"));
            assert_eq!(values(&keys, "FKTABLE_NAME"), ["mb_info_child"], "{engine}: foreign keys");
            assert_eq!(values(&keys, "FKCOLUMN_NAME"), ["pid"], "{engine}: foreign key column");
            let indexes = ask(InfoKind::Index, Some("mb_info_child"), None).unwrap_or_else(|e| panic!("{engine}: index: {e}"));
            assert!(values(&indexes, "INDEX_NAME").iter().any(|name| name == "mb_info_idx"), "{engine}: index {:?}", values(&indexes, "INDEX_NAME"));
            let version = ask(InfoKind::Version, None, None).unwrap_or_else(|e| panic!("{engine}: version: {e}"));
            assert_eq!(version.rows.len(), 1, "{engine}: version");
            assert!(!ask(InfoKind::DbNames, None, None).unwrap_or_else(|e| panic!("{engine}: dbnames: {e}")).rows.is_empty(), "{engine}: dbnames");
            assert!(ask(InfoKind::Procedures, None, None).is_ok(), "{engine}: procedures");
            assert!(ask(InfoKind::Columns, Some("mb_info_nope"), None).is_err(), "{engine}: a missing table is an error");
            run("DROP TABLE mb_info_child");
            run("DROP TABLE mb_info_parent");
        }
    }

    /// The `username` and `password` options of `queryExecute()` connect as another user. Against each live
    /// server this creates a user, runs a statement as that user through
    /// [`registry::get_with_credentials`](crate::datasource::registry::get_with_credentials), and checks that
    /// wrong credentials fail.
    #[test]
    fn live_statements_as_another_user() {
        use crate::datasource::registry;
        let user = "mb_cred";
        for engine in ENGINES {
            let Some(config) = config(engine) else { continue };
            let admin = create(&config).unwrap_or_else(|e| panic!("{engine}: {e}"));
            // The new user's password is the datasource's own with a suffix, which also meets SQL Server's complexity rules.
            let password = format!("{}_cred", config.password);
            let password = password.as_str();
            let name = format!("mb_live_credentials_{engine}");
            registry::register(&name, admin.clone(), config.clone());
            let setup: Vec<String> = match engine {
                "postgresql" => vec![format!("DROP ROLE IF EXISTS {user}"), format!("CREATE ROLE {user} LOGIN PASSWORD '{password}'")],
                "mssql" => vec![
                    format!("IF NOT EXISTS (SELECT 1 FROM sys.server_principals WHERE name = '{user}') CREATE LOGIN {user} WITH PASSWORD = '{password}', CHECK_POLICY = OFF"),
                    format!("IF NOT EXISTS (SELECT 1 FROM sys.database_principals WHERE name = '{user}') CREATE USER {user} FOR LOGIN {user}"),
                ],
                _ => vec![
                    format!("DROP USER IF EXISTS '{user}'@'%'"),
                    format!("CREATE USER '{user}'@'%' IDENTIFIED BY '{password}'"),
                    format!("GRANT ALL ON {}.* TO '{user}'@'%'", config.database),
                ],
            };
            for sql in setup {
                admin.execute(&sql, &[]).unwrap_or_else(|e| panic!("{engine}: {sql}: {e}"));
            }
            let whoami = match engine {
                "postgresql" => "SELECT current_user",
                "mssql" => "SELECT SUSER_SNAME()",
                _ => "SELECT CURRENT_USER()",
            };
            let driver = registry::get_with_credentials(&name, user, password)
                .unwrap_or_else(|e| panic!("{engine}: {e}"))
                .unwrap_or_else(|| panic!("{engine}: datasource missing"));
            let result = driver.execute(whoami, &[]).unwrap_or_else(|e| panic!("{engine}: {e}"));
            let text = match &result.rows[0][0] {
                SqlValue::Text(text) => text.clone(),
                other => panic!("{engine}: {other:?}"),
            };
            assert!(text.contains(user), "{engine}: connected as {text}");
            let own = admin.execute(whoami, &[]).unwrap();
            assert_ne!(own.rows[0][0], result.rows[0][0], "{engine}: the datasource's own user differs");
            assert!(registry::get_with_credentials(&name, user, "wrong-password").is_err(), "{engine}: wrong password is refused");
            registry::unregister(&name);
        }
    }
}
