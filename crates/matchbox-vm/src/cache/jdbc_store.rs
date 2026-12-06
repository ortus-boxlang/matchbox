//! `JDBCStore`: one table row per entry in a datasource, BoxLang's store for caches shared between processes.
//!
//! The store talks to the database through [`DbDriver`], so any datasource MatchBox can query can
//! hold a cache. Only the column type of the encoded value differs between engines, see [`Dialect`].

use super::entry::CacheEntry;
use super::filter::KeyFilter;
use super::key::CacheKey;
use super::persist::Persist;
use super::store::{ObjectStore, StoreSettings};
use crate::datasource::traits::{DbDriver, QueryParam, QueryResult, SqlValue};
use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

/// Table name used when the `table` property is not set, as in BoxLang.
pub const DEFAULT_TABLE: &str = "boxlang_cache";

/// Columns read back for an entry, in the order [`JdbcStore::row_to_entry`] expects.
const COLUMNS: &str = "objectKey, objectValue, hits, created, lastAccessed, timeout, lastAccessTimeout";

/// What differs between database engines for this store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// SQLite: `BLOB`.
    Sqlite,
    /// PostgreSQL: `BYTEA`.
    Postgres,
    /// MySQL and MariaDB: `LONGBLOB`.
    Mysql,
    /// SQL Server: `VARBINARY(MAX)`.
    SqlServer,
}

impl Dialect {
    /// The dialect of a driver, chosen by the name it reports.
    ///
    /// # Errors
    ///
    /// Fails for a driver this store has no column type for.
    pub fn of_driver(name: &str) -> Result<Self, String> {
        match name.to_ascii_lowercase().as_str() {
            "sqlite" => Ok(Self::Sqlite),
            "postgresql" | "postgres" => Ok(Self::Postgres),
            "mysql" | "mariadb" => Ok(Self::Mysql),
            "mssql" => Ok(Self::SqlServer),
            other => Err(format!("The JDBCStore does not support the [{other}] datasource driver")),
        }
    }

    /// The column type that holds the encoded value.
    fn bytes_type(self) -> &'static str {
        match self {
            Self::Sqlite => "BLOB",
            Self::Postgres => "BYTEA",
            Self::Mysql => "LONGBLOB",
            Self::SqlServer => "VARBINARY(MAX)",
        }
    }

    /// The statement that creates the cache table.
    fn create_table(self, table: &str) -> String {
        format!(
            "CREATE TABLE {table} (objectKey VARCHAR(500) PRIMARY KEY, \
             objectValue {} NOT NULL, hits BIGINT NOT NULL DEFAULT 0, created BIGINT NOT NULL, \
             lastAccessed BIGINT NOT NULL, timeout BIGINT NOT NULL DEFAULT 0, lastAccessTimeout BIGINT NOT NULL DEFAULT 0)",
            self.bytes_type()
        )
    }
}

/// What is encoded into the `objectValue` column. Everything else has a column of its own.
#[derive(Serialize, Deserialize)]
struct Body {
    /// Name of the cache that wrote the entry.
    cache_name: String,
    /// The key as the entry spells it.
    key: String,
    /// The encoded value.
    value: Vec<u8>,
    /// The encoded metadata.
    metadata: Vec<u8>,
}

/// Keeps every entry in a row of a table, keyed by the lower-cased key.
///
/// Counters and times have their own columns so the database can show them. Times are milliseconds
/// since the epoch. Reading an entry reads its row again, so a value is always a fresh copy.
pub struct JdbcStore<V> {
    /// The datasource's driver.
    driver: Arc<dyn DbDriver>,
    /// The table that holds the entries.
    table: String,
    /// Eviction and read behavior.
    settings: StoreSettings,
    /// The value type, which is only ever encoded and decoded.
    value: PhantomData<fn() -> V>,
}

impl<V> fmt::Debug for JdbcStore<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JdbcStore").field("driver", &self.driver.name()).field("table", &self.table).finish()
    }
}

