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
