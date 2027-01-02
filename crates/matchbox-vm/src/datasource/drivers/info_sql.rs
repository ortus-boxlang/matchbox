//! `bx:dbInfo` for PostgreSQL, MySQL, MariaDB and SQL Server.
//!
//! These databases are asked in SQL, through `information_schema` and, where it falls short, their own catalogs. The
//! result has the columns of the JDBC `DatabaseMetaData` method of the same name, which is what BoxLang returns, so a
//! script reads the same names on every database. SQLite has its own module, [`super::sqlite_info`], because it has
//! no `information_schema`.

use crate::datasource::traits::{DbDriver, InfoKind, InfoRequest, QueryParam};

use crate::query::{QueryColumn, QueryColumnType, QueryResult, SqlValue};

/// The SQL dialects this module speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// PostgreSQL.
    Postgres,
    /// MySQL and MariaDB.
    MySql,
    /// Microsoft SQL Server.
    Mssql,
}

impl Dialect {
    /// The condition that keeps the tables of the connection's own database and drops the system ones. `column` is
    /// the schema column of the query.
    fn schema_filter(self, column: &str) -> String {
        match self {
            Dialect::Postgres => format!("{column} NOT IN ('pg_catalog', 'information_schema')"),
            Dialect::MySql => format!("{column} = DATABASE()"),
            Dialect::Mssql => format!("{column} NOT IN ('INFORMATION_SCHEMA', 'sys')"),
        }
    }

    /// The name of the database product, as JDBC reports it.
    fn product(self, version: &str) -> &'static str {
        match self {
            Dialect::Postgres => "PostgreSQL",
            Dialect::MySql if version.to_ascii_lowercase().contains("mariadb") => "MariaDB",
            Dialect::MySql => "MySQL",
            Dialect::Mssql => "Microsoft SQL Server",
        }
    }
}

/// A text parameter.
fn param(text: &str) -> QueryParam {
    QueryParam { value: SqlValue::Text(text.to_string()), sql_type: None }
}