impl<V: Clone + Persist> JdbcStore<V> {
    /// Opens the store on a datasource's driver, creating the table when `auto_create` is on and it is missing.
    ///
    /// # Errors
    ///
    /// Fails when the table name is not a plain identifier, the driver has no [`Dialect`], or the
    /// table cannot be created.
    pub fn new(settings: StoreSettings, driver: Arc<dyn DbDriver>, table: &str, auto_create: bool) -> Result<Self, String> {
        let valid = !table.is_empty()
            && !table.starts_with(|c: char| c.is_ascii_digit())
            && table.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        if !valid {
            return Err(format!("The JDBCStore table name [{table}] is not valid"));
        }
        let dialect = Dialect::of_driver(driver.name())?;
        let store = Self { driver, table: table.to_string(), settings, value: PhantomData };
        if auto_create && store.run(&format!("SELECT COUNT(*) AS itemCount FROM {table} WHERE 1 = 0"), vec![]).is_err() {
            store
                .run(&dialect.create_table(table), vec![])
                .map_err(|e| format!("Failed to create cache table: {table}: {e}"))?;
        }
        Ok(store)
    }

    /// Runs one statement.
    fn run(&self, sql: &str, params: Vec<SqlValue>) -> Result<QueryResult, String> {
        let params: Vec<QueryParam> = params.into_iter().map(|value| QueryParam { value, sql_type: None }).collect();
        self.driver.execute(sql, &params)
    }

