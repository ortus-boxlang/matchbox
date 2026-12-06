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

## What a database module is, and what MatchBox does instead

Rust has no JDBC. JDBC is Java's driver interface, and the real work is done by the vendor's jar (`mysql-connector-j`, `ojdbc`, ...), which speaks the database's network protocol. A BoxLang database module (`bx-mysql` and the others) is small: one Java class that extends `GenericJDBCDriver` and tells the runtime four things.

| What the Java class says | MySQL | MariaDB | PostgreSQL | SQLite | SQL Server | Oracle |
| --- | --- | --- | --- | --- | --- | --- |
| Driver name | `Mysql` | `Mariadb` | `PostgreSQL` | `SQLite` | `MSSQL` | `Oracle` |
| Default port | 3306 | 3306 | 5430 (a typo, see below) | none | 1433 | 1521 |
| Required settings | `database` | `database` | `database` | `database` | `database` | `serviceName` or `SID` |
| Extra settings | `protocol` (`loadbalance`, `replication`) | `protocol` (`failover`, `loadbalance`, `replication`, `sequential`) | none | `memory:name` is shared in-memory | `instanceName` | `protocol` (`thin`, `oci`, `kprb`) |
| Tuning it adds | prepared statement cache, batch rewrite | generated keys, prepared statement cache | none | none | `trustServerCertificate=true` | none |
| Other quirks | none | none | PG objects read as text | backslashes become `/` | `@name=?` for procedure parameters, generated keys as a result set | `ROWID` read as text |

The class builds a JDBC URL from those settings (`jdbc:mysql://host:3306/db?...`) and hands it to the vendor jar. The MatchBox backend of a module does the same job with no URL and no jar:

- **The module's own settings are read the same way**, with the same defaults and the same errors (`The database property is required for the MySQL JDBC Driver`), so one `boxlang.json` or `matchbox.toml` datasource works on both runtimes.
- **The connection is made by a Rust client for the database's protocol**, behind the `DbDriver` trait: `mysql` (MySQL and MariaDB speak the same protocol), `tiberius` (SQL Server), `oracle` (Oracle, through the Oracle client libraries), and the built-in `postgres` and `rusqlite`.
- **JDBC-only settings that have no meaning without a driver jar fail with a clear message** instead of being ignored: for example MySQL `protocol=loadbalance` or Oracle `protocol=kprb`.
- **The result is the same:** a `QueryResult` with the same column types, so `queryExecute` and `JDBCStore` behave the same.

Not everything maps. Client-side load balancing and replication (`protocol` on MySQL and MariaDB) and Kerberos on Oracle are driver features, not protocol features, and the Rust clients do not have them. Those modules document the difference.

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

One pull request per repository. A dual module adds the layout `bx-toml` has: `native/Cargo.toml` and sources, `native/package.bxs` that builds or takes a prebuilt library per target, a `matchboxTargets` task in `build.gradle`, `native/` tests, the `tests.yml` workflow that pins the MatchBox revision, and a readme section.

| Module | MatchBox backend | Native code to add |
| --- | --- | --- |
| `bx-mysql` | `mysql` crate | driver, URL-free option building, tuning defaults mapped to the client's options |
| `bx-mariadb` | the same crate, name `Mariadb` | driver with MariaDB's protocol list and defaults |
| `bx-mssql` | `tiberius` | driver, `instanceName`, `trustServerCertificate`, `@name` procedure parameters |
| `bx-oracle` | `oracle` (needs the Oracle client libraries) | driver, `serviceName` or `SID`, `ROWID` as text |
| `bx-postgresql` | built in `postgres` driver | the module's settings and defaults applied, and its readme says MatchBox runs it natively |
| `bx-sqlite` | built in `rusqlite` driver | `memory:name` shared databases and path normalization applied, readme the same |

`bx-derby` and `bx-hypersql` are skipped.

Two problems seen in the modules themselves, to be fixed in the same pull requests:

- `bx-postgresql` sets `DEFAULT_PORT = "5430"`; PostgreSQL's default port is 5432.
- `bx-mariadb` has a stale comment about Derby copied from another driver.

A module backend needs the SDK capability of J1, so each module pull request pins the MatchBox revision that carries it, as `bx-toml` does with `MATCHBOX_REV`.

## Order

1. J1 (SDK capability and `ModuleDriver`), with a test plugin that wraps SQLite.
2. J2 (`JDBCStore`) on SQLite, then the other dialects.
3. J3 module PRs, `bx-sqlite` and `bx-postgresql` first, then MySQL and MariaDB, then SQL Server, then Oracle.
4. Docs: Caching (JDBCStore), the module pages, `dual-modules.md`.

## Open questions

- Does every module already have a `box.json` with `matchbox.artifacts` (the dual module pattern), or do some need the layout added? Checked per repository in J3.
- Connection pooling: the pool belongs to the plugin (`maxConnections`). The host never sees connections.
