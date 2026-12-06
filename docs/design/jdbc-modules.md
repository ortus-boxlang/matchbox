# JDBCStore and the database modules

Status: design, no code. Part of the cache parity work (`docs/design/cache-parity.md`, task C6).
Goal: `objectStore: "JDBCStore"` works in MatchBox like in BoxLang, and every Ortus database module has a MatchBox backend.

## Decisions

1. **Scope.** SQLite, PostgreSQL, MySQL, MariaDB, SQL Server and Oracle. Derby and HyperSQL are Java-only databases, so `bx-derby` and `bx-hypersql` are skipped and not touched.
2. **SQLite and PostgreSQL stay built into `matchbox_vm`.** `queryExecute` keeps working with no module. Their modules (`bx-sqlite`, `bx-postgresql`) get a MatchBox backend that registers the same drivers under the same names, so one install story holds for every database.
3. **Oracle needs the Oracle client libraries at run time.** The backend says so in its error when they are missing, and the module docs list it.
4. **Native only.** No database driver in WebAssembly or on ESP32. `JDBCStore` there fails with a message that names the platform, like `FileSystemStore`.

## What exists

- `matchbox_vm::datasource`: `DbDriver { name(), execute( sql, params ) -> QueryResult }`, a process-wide registry of drivers by datasource name, and built-in SQLite and PostgreSQL drivers.
- Datasources are read from `matchbox.toml` (`[datasources.name] driver = "..."`) by `register_datasources_from_config`. An unknown driver name is skipped with a warning.
- Dual modules (`bx-toml`, `bx-yaml`, `bx-image`) ship a native plugin under `native/`. The plugin SDK has no way to register a database driver.

## J1: a datasource capability in the plugin SDK

New additive capability `matchbox.datasource.v1` (ABI major stays 1). The plugin hands the host a driver table; the host calls it, which is the other direction from the other capabilities, so values cross as text and bytes only, never as BoxLang values.

```rust
/// What a plugin registers for one database engine.
pub struct DriverV1 {
    /// Opens a connection pool from the datasource settings (JSON). Writes an opaque handle.
    pub open: unsafe extern "C" fn( config: Text, handle: *mut *mut c_void, error: *mut Owned ) -> i32,
    /// Runs one statement. `params` is a JSON array, the result a JSON document, both described below.
    pub execute: unsafe extern "C" fn( handle: *mut c_void, sql: Text, params: Text, result: *mut Owned, error: *mut Owned ) -> i32,
    /// Closes the pool.
    pub close: unsafe extern "C" fn( handle: *mut c_void ),
    /// Frees an `Owned` buffer the plugin returned.
    pub free: unsafe extern "C" fn( Owned ),
}
// host side, available through the capability table
register_driver( context, name: Text, driver: *const DriverV1 ) -> i32
```

Safe Rust API in `matchbox-plugin-sdk` so a module writes no `unsafe`:

```rust
pub trait Driver: Send + Sync + Sized {
    fn open( config: &DatasourceSettings ) -> Result<Self, String>;
    fn execute( &self, sql: &str, params: &[Param] ) -> Result<QueryResult, String>;
}
// in the plugin's init function
datasource::register::<MySqlDriver>( &api, "mysql" )?;
```

Wire format, text only so it never depends on a layout:

- Settings: `{ "driver", "host", "port", "database", "username", "password", "maxConnections", "properties": { ... } }`.
- Params: `[ null, true, 7, 1.5, "text", { "bytes": "<base64>" } ]`.
- Result: `{ "columns": [ { "name", "type" } ], "rows": [ [ ... ] ], "affected": 0 }`, bytes as `{ "bytes": "<base64>" }`.

Host side: `ModuleDriver` implements `DbDriver` by calling the table, so `queryExecute`, `JDBCStore` and everything else see one trait. A driver must be `Send + Sync` because the shared server cache calls it from any thread.

Selecting a driver: `register_datasources_from_config` looks up a registered driver factory by the `driver` name when the name is not built in. Plugins are loaded before datasources are registered.

## J2: `JDBCStore`

`cache/jdbc_store.rs`, an `ObjectStore` over an `Arc<dyn DbDriver>`. Properties as BoxLang: `datasource`, `table` (default `boxlang_cache`), `autoCreate` (default true). It holds copies, like `FileSystemStore`, so values go through `Persist` and are stored as bytes.

A `Dialect` enum carries what differs per engine:

| Need | SQLite | PostgreSQL | MySQL, MariaDB | SQL Server | Oracle |
| --- | --- | --- | --- | --- | --- |
| create table if missing | `IF NOT EXISTS` | `IF NOT EXISTS` | `IF NOT EXISTS` | `IF OBJECT_ID` check | catch `ORA-00955` |
| upsert | `ON CONFLICT DO UPDATE` | `ON CONFLICT DO UPDATE` | `ON DUPLICATE KEY UPDATE` | `MERGE` | `MERGE` |
| bytes column | `BLOB` | `BYTEA` | `LONGBLOB` | `VARBINARY(MAX)` | `BLOB` |
| evict `n` rows in policy order | `DELETE ... IN (SELECT ... ORDER BY ... LIMIT n)` | same | derived table (MySQL cannot select from the target) | `DELETE TOP (n)` through a CTE | `FETCH FIRST n ROWS ONLY` |

Keys are stored lower case in a unique column (`objectKey`), the entry's own spelling next to it. Counters are written back on `get`, like `FileSystemStore` after BL-2848.

Tested against SQLite in the oracle (a `JDBCStore` case that runs on both engines, each with its own database). The other dialects get unit tests of the SQL text, and live tests where a database is available (CI of each module).

## J3: the module backends

One pull request per repository, each adding `native/` to the module the way `bx-toml` does: `bx-sqlite`, `bx-postgresql` (register the built-in drivers), `bx-mysql` and `bx-mariadb` (one MySQL protocol crate, two names), `bx-mssql` (`tiberius`), `bx-oracle` (`oracle`).

## Order

1. J1 (SDK capability and `ModuleDriver`), with a test plugin that wraps SQLite.
2. J2 (`JDBCStore`) on SQLite, then the other dialects.
3. J3 module PRs, `bx-sqlite` and `bx-postgresql` first, then MySQL and MariaDB, then SQL Server, then Oracle.
4. Docs: Caching (JDBCStore), the module pages, `dual-modules.md`.

## Open questions

- Does every module already have a `box.json` with `matchbox.artifacts` (the dual module pattern), or do some need the layout added? Checked per repository in J3.
- Connection pooling: the pool belongs to the plugin (`maxConnections`). The host never sees connections.