    /// Rows matching a `WHERE` clause, as entries. A row that cannot be decoded is left out.
    fn select(&self, clause: &str, params: Vec<SqlValue>) -> Vec<CacheEntry<V>> {
        let sql = format!("SELECT {COLUMNS} FROM {}{clause}", self.table);
        match self.run(&sql, params) {
            Ok(result) => result.rows.iter().filter_map(|row| Self::row_to_entry(row)).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Builds an entry from a row of [`COLUMNS`].
    fn row_to_entry(row: &[SqlValue]) -> Option<CacheEntry<V>> {
        let int = |i: usize| match row.get(i)? {
            SqlValue::Int(n) => Some(*n),
            SqlValue::Float(f) => Some(*f as i64),
            _ => None,
        };
        let time = |i: usize| Utc.timestamp_millis_opt(int(i)?).single();
        let SqlValue::Bytes(bytes) = row.get(1)? else { return None };
        let body: Body = postcard::from_bytes(bytes).ok()?;
        Some(CacheEntry {
            cache_name: body.cache_name,
            key: body.key,
            value: V::decode(&body.value).ok()?,
            metadata: V::decode(&body.metadata).ok()?,
            timeout: int(5)?,
            last_access_timeout: int(6)?,
            created: time(3)?,
            last_accessed: time(4)?,
            hits: u64::try_from(int(2)?).ok()?,
        })
    }

    /// Writes the counters and times of an entry that is already stored.
    fn write_counters(&self, key: &str, entry: &CacheEntry<V>) -> Result<(), String> {
        self.run(
            &format!("UPDATE {} SET hits = ?, created = ?, lastAccessed = ? WHERE objectKey = ?", self.table),
            vec![
                SqlValue::Int(entry.hits as i64),
                SqlValue::Int(entry.created.timestamp_millis()),
                SqlValue::Int(entry.last_accessed.timestamp_millis()),
                SqlValue::Text(key.to_string()),
            ],
        )
        .map(|_| ())
    }

    /// The row key of a cache key.
    fn row_key(key: &CacheKey) -> String {
        key.name().to_lowercase()
    }
}

impl<V: Clone + Persist> ObjectStore<V> for JdbcStore<V> {
    fn name(&self) -> &'static str {
        "JDBCStore"
    }

    fn keeps_copies(&self) -> bool {
        true
    }

    fn get(&mut self, key: &CacheKey, now: DateTime<Utc>) -> Option<CacheEntry<V>> {
        let mut entry = self.get_quiet(key)?;
        entry.touch(now);
        if self.settings.reset_timeout_on_access {
            entry.reset_created(now);
        }
        // The counters live in the row, so write them back. A failed write still returns the entry.
        let _ = self.write_counters(&Self::row_key(key), &entry);
        Some(entry)
    }

    fn get_quiet(&self, key: &CacheKey) -> Option<CacheEntry<V>> {
        self.select(" WHERE objectKey = ?", vec![SqlValue::Text(Self::row_key(key))]).pop()
    }

    fn set(&mut self, key: CacheKey, entry: CacheEntry<V>) -> Result<(), String> {
        let body = postcard::to_allocvec(&Body {
            cache_name: entry.cache_name.clone(),
            key: entry.key.clone(),
            value: entry.value.encode()?,
            metadata: entry.metadata.encode()?,
        })
        .map_err(|e| e.to_string())?;
        let row_key = Self::row_key(&key);
        // Update first, insert when no row was there. The provider serializes writers in one process.
        let updated = self.run(
            &format!(
                "UPDATE {} SET objectValue = ?, hits = ?, created = ?, lastAccessed = ?, timeout = ?, lastAccessTimeout = ? WHERE objectKey = ?",
                self.table
            ),
            vec![
                SqlValue::Bytes(body.clone()),
                SqlValue::Int(entry.hits as i64),
                SqlValue::Int(entry.created.timestamp_millis()),
                SqlValue::Int(entry.last_accessed.timestamp_millis()),
                SqlValue::Int(entry.timeout),
                SqlValue::Int(entry.last_access_timeout),
                SqlValue::Text(row_key.clone()),
            ],
        )?;
        if updated.rows.is_empty() {
            self.run(
                &format!("INSERT INTO {} ({COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?)", self.table),
                vec![
                    SqlValue::Text(row_key),
                    SqlValue::Bytes(body),
                    SqlValue::Int(entry.hits as i64),
                    SqlValue::Int(entry.created.timestamp_millis()),
                    SqlValue::Int(entry.last_accessed.timestamp_millis()),
                    SqlValue::Int(entry.timeout),
                    SqlValue::Int(entry.last_access_timeout),
                ],
            )?;
        }
        Ok(())
    }

    fn clear(&mut self, key: &CacheKey) -> Result<bool, String> {
        let removed = self.run(&format!("DELETE FROM {} WHERE objectKey = ?", self.table), vec![SqlValue::Text(Self::row_key(key))])?;
        Ok(!removed.rows.is_empty())
    }

    /// Without a filter this empties the table. With a filter it removes the matching rows and
    /// always answers `true`.
    fn clear_all(&mut self, filter: Option<&KeyFilter>) -> Result<bool, String> {
        match filter {
            None => {
                self.run(&format!("DELETE FROM {}", self.table), vec![])?;
            }
            Some(f) => {
                for key in self.keys(Some(f)) {
                    self.clear(&key)?;
                }
            }
        }
        Ok(true)
    }

    fn keys(&self, filter: Option<&KeyFilter>) -> Vec<CacheKey> {
        let Ok(result) = self.run(&format!("SELECT objectKey FROM {}", self.table), vec![]) else { return Vec::new() };
        result
            .rows
            .iter()
            .filter_map(|row| match row.first() {
                Some(SqlValue::Text(s)) => Some(CacheKey::new(s.clone())),
                _ => None,
            })
            .filter(|k| filter.is_none_or(|f| f.test(k)))
            .collect()
    }

    fn lookup(&self, key: &CacheKey) -> bool {
        self.run(
            &format!("SELECT objectKey FROM {} WHERE objectKey = ?", self.table),
            vec![SqlValue::Text(Self::row_key(key))],
        )
        .is_ok_and(|r| !r.rows.is_empty())
    }

    fn size(&self) -> usize {
        match self.run(&format!("SELECT COUNT(*) AS itemCount FROM {}", self.table), vec![]) {
            Ok(r) => match r.rows.first().and_then(|row| row.first()) {
                Some(SqlValue::Int(n)) => usize::try_from(*n).unwrap_or(0),
                _ => 0,
            },
            Err(_) => 0,
        }
    }

    fn entries(&self) -> Vec<CacheEntry<V>> {
        self.select("", vec![])
    }

    fn evict(&mut self) -> Result<usize, String> {
        let entries = self.entries();
        let victims = self.settings.victims(&entries)?;
        for key in &victims {
            self.clear(&CacheKey::new(key.clone()))?;
        }
        Ok(victims.len())
    }

    fn shutdown(&mut self) {}
}

#[cfg(all(test, feature = "bif-datasource"))]
mod tests {
    use super::*;
    use crate::cache::EvictionPolicy;
    use crate::datasource::drivers::sqlite::SqliteDriver;
    use crate::datasource::traits::DatasourceConfig;
    use chrono::TimeZone;