/// The text of a cell, empty text for null.
fn as_text(value: &SqlValue) -> String {
    match value {
        SqlValue::Text(text) => text.clone(),
        SqlValue::Int(number) => number.to_string(),
        SqlValue::Float(number) => number.to_string(),
        SqlValue::Bool(flag) => flag.to_string(),
        SqlValue::Bytes(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        SqlValue::Null => String::new(),
    }
}

/// The text of a cell, or null.
fn opt_text(value: &SqlValue) -> SqlValue {
    if matches!(value, SqlValue::Null) { SqlValue::Null } else { SqlValue::Text(as_text(value)) }
}

/// The integer in a cell, `fallback` for null or text that is not a number.
fn as_int(value: &SqlValue, fallback: i64) -> i64 {
    match value {
        SqlValue::Int(number) => *number,
        SqlValue::Float(number) => *number as i64,
        SqlValue::Bool(flag) => i64::from(*flag),
        SqlValue::Text(text) => text.trim().parse().unwrap_or(fallback),
        _ => fallback,
    }
}

/// A result with the named columns.
fn result(columns: &[(&str, QueryColumnType)], rows: Vec<Vec<SqlValue>>) -> QueryResult {
    QueryResult {
        columns: columns.iter().map(|(name, col_type)| QueryColumn { name: (*name).to_string(), col_type: col_type.clone() }).collect(),
        rows,
        ..Default::default()
    }
}

/// The JDBC type code of a database type name (`java.sql.Types`).
///
/// # Examples
///
/// ```
/// use matchbox_vm::datasource::drivers::info_sql::jdbc_type;
/// assert_eq!(jdbc_type("integer"), 4);
/// assert_eq!(jdbc_type("character varying"), 12);
/// assert_eq!(jdbc_type("timestamp without time zone"), 93);
/// assert_eq!(jdbc_type("something odd"), 1111);
/// ```
pub fn jdbc_type(name: &str) -> i64 {
    match name.to_ascii_lowercase().as_str() {
        "integer" | "int" | "int4" | "mediumint" => 4,
        "bigint" | "int8" => -5,
        "smallint" | "int2" => 5,
        "tinyint" => -6,
        "bit" => -7,
        "boolean" | "bool" => 16,
        "numeric" => 2,
        "decimal" | "money" | "smallmoney" => 3,
        "real" | "float4" => 7,
        "float" | "double" | "double precision" | "float8" => 8,
        "char" | "character" | "bpchar" | "nchar" => 1,
        "varchar" | "character varying" | "nvarchar" | "text" | "citext" | "name" => 12,
        "longtext" | "mediumtext" | "tinytext" | "ntext" => -1,
        "date" => 91,
        "time" | "time without time zone" => 92,
        "timestamp" | "datetime" | "datetime2" | "smalldatetime" | "timestamp without time zone" | "timestamp with time zone" => 93,
        "bytea" | "binary" | "varbinary" | "image" | "blob" | "longblob" | "mediumblob" | "tinyblob" => -2,
        "json" | "jsonb" | "uuid" | "xml" => 1111,
        _ => 1111,
    }
}

/// The JDBC code of a foreign key action.
fn rule(text: &str) -> i64 {
    match text.to_ascii_uppercase().as_str() {
        "CASCADE" => 0,
        "RESTRICT" => 1,
        "SET NULL" => 2,
        "SET DEFAULT" => 4,
        _ => 3,
    }
}

/// Splits a `schema.table` pattern into its schema and table parts.
fn split_pattern(pattern: &str) -> (Option<&str>, &str) {
    match pattern.split_once('.') {
        Some((schema, table)) => (Some(schema), table),
        None => (None, pattern),
    }
}

/// Runs a `bx:dbInfo` request on `driver`.
///
/// # Errors
///
/// Fails with the database's message when a query fails, and with BoxLang's wording when the table does not exist.
pub fn run(driver: &dyn DbDriver, dialect: Dialect, request: &InfoRequest) -> Result<QueryResult, String> {
    match request.kind {
        InfoKind::Version => version(driver, dialect),
        InfoKind::DbNames => db_names(driver, dialect),
        InfoKind::Tables => tables(driver, dialect, request),
        InfoKind::Columns => columns(driver, dialect, request),
        InfoKind::ForeignKeys => foreign_keys(driver, dialect, request),
        InfoKind::Index => indexes(driver, dialect, request),
        InfoKind::Procedures => procedures(driver, dialect, request),
    }
}

/// `type="version"`.
fn version(driver: &dyn DbDriver, dialect: Dialect) -> Result<QueryResult, String> {
    let sql = match dialect {
        Dialect::Postgres => "SHOW server_version",
        Dialect::MySql => "SELECT VERSION()",
        Dialect::Mssql => "SELECT CAST(SERVERPROPERTY('ProductVersion') AS VARCHAR(64))",
    };
    let found = driver.execute(sql, &[])?;
    let version = found.rows.first().and_then(|row| row.first()).map(as_text).unwrap_or_default();
    Ok(result(
        &[
            ("DATABASE_PRODUCTNAME", QueryColumnType::Varchar),
            ("DATABASE_VERSION", QueryColumnType::Varchar),
            ("DRIVER_NAME", QueryColumnType::Varchar),
            ("DRIVER_VERSION", QueryColumnType::Varchar),
            ("JDBC_MAJOR_VERSION", QueryColumnType::Integer),
            ("JDBC_MINOR_VERSION", QueryColumnType::Integer),
        ],
        vec![vec![
            SqlValue::Text(dialect.product(&version).to_string()),
            SqlValue::Text(version),
            SqlValue::Text(driver.name().to_string()),
            SqlValue::Text(env!("CARGO_PKG_VERSION").to_string()),
            SqlValue::Int(4),
            SqlValue::Int(2),
        ]],
    ))
}

/// `type="dbnames"`: the databases (`CATALOG`) and, where the database has them, the schemas (`SCHEMA`).
fn db_names(driver: &dyn DbDriver, dialect: Dialect) -> Result<QueryResult, String> {
    let mut rows = Vec::new();
    let catalogs = match dialect {
        Dialect::Postgres => "SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY datname",
        Dialect::MySql => "SELECT schema_name FROM information_schema.schemata ORDER BY schema_name",
        Dialect::Mssql => "SELECT name FROM sys.databases ORDER BY name",
    };
    for row in driver.execute(catalogs, &[])?.rows {
        rows.push(vec![SqlValue::Text(as_text(&row[0])), SqlValue::Text("CATALOG".to_string())]);
    }
    let schemas = match dialect {
        Dialect::Postgres => Some("SELECT schema_name FROM information_schema.schemata ORDER BY schema_name"),
        Dialect::Mssql => Some("SELECT name FROM sys.schemas ORDER BY name"),
        Dialect::MySql => None,
    };
    if let Some(schemas) = schemas {
        for row in driver.execute(schemas, &[])?.rows {
            rows.push(vec![SqlValue::Text(as_text(&row[0])), SqlValue::Text("SCHEMA".to_string())]);
        }
    }
    Ok(result(&[("DBNAME", QueryColumnType::Varchar), ("type", QueryColumnType::Varchar)], rows))
}

/// The catalog and schema columns of a row: MySQL has no schemas, so its schema is the catalog.
fn catalog_and_schema(dialect: Dialect, catalog: &SqlValue, schema: &SqlValue) -> [SqlValue; 2] {
    if dialect == Dialect::MySql { [opt_text(schema), SqlValue::Null] } else { [opt_text(catalog), opt_text(schema)] }
}

/// `type="tables"`.
fn tables(driver: &dyn DbDriver, dialect: Dialect, request: &InfoRequest) -> Result<QueryResult, String> {
    let pattern = request.pattern.as_deref().unwrap_or("%");
    let (schema, name) = split_pattern(pattern);
    let mut sql = format!(
        "SELECT table_catalog, table_schema, table_name, table_type FROM information_schema.tables WHERE {} AND table_name LIKE ?",
        dialect.schema_filter("table_schema")
    );
    let mut params = vec![param(name)];
    if let Some(schema) = schema {
        sql.push_str(" AND table_schema = ?");
        params.push(param(schema));
    }
    sql.push_str(" ORDER BY table_type, table_name");
    let mut rows = Vec::new();
    for row in driver.execute(&sql, &params)?.rows {
        let table_type = match as_text(&row[3]).as_str() {
            "BASE TABLE" => "TABLE",
            "VIEW" => "VIEW",
            "SYSTEM VIEW" => "SYSTEM TABLE",
            other if other.contains("TEMPORARY") => "GLOBAL TEMPORARY",
            other => other,
        }
        .to_string();
        if request.filter.as_deref().is_some_and(|filter| filter != table_type) {
            continue;
        }
        let [catalog, schema] = catalog_and_schema(dialect, &row[0], &row[1]);
        rows.push(vec![
            catalog,
            schema,
            SqlValue::Text(as_text(&row[2])),
            SqlValue::Text(table_type),
            SqlValue::Null,
            SqlValue::Null,
            SqlValue::Null,
            SqlValue::Null,
            SqlValue::Null,
            SqlValue::Null,
        ]);
    }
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

/// The foreign keys of `rows` as `(schema, table, column) -> (referenced table, referenced column)`, from the key query.
type KeyMap = Vec<((String, String, String), (String, String))>;

/// The SQL of the foreign key listing. Each row has the foreign key's schema, table, column and position, the referenced
/// schema, table and column, and the constraint name, update rule and delete rule, under the names `fk_schema`,
/// `fk_table`, `fk_column`, `position`, `ref_schema`, `ref_table`, `ref_column`, `name`, `update_rule` and `delete_rule`.
/// `extra` is a condition on those names.
fn foreign_key_sql(dialect: Dialect, extra: &str) -> String {
    let inner = match dialect {
        // SQL Server's `information_schema` cannot say which column a key column points at, its catalog can.
        Dialect::Mssql => "SELECT SCHEMA_NAME(ft.schema_id) AS fk_schema, ft.name AS fk_table, fc.name AS fk_column, fkc.constraint_column_id AS position, \
             SCHEMA_NAME(rt.schema_id) AS ref_schema, rt.name AS ref_table, rc.name AS ref_column, fk.name AS name, \
             REPLACE(fk.update_referential_action_desc, '_', ' ') AS update_rule, REPLACE(fk.delete_referential_action_desc, '_', ' ') AS delete_rule \
             FROM sys.foreign_keys fk JOIN sys.foreign_key_columns fkc ON fkc.constraint_object_id = fk.object_id \
             JOIN sys.tables ft ON ft.object_id = fk.parent_object_id \
             JOIN sys.columns fc ON fc.object_id = fkc.parent_object_id AND fc.column_id = fkc.parent_column_id \
             JOIN sys.tables rt ON rt.object_id = fk.referenced_object_id \
             JOIN sys.columns rc ON rc.object_id = fkc.referenced_object_id AND rc.column_id = fkc.referenced_column_id"
            .to_string(),
        _ => {
            // MySQL names constraints per table, so the tables have to take part in the joins.
            let by_table = if dialect == Dialect::MySql { " AND kcu.table_name = rc.table_name AND rcu.table_name = rc.referenced_table_name" } else { "" };
            format!(
                "SELECT kcu.table_schema AS fk_schema, kcu.table_name AS fk_table, kcu.column_name AS fk_column, kcu.ordinal_position AS position, \
                 rcu.table_schema AS ref_schema, rcu.table_name AS ref_table, rcu.column_name AS ref_column, rc.constraint_name AS name, \
                 rc.update_rule AS update_rule, rc.delete_rule AS delete_rule \
                 FROM information_schema.referential_constraints rc \
                 JOIN information_schema.key_column_usage kcu ON kcu.constraint_schema = rc.constraint_schema AND kcu.constraint_name = rc.constraint_name \
                 JOIN information_schema.key_column_usage rcu ON rcu.constraint_schema = rc.unique_constraint_schema \
                   AND rcu.constraint_name = rc.unique_constraint_name AND rcu.ordinal_position = kcu.position_in_unique_constraint{by_table}"
            )
        }
    };
    format!("SELECT fk_schema, fk_table, fk_column, position, ref_schema, ref_table, ref_column, name, update_rule, delete_rule FROM ({inner}) fkq WHERE {extra} ORDER BY fk_schema, fk_table, name, position")
}

/// `type="columns"`.
fn columns(driver: &dyn DbDriver, dialect: Dialect, request: &InfoRequest) -> Result<QueryResult, String> {
    let table = request.table.as_deref().unwrap_or("%");
    let (schema, name) = split_pattern(table);
    let mut sql = format!(
        "SELECT table_catalog, table_schema, table_name, column_name, data_type, character_maximum_length, numeric_precision, numeric_scale, \
         is_nullable, column_default, ordinal_position FROM information_schema.columns WHERE {} AND table_name LIKE ?",
        dialect.schema_filter("table_schema")
    );
    let mut params = vec![param(name)];
    if let Some(schema) = schema {
        sql.push_str(" AND table_schema = ?");
        params.push(param(schema));
    }
    sql.push_str(" ORDER BY table_schema, table_name, ordinal_position");
    let found = driver.execute(&sql, &params)?.rows;
    if found.is_empty() {
        return Err(missing_table(table));
    }
    let primary = driver.execute(
        &format!(
            "SELECT kcu.table_schema, kcu.table_name, kcu.column_name FROM information_schema.table_constraints tc \
             JOIN information_schema.key_column_usage kcu ON kcu.constraint_schema = tc.constraint_schema AND kcu.constraint_name = tc.constraint_name \
               AND kcu.table_name = tc.table_name \
             WHERE tc.constraint_type = 'PRIMARY KEY' AND {}",
            dialect.schema_filter("kcu.table_schema")
        ),
        &[],
    )?;
    let keys = driver.execute(&foreign_key_sql(dialect, &dialect.schema_filter("fk_schema")), &[])?;
    let primary: Vec<(String, String, String)> = primary.rows.iter().map(|r| (as_text(&r[0]), as_text(&r[1]), as_text(&r[2]))).collect();
    let keys: KeyMap = keys
        .rows
        .iter()
        .map(|r| ((as_text(&r[0]), as_text(&r[1]), as_text(&r[2])), (as_text(&r[5]), as_text(&r[6]))))
        .collect();
    let mut rows = Vec::new();
    for row in found {
        let (schema_name, table_name, column) = (as_text(&row[1]), as_text(&row[2]), as_text(&row[3]));
        let type_name = as_text(&row[4]);
        let length = as_int(&row[5], 0);
        let precision = as_int(&row[6], 0);
        let size = if length > 0 { length } else { precision };
        let nullable = as_text(&row[8]).eq_ignore_ascii_case("YES");
        let is_primary = primary.iter().any(|(s, t, c)| *s == schema_name && *t == table_name && *c == column);
        let foreign = keys.iter().find(|(from, _)| from.0 == schema_name && from.1 == table_name && from.2 == column);
        let [catalog, schema_value] = catalog_and_schema(dialect, &row[0], &row[1]);
        rows.push(vec![
            catalog,
            schema_value,
            SqlValue::Text(table_name),
            SqlValue::Text(column),
            SqlValue::Int(jdbc_type(&type_name)),
            SqlValue::Text(type_name),
            SqlValue::Int(size),
            SqlValue::Null,
            SqlValue::Int(as_int(&row[7], 0)),
            SqlValue::Int(10),
            SqlValue::Int(i64::from(nullable)),
            SqlValue::Null,
            opt_text(&row[9]),
            SqlValue::Int(0),
            SqlValue::Int(0),
            SqlValue::Int(length),
            SqlValue::Int(as_int(&row[10], 0)),
            SqlValue::Text(if nullable { "YES" } else { "NO" }.to_string()),
            SqlValue::Null,
            SqlValue::Null,
            SqlValue::Null,
            SqlValue::Null,
            SqlValue::Text("NO".to_string()),
            SqlValue::Text("NO".to_string()),
            SqlValue::Bool(is_primary),
            SqlValue::Bool(foreign.is_some()),
            SqlValue::Text(foreign.map_or("N/A".to_string(), |(_, to)| to.1.clone())),
            SqlValue::Text(foreign.map_or("N/A".to_string(), |(_, to)| to.0.clone())),
        ]);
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

/// `type="foreignkeys"`: the keys of other tables that point at the table, as JDBC's exported keys.
fn foreign_keys(driver: &dyn DbDriver, dialect: Dialect, request: &InfoRequest) -> Result<QueryResult, String> {
    let table = request.table.as_deref().unwrap_or_default();
    let (schema, name) = split_pattern(table);
    let mut extra = format!("ref_table = ? AND {}", dialect.schema_filter("ref_schema"));
    let mut params = vec![param(name)];
    if let Some(schema) = schema {
        extra.push_str(" AND ref_schema = ?");
        params.push(param(schema));
    }
    let found = driver.execute(&foreign_key_sql(dialect, &extra), &params).map_err(|_| "Unable to read foreignkeys metadata".to_string())?;
    let mut rows = Vec::new();
    for row in found.rows {
        let [pk_catalog, pk_schema] = catalog_and_schema(dialect, &SqlValue::Null, &row[4]);
        let [fk_catalog, fk_schema] = catalog_and_schema(dialect, &SqlValue::Null, &row[0]);
        rows.push(vec![
            pk_catalog,
            pk_schema,
            SqlValue::Text(as_text(&row[5])),
            SqlValue::Text(as_text(&row[6])),
            fk_catalog,
            fk_schema,
            SqlValue::Text(as_text(&row[1])),
            SqlValue::Text(as_text(&row[2])),
            SqlValue::Int(as_int(&row[3], 1)),
            SqlValue::Int(rule(&as_text(&row[8]))),
            SqlValue::Int(rule(&as_text(&row[9]))),
            SqlValue::Text(as_text(&row[7])),
            SqlValue::Null,
            SqlValue::Int(7),
        ]);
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

/// `type="index"`: one row for each column of each index of the table.
fn indexes(driver: &dyn DbDriver, dialect: Dialect, request: &InfoRequest) -> Result<QueryResult, String> {
    let table = request.table.as_deref().unwrap_or_default();
    let (_, name) = split_pattern(table);
    // Each query returns: schema, table, non-unique (0 or 1), index name, position, column.
    let sql = match dialect {
        Dialect::MySql => "SELECT table_schema, table_name, non_unique, index_name, seq_in_index, column_name FROM information_schema.statistics \
                           WHERE table_schema = DATABASE() AND table_name = ? ORDER BY non_unique, index_name, seq_in_index"
            .to_string(),
        Dialect::Postgres => "SELECT n.nspname, t.relname, CASE WHEN ix.indisunique THEN 0 ELSE 1 END, i.relname, k.ord, a.attname \
                              FROM pg_index ix JOIN pg_class t ON t.oid = ix.indrelid JOIN pg_class i ON i.oid = ix.indexrelid \
                              JOIN pg_namespace n ON n.oid = t.relnamespace \
                              JOIN LATERAL unnest(ix.indkey) WITH ORDINALITY AS k(attnum, ord) ON true \
                              JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.attnum \
                              WHERE t.relname = ? AND n.nspname NOT IN ('pg_catalog', 'information_schema') \
                              ORDER BY 3, 4, 5"
            .to_string(),
        Dialect::Mssql => "SELECT SCHEMA_NAME(t.schema_id), t.name, CASE WHEN i.is_unique = 1 THEN 0 ELSE 1 END, i.name, ic.key_ordinal, c.name \
                           FROM sys.indexes i JOIN sys.tables t ON t.object_id = i.object_id \
                           JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                           JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
                           WHERE t.name = ? AND i.name IS NOT NULL AND ic.key_ordinal > 0 ORDER BY 3, 4, 5"
            .to_string(),
    };
    let found = driver.execute(&sql, &[param(name)])?.rows;
    if found.is_empty() {
        let exists = driver
            .execute(
                &format!("SELECT table_name FROM information_schema.tables WHERE table_name = ? AND {}", dialect.schema_filter("table_schema")),
                &[param(name)],
            )?
            .rows;
        if exists.is_empty() {
            return Err(missing_table(table));
        }
    }
    let rows = found
        .into_iter()
        .map(|row| {
            let [catalog, schema] = catalog_and_schema(dialect, &SqlValue::Null, &row[0]);
            vec![
                catalog,
                schema,
                SqlValue::Text(as_text(&row[1])),
                SqlValue::Int(as_int(&row[2], 1)),
                SqlValue::Null,
                SqlValue::Text(as_text(&row[3])),
                SqlValue::Text("Other Index".to_string()),
                SqlValue::Int(as_int(&row[4], 1)),
                SqlValue::Text(as_text(&row[5])),
                SqlValue::Null,
                SqlValue::Int(0),
                SqlValue::Int(0),
                SqlValue::Null,
            ]
        })
        .collect();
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

/// `type="procedures"`.
fn procedures(driver: &dyn DbDriver, dialect: Dialect, request: &InfoRequest) -> Result<QueryResult, String> {
    let pattern = request.pattern.as_deref().unwrap_or("%");
    let (schema, name) = split_pattern(pattern);
    let mut sql = format!(
        "SELECT routine_catalog, routine_schema, routine_name FROM information_schema.routines WHERE routine_type = 'PROCEDURE' AND {} AND routine_name LIKE ?",
        dialect.schema_filter("routine_schema")
    );
    let mut params = vec![param(name)];
    if let Some(schema) = schema {
        sql.push_str(" AND routine_schema = ?");
        params.push(param(schema));
    }
    sql.push_str(" ORDER BY routine_schema, routine_name");
    let rows = driver
        .execute(&sql, &params)?
        .rows
        .into_iter()
        .map(|row| {
            let [catalog, schema] = catalog_and_schema(dialect, &row[0], &row[1]);
            vec![catalog, schema, SqlValue::Text(as_text(&row[2])), SqlValue::Null, SqlValue::Null, SqlValue::Null, SqlValue::Null, SqlValue::Int(0)]
        })
        .collect();
    Ok(result(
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
        rows,
    ))
}
