//! The database drivers MatchBox has built in, and [`create`], which picks one from a datasource's `driver` setting.

#[cfg(feature = "bif-datasource")]
pub mod mssql;
#[cfg(feature = "bif-datasource")]
pub mod mysql;
#[cfg(feature = "bif-datasource")]
pub mod postgres;
#[cfg(feature = "bif-datasource")]
pub mod sqlite;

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
    use crate::datasource::traits::{QueryParam, SqlValue};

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
}