    fn t(s: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_000_000 + s, 0).unwrap()
    }

    fn store(policy: EvictionPolicy, evict_count: i32) -> JdbcStore<i32> {
        let driver = SqliteDriver::new(&DatasourceConfig {
            driver: "sqlite".into(),
            host: String::new(),
            port: 0,
            database: ":memory:".into(),
            username: String::new(),
            password: String::new(),
            max_connections: 1,
            properties: Vec::new(),
        })
        .unwrap();
        let settings = StoreSettings { evict_count, policy: Ok(policy), reset_timeout_on_access: false };
        JdbcStore::new(settings, Arc::new(driver), DEFAULT_TABLE, true).unwrap()
    }

    fn put(s: &mut JdbcStore<i32>, key: &str, value: i32, at: i64, timeout: i64) {
        s.set(CacheKey::new(key), CacheEntry::new("c", key, value, 0, timeout, 0, t(at)).unwrap()).unwrap();
    }

    #[test]
    fn set_get_and_overwrite_keep_one_row() {
        let mut s = store(EvictionPolicy::Lru, 1);
        put(&mut s, "Key One", 1, 0, 3600);
        put(&mut s, "KEY ONE", 2, 5, 3600);
        assert_eq!(s.size(), 1);
        let e = s.get_quiet(&CacheKey::new("key one")).unwrap();
        assert_eq!((e.value, e.key.as_str(), e.cache_name.as_str()), (2, "KEY ONE", "c"));
        assert!(s.lookup(&CacheKey::new("KeY oNe")));
        assert_eq!(s.keys(None).iter().map(|k| k.name().to_string()).collect::<Vec<_>>(), ["key one"]);
    }

    #[test]
    fn a_get_writes_the_counters_back() {
        let mut s = store(EvictionPolicy::Lru, 1);
        put(&mut s, "k", 5, 0, 3600);
        let key = CacheKey::new("k");
        assert_eq!(s.get_quiet(&key).unwrap().hits, 0);
        s.get(&key, t(10));
        let e = s.get(&key, t(20)).unwrap();
        assert_eq!((e.hits, e.last_accessed, e.value), (2, t(20), 5));
        assert_eq!(s.get_quiet(&key).unwrap().hits, 2);
    }

    #[test]
    fn clear_and_clear_all() {
        let mut s = store(EvictionPolicy::Lru, 1);
        for k in ["user_1", "user_2", "order_1"] {
            put(&mut s, k, 1, 0, 3600);
        }
        let filter = KeyFilter::wildcard("user_*", true).unwrap();
        assert!(s.clear_all(Some(&filter)).unwrap());
        assert_eq!(s.size(), 1);
        assert!(s.clear(&CacheKey::new("ORDER_1")).unwrap());
        assert!(!s.clear(&CacheKey::new("order_1")).unwrap());
        put(&mut s, "a", 1, 0, 3600);
        assert!(s.clear_all(None).unwrap());
        assert_eq!(s.size(), 0);
    }

    #[test]
    fn eviction_removes_the_oldest_first_and_keeps_eternal_entries() {
        let mut s = store(EvictionPolicy::Fifo, 2);
        put(&mut s, "keep", 1, 0, 0);
        put(&mut s, "a", 1, 1, 3600);
        put(&mut s, "b", 1, 2, 3600);
        put(&mut s, "c", 1, 3, 3600);
        assert_eq!(s.evict().unwrap(), 2);
        let mut keys: Vec<String> = s.keys(None).iter().map(|k| k.name().to_string()).collect();
        keys.sort();
        assert_eq!(keys, ["c", "keep"]);
    }

