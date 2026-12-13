# JDBCStore and the database modules

Status: H1 and H2 built and pushed, H3 and H4 in review. Hybrid approach agreed. Part of the cache parity work (`docs/design/cache-parity.md`, task C6).
Goal: `objectStore: "JDBCStore"` works in MatchBox like in BoxLang, and MySQL, MariaDB, SQL Server, PostgreSQL and SQLite work natively with the settings of their Ortus modules.

## Decisions

1. **Scope.** SQLite, PostgreSQL, MySQL, MariaDB, SQL Server and Oracle. Derby and HyperSQL are Java-only databases, so `bx-derby` and `bx-hypersql` are skipped and not touched.
2. **Built-in drivers, no plugin.** SQLite and PostgreSQL already live in `matchbox_vm`. MySQL, MariaDB (one `mysql` crate serves both) and SQL Server (`tiberius`) join them behind Cargo features, `bif-mysql` and `bif-mssql`, on by default in release builds. `queryExecute` and `JDBCStore` work with no module installed.
3. **Oracle is a module only if asked for.** It needs the Oracle client libraries at run time, so it does not ship built in. The plugin SDK `matchbox.datasource.v1` capability is off the critical path and is not built now.
4. **Native only.** No database driver in WebAssembly or on ESP32. `JDBCStore` there fails with a message that names the platform, like `FileSystemStore`.

## What exists

- `matchbox_vm::datasource`: `DbDriver { name(), execute( sql, params ) -> QueryResult }`, a process-wide registry of drivers by datasource name, and built-in SQLite and PostgreSQL drivers.
- Datasources are read from `matchbox.toml` (`[datasources.name] driver = "..."`) by `register_datasources_from_config`. An unknown driver name is skipped with a warning.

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

## H1: `JDBCStore` (done)

`cache/jdbc_store.rs`, an `ObjectStore` over an `Arc<dyn DbDriver>` taken from the datasource registry. Properties as BoxLang: `datasource`, `table` (default `boxlang_cache`), `autoCreate` (default true). It holds copies, like `FileSystemStore`, so values go through `Persist` and are stored as bytes. The columns are BoxLang's: `objectKey` (lower case, primary key), `objectValue` (bytes: the entry's spelling, cache name, value and metadata), `hits`, `created`, `lastAccessed`, `timeout`, `lastAccessTimeout` (times in epoch milliseconds, so one integer type serves every engine). `get` writes nothing back, because BoxLang's cache reads through `getQuiet` and counts on its copy (`hits` stays 0). A write is an `UPDATE`, then an `INSERT` when no row changed, so no engine needs an upsert dialect; the provider serializes writers in one process. Eviction picks victims with `StoreSettings::victims` over the entries and deletes them by key, so no engine needs its own `LIMIT` syntax. `Dialect` only picks the bytes column type: `BLOB`, `BYTEA`, `LONGBLOB`, `VARBINARY(MAX)`. A table name must be a plain identifier.

Oracle case 26 runs on both engines against their own SQLite file (`tests/cache_oracle/config`). BoxLang's `JDBCStore` is wrong on SQLite in three ways that the case leaves out: it does not create its table (`ensureTable`'s probe does not fail the way it expects), `hits` come from the serialized object and not the column, and eviction uses `FETCH FIRST`. Those are BoxLang bugs to file; MatchBox does them right.

## H2: built-in MySQL, MariaDB and SQL Server drivers (done)

Files: `datasource/drivers/mysql.rs` (names `mysql` and `mariadb`) and `datasource/drivers/mssql.rs`. Both implement `DbDriver`, and `datasource::drivers::create` picks a driver for `datasourceRegister`, `matchbox.toml` and `this.datasources` (one place, not three), and map to `QueryColumnType` like the PostgreSQL driver. The error for an unknown driver lists all names.

Settings and defaults mirror the Java module classes:

| | MySQL | MariaDB | SQL Server |
| --- | --- | --- | --- |
| `driver` | `mysql` | `mariadb` | `mssql` |
| port | 3306 | 3306 | 1433 |
| required | `database` | `database` | `database` |
| extras | tuning defaults mapped to client options (statement cache 250, batch rewrite) | same | `instanceName`, `trustServerCertificate` default true |
| unsupported | `protocol=loadbalance` or `replication` fails with a clear message | `failover`, `loadbalance`, `replication`, `sequential` the same | none |

Messages match the modules (`The database property is required for the MySQL JDBC Driver`). SQL Server `@name=?` procedure parameters and generated keys as a result set are checked against the module and added if the protocol allows. Blocking clients only: `tiberius` is async, so the driver owns a small current-thread runtime per pool and blocks on it. The `mysql` crate is synchronous. PostgreSQL, MySQL and MariaDB are tested live here, and all four servers (with SQL Server) by the `databases` GitHub workflow (`MATCHBOX_TEST_<ENGINE>`). Datasource settings the driver does not know are kept as `DatasourceConfig::properties`.

## H3: module pull requests

One per repository: `bx-mysql`, `bx-mariadb`, `bx-postgresql`, `bx-sqlite`, `bx-mssql`, `bx-oracle`. Each gets a readme section that says MatchBox runs the module natively with the same settings, and the settings table aligned with the built-in driver. `bx-oracle` says Oracle is not built in and why. Bug fixes in the same pull requests:

- `bx-postgresql` sets `DEFAULT_PORT = "5430"`; PostgreSQL's default port is 5432.
- `bx-mariadb` has a stale comment about Derby copied from another driver.

`bx-derby` and `bx-hypersql` are skipped. Each pull request follows that repository's Jira and changelog convention.

## H4: docs and skills

Caching page (JDBCStore), a datasource page with the driver table, `differences-from-boxlang.md`, release notes, `CHANGELOG.md`, and the `cache-oracle` and add-bif style skills where they mention datasources.

## Order

1. H1 `JDBCStore` on SQLite and PostgreSQL dialects, oracle case, tests.
2. H2 MySQL and MariaDB driver, then SQL Server driver, each with its dialect added to `JDBCStore`.
3. H3 module pull requests.
4. H4 docs, then the pull request for `bxrig`.

## Open questions

- SQL Server needs a live test (CI service container) before it is trusted. `rustls` is used for TLS, with `trustServerCertificate` on by default as in the module.
- Eviction loads every entry. A table with many rows would need the `ORDER BY ... LIMIT` form per dialect.