    #[test]
    fn the_table_name_is_checked_and_existing_tables_are_kept() {
        let settings = StoreSettings { evict_count: 1, policy: Ok(EvictionPolicy::Lru), reset_timeout_on_access: false };
        let driver: Arc<dyn DbDriver> = Arc::new(
            SqliteDriver::new(&DatasourceConfig {
                driver: "sqlite".into(),
                host: String::new(),
                port: 0,
                database: ":memory:".into(),
                username: String::new(),
                password: String::new(),
                max_connections: 1,
            properties: Vec::new(),
            })
            .unwrap(),
        );
        let bad = JdbcStore::<i32>::new(settings.clone(), driver.clone(), "x; DROP TABLE y", true).err().unwrap();
        assert_eq!(bad, "The JDBCStore table name [x; DROP TABLE y] is not valid");
        let mut first = JdbcStore::<i32>::new(settings.clone(), driver.clone(), "cache_a", true).unwrap();
        put(&mut first, "k", 1, 0, 3600);
        let second = JdbcStore::<i32>::new(settings.clone(), driver.clone(), "cache_a", true).unwrap();
        assert_eq!(second.size(), 1, "a second store sees the first one's rows");
        assert!(JdbcStore::<i32>::new(settings, driver, "missing_table", false).unwrap().size() == 0);
    }

    #[test]
    fn dialects_pick_a_blob_type() {
        assert_eq!(Dialect::of_driver("PostgreSQL").unwrap().bytes_type(), "BYTEA");
        assert_eq!(Dialect::of_driver("mariadb").unwrap().bytes_type(), "LONGBLOB");
        assert_eq!(Dialect::of_driver("mssql").unwrap().bytes_type(), "VARBINARY(MAX)");
        assert!(Dialect::SqlServer.create_table("t").contains("objectValue VARBINARY(MAX) NOT NULL"));
        assert_eq!(Dialect::of_driver("oracle").unwrap_err(), "The JDBCStore does not support the [oracle] datasource driver");
    }

    /// The same store behavior on a MySQL or MariaDB server, when `MATCHBOX_TEST_MYSQL` names one
    /// as `host,port,database,user,password`.
    #[test]
    fn live_mysql_store() {
        let Ok(setting) = std::env::var("MATCHBOX_TEST_MYSQL") else { return };
        let [host, port, database, user, password] = setting.split(',').collect::<Vec<_>>()[..] else { panic!("host,port,database,user,password") };
        let driver = crate::datasource::drivers::create(&DatasourceConfig {
            driver: "mariadb".into(),
            host: host.into(),
            port: port.parse().unwrap(),
            database: database.into(),
            username: user.into(),
            password: password.into(),
            max_connections: 2,
            properties: Vec::new(),
        })
        .unwrap();
        let settings = StoreSettings { evict_count: 2, policy: Ok(EvictionPolicy::Fifo), reset_timeout_on_access: false };
        driver.execute("DROP TABLE IF EXISTS mb_cache_live", &[]).unwrap();
        let mut s = JdbcStore::<i32>::new(settings, driver, "mb_cache_live", true).unwrap();
        put(&mut s, "keep", 1, 0, 0);
        put(&mut s, "A", 1, 1, 3600);
        put(&mut s, "b", 2, 2, 3600);
        put(&mut s, "c", 3, 3, 3600);
        put(&mut s, "c", 4, 3, 3600);
        assert_eq!(s.size(), 4);
        assert_eq!(s.get(&CacheKey::new("C"), t(10)).unwrap().value, 4);
        assert_eq!(s.get_quiet(&CacheKey::new("c")).unwrap().hits, 1);
        assert_eq!(s.evict().unwrap(), 2);
        let mut keys: Vec<String> = s.keys(None).iter().map(|k| k.name().to_string()).collect();
        keys.sort();
        assert_eq!(keys, ["c", "keep"]);
        assert!(s.clear_all(None).unwrap());
        assert_eq!(s.size(), 0);
    }
}
