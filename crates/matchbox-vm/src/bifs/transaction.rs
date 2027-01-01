//! Transactions: the `transaction { }` block, `transactionCommit()`, `transactionRollback()`,
//! `transactionSetSavepoint()`, `transactionReleaseSavepoint()` and `isInTransaction()`.
//!
//! The compiler turns `transaction attributes { body }` into `__bxTransactionBegin( attributes )`, the
//! body in a `try`, `__bxTransactionAbort()` when the body throws, and `__bxTransactionEnd()` in a
//! `finally`. A statement-only `bx:transaction action="..."` becomes `__bxTransactionAction( attributes )`.
//!
//! As in BoxLang, a transaction holds one connection, and none is taken until the first query that
//! belongs to it runs. That query's datasource is the transaction's datasource, unless the block names
//! one. Queries on another datasource run outside the transaction. Nested blocks share the outer
//! transaction. The state is per thread, and `queryExecute()` asks for the pinned connection through
//! [`attach`] and [`execute`].

use std::cell::RefCell;

use crate::types::BxNativeObject;

use crate::datasource::registry;
use crate::datasource::traits::{DbConnection, QueryParam};
use crate::query::QueryResult;
use crate::types::{BxVM, BxValue};

use super::datasource::announce_query_event;

/// The isolation levels `isolation` accepts, as BoxLang lists them in its error message.
const ISOLATION_LEVELS: [&str; 4] = ["serializable", "repeatable_read", "read_uncommitted", "read_committed"];

/// The message of a BIF called outside a transaction block.
const NOT_STARTED: &str = "Transaction not started; Please place this method call inside a transaction{} block.";

/// A savepoint a script created.
struct Savepoint {
    /// The name as the script gave it.
    name: String,
    /// The name in lower case, which is how names are compared.
    key: String,
    /// The identifier used in SQL, generated so a script's name never reaches the statement.
    sql_name: String,
    /// Whether the savepoint exists on the connection yet. One set before the first query waits.
    created: bool,
}

/// The connection a transaction holds.
struct Pinned {
    /// The driver name, which picks the SQL dialect.
    dialect: String,
    /// The connection, held until the transaction ends.
    conn: Box<dyn DbConnection>,
    /// Whether a database transaction is open on the connection. A commit or rollback closes it, and
    /// the next statement opens another, because the block goes on.
    begun: bool,
}

/// One transaction block, possibly with blocks nested in it.
struct Transaction {
    /// The `isolation` of the block.
    isolation: Option<String>,
    /// The `datasource` of the block, or the one of the first query once it ran.
    datasource: Option<String>,
    /// How many blocks are open: 1 plus the nested ones.
    depth: usize,
    /// Whether the body threw, so the end does not commit.
    failed: bool,
    /// The connection, once a query took one.
    pinned: Option<Pinned>,
    /// The savepoints, oldest first.
    savepoints: Vec<Savepoint>,
    /// Numbers the generated savepoint identifiers.
    next_savepoint: usize,
}

thread_local! {
    /// The transaction of this thread, if a block is open.
    static CURRENT: RefCell<Option<Transaction>> = const { RefCell::new(None) };
}

/// Raises a `database` exception and returns its message for `Err`.
fn database_error(vm: &mut dyn BxVM, message: String) -> String {
    let _ = vm.raise_typed_exception("database", &message, "");
    message
}

/// Raises the error of a call outside a transaction block.
fn not_started(vm: &mut dyn BxVM) -> String {
    let _ = vm.raise_typed_exception("Application", NOT_STARTED, "");
    NOT_STARTED.to_string()
}

/// Whether a transaction block is open.
fn is_open() -> bool {
    CURRENT.with(|current| current.borrow().is_some())
}

/// A text option of an attribute struct, `None` when it is missing or empty.
fn text_attribute(vm: &mut dyn BxVM, attributes: Option<BxValue>, key: &str) -> Option<String> {
    let id = attributes?.as_gc_id()?;
    let value = vm.struct_get(id, key);
    (!value.is_null()).then(|| vm.to_string(value)).filter(|text| !text.is_empty())
}

/// Announces a transaction event. `connection` is whether the transaction holds a connection, and
/// `savepoint` the name for the savepoint events. Without a listener nothing is built.
fn announce(vm: &mut dyn BxVM, state: &str, connection: bool, savepoint: Option<Option<&str>>) -> Result<(), String> {
    if !vm.has_interceptors(state) {
        return Ok(());
    }
    let context = crate::datasource::events::context_object(vm);
    let transaction = crate::datasource::events::native_value(vm, TransactionObject);
    let mut fields = vec![("context", context), ("transaction", transaction)];
    if state != "onTransactionBegin" {
        let value = if connection { crate::datasource::events::native_value(vm, ConnectionObject) } else { BxValue::new_null() };
        fields.push(("connection", value));
    }
    if let Some(name) = savepoint {
        let value = match name {
            Some(name) => BxValue::new_ptr(vm.string_new(name.to_string())),
            None => BxValue::new_null(),
        };
        fields.push(("savepoint", value));
    }
    announce_query_event(vm, state, &fields).map(|_| ())
}

/// Whether a connection is held, for the events.
fn holds_connection() -> bool {
    CURRENT.with(|current| current.borrow().as_ref().is_some_and(|tx| tx.pinned.is_some()))
}

/// Runs `sql` on the pinned connection.
fn run(vm: &mut dyn BxVM, sql: &str) -> Result<(), String> {
    let outcome = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let pinned = current.as_mut().and_then(|tx| tx.pinned.as_mut())?;
        Some(pinned.conn.execute(sql, &[]).map(|_| ()))
    });
    match outcome {
        Some(Err(message)) => Err(database_error(vm, message)),
        _ => Ok(()),
    }
}

/// The dialect of the pinned connection, empty without one.
fn dialect() -> String {
    CURRENT.with(|current| current.borrow().as_ref().and_then(|tx| tx.pinned.as_ref()).map(|p| p.dialect.clone()).unwrap_or_default())
}

/// The SQL that starts a database transaction.
fn begin_sql(dialect: &str, isolation: Option<&str>) -> Vec<String> {
    let level = isolation.map(|level| level.replace('_', " ").to_uppercase());
    match dialect {
        "mssql" => level
            .map(|level| format!("SET TRANSACTION ISOLATION LEVEL {level}"))
            .into_iter()
            .chain(["BEGIN TRANSACTION".to_string()])
            .collect(),
        "mysql" | "mariadb" => level
            .map(|level| format!("SET TRANSACTION ISOLATION LEVEL {level}"))
            .into_iter()
            .chain(["START TRANSACTION".to_string()])
            .collect(),
        "postgresql" => vec![match level {
            Some(level) => format!("BEGIN ISOLATION LEVEL {level}"),
            None => "BEGIN".to_string(),
        }],
        _ => vec!["BEGIN".to_string()],
    }
}

/// The SQL that creates, rolls back to, or releases a savepoint, and commits or rolls back.
fn control_sql(dialect: &str, action: &str, savepoint: &str) -> String {
    match (dialect, action) {
        ("mssql", "set") => format!("SAVE TRANSACTION {savepoint}"),
        ("mssql", "rollback_to") => format!("ROLLBACK TRANSACTION {savepoint}"),
        ("mssql", "commit") => "COMMIT TRANSACTION".to_string(),
        ("mssql", "rollback") => "ROLLBACK TRANSACTION".to_string(),
        (_, "set") => format!("SAVEPOINT {savepoint}"),
        (_, "rollback_to") => format!("ROLLBACK TO SAVEPOINT {savepoint}"),
        (_, "release") => format!("RELEASE SAVEPOINT {savepoint}"),
        (_, "commit") => "COMMIT".to_string(),
        _ => "ROLLBACK".to_string(),
    }
}

/// `transaction { }`: opens a block, or joins the open one.
///
/// Takes the attribute struct of the block (`isolation`, `datasource`).
///
/// # Errors
///
/// Fails with a `BoxValidationException` when `isolation` is not one of the four levels.
pub fn transaction_block_begin(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let attributes = args.first().copied();
    let isolation = text_attribute(vm, attributes, "isolation").map(|level| level.to_lowercase());
    if let Some(level) = &isolation {
        if !ISOLATION_LEVELS.contains(&level.as_str()) {
            let message = format!(
                "Input [isolation] for component [Transaction] must be one of the following values: {}",
                ISOLATION_LEVELS.join(", ")
            );
            let _ = vm.raise_typed_exception("BoxValidationException", &message, "");
            return Err(message);
        }
    }
    let datasource = text_attribute(vm, attributes, "datasource");
    let joined = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        match current.as_mut() {
            Some(tx) => {
                tx.depth += 1;
                true
            }
            None => {
                *current = Some(Transaction { isolation, datasource, depth: 1, failed: false, pinned: None, savepoints: Vec::new(), next_savepoint: 0 });
                false
            }
        }
    });
    if !joined {
        announce(vm, "onTransactionBegin", false, None)?;
    }
    Ok(BxValue::new_null())
}

/// The body of a block threw: rolls the transaction back, once, at the outermost block.
///
/// # Errors
///
/// Fails when the database cannot roll back.
pub fn transaction_block_abort(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let outermost = CURRENT.with(|current| current.borrow().as_ref().is_some_and(|tx| tx.depth == 1));
    if !outermost {
        return Ok(BxValue::new_null());
    }
    rollback_all(vm)?;
    CURRENT.with(|current| {
        if let Some(tx) = current.borrow_mut().as_mut() {
            tx.failed = true;
        }
    });
    Ok(BxValue::new_null())
}

/// The end of a block: commits and closes the transaction at the outermost block.
///
/// # Errors
///
/// Fails when the database cannot commit.
pub fn transaction_block_end(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let (outermost, failed) = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        match current.as_mut() {
            Some(tx) => {
                tx.depth -= 1;
                (tx.depth == 0, tx.failed)
            }
            None => (false, false),
        }
    });
    if !outermost {
        return Ok(BxValue::new_null());
    }
    let result = if failed { Ok(()) } else { commit_all(vm) };
    let connection = holds_connection();
    let finished = announce(vm, "onTransactionEnd", connection, None).and_then(|()| announce(vm, "onTransactionRelease", connection, None));
    // The transaction is over whatever happened above; dropping it returns the connection to its pool.
    CURRENT.with(|current| *current.borrow_mut() = None);
    result.and(finished)?;
    Ok(BxValue::new_null())
}

/// Commits the database transaction, if one is open, and fires `onTransactionCommit`.
fn commit_all(vm: &mut dyn BxVM) -> Result<(), String> {
    let open = CURRENT.with(|current| current.borrow().as_ref().and_then(|tx| tx.pinned.as_ref()).is_some_and(|p| p.begun));
    if open {
        let sql = control_sql(&dialect(), "commit", "");
        run(vm, &sql)?;
        CURRENT.with(|current| {
            if let Some(pinned) = current.borrow_mut().as_mut().and_then(|tx| tx.pinned.as_mut()) {
                pinned.begun = false;
            }
        });
    }
    CURRENT.with(|current| {
        if let Some(tx) = current.borrow_mut().as_mut() {
            tx.savepoints.clear();
        }
    });
    announce(vm, "onTransactionCommit", holds_connection(), None)
}

/// Rolls the whole transaction back and fires `onTransactionRollback`.
fn rollback_all(vm: &mut dyn BxVM) -> Result<(), String> {
    let open = CURRENT.with(|current| current.borrow().as_ref().and_then(|tx| tx.pinned.as_ref()).is_some_and(|p| p.begun));
    if open {
        let sql = control_sql(&dialect(), "rollback", "");
        run(vm, &sql)?;
        CURRENT.with(|current| {
            if let Some(pinned) = current.borrow_mut().as_mut().and_then(|tx| tx.pinned.as_mut()) {
                pinned.begun = false;
            }
        });
    }
    CURRENT.with(|current| {
        if let Some(tx) = current.borrow_mut().as_mut() {
            tx.savepoints.clear();
        }
    });
    announce(vm, "onTransactionRollback", holds_connection(), Some(None))
}

/// The name of a savepoint argument.
///
/// # Errors
///
/// Fails with a `database` exception when it is blank.
fn savepoint_name(vm: &mut dyn BxVM, value: Option<BxValue>) -> Result<String, String> {
    let name = value.filter(|v| !v.is_null()).map(|v| vm.to_string(v)).unwrap_or_default();
    if name.trim().is_empty() {
        return Err(database_error(vm, "Savepoint name cannot be null or empty".to_string()));
    }
    Ok(name)
}

/// `transactionCommit()`.
///
/// # Errors
///
/// Fails outside a transaction block, or when the database cannot commit.
pub fn transaction_commit(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    if !is_open() {
        return Err(not_started(vm));
    }
    commit_all(vm)?;
    Ok(BxValue::new_null())
}

/// `transactionRollback( [savepoint] )`: rolls back everything, or to a savepoint, which stays.
///
/// # Errors
///
/// Fails outside a transaction block, when the savepoint is blank or unknown, or when the database cannot roll back.
pub fn transaction_rollback(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if !is_open() {
        return Err(not_started(vm));
    }
    match args.first().copied().filter(|v| !v.is_null()) {
        None => rollback_all(vm)?,
        Some(value) => rollback_to(vm, Some(value))?,
    }
    Ok(BxValue::new_null())
}

/// Rolls back to the savepoint `value` names; later savepoints stop existing.
fn rollback_to(vm: &mut dyn BxVM, value: Option<BxValue>) -> Result<(), String> {
    let name = savepoint_name(vm, value)?;
    let key = name.to_lowercase();
    let found = CURRENT.with(|current| {
        let current = current.borrow();
        let tx = current.as_ref()?;
        let position = tx.savepoints.iter().position(|s| s.key == key)?;
        Some((position, tx.savepoints[position].sql_name.clone(), tx.savepoints[position].created))
    });
    let Some((position, sql_name, created)) = found else {
        return Err(database_error(vm, format!("Savepoint not found: {name}")));
    };
    if created {
        let sql = control_sql(&dialect(), "rollback_to", &sql_name);
        run(vm, &sql)?;
    }
    CURRENT.with(|current| {
        if let Some(tx) = current.borrow_mut().as_mut() {
            tx.savepoints.truncate(position + 1);
        }
    });
    announce(vm, "onTransactionRollback", holds_connection(), Some(Some(&name)))
}

/// `transactionSetSavepoint( name )`.
///
/// # Errors
///
/// Fails outside a transaction block, when the name is blank or already in use, or when the database cannot set it.
pub fn transaction_set_savepoint(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if !is_open() {
        return Err(not_started(vm));
    }
    let name = savepoint_name(vm, args.first().copied())?;
    let key = name.to_lowercase();
    let exists = CURRENT.with(|current| current.borrow().as_ref().is_some_and(|tx| tx.savepoints.iter().any(|s| s.key == key)));
    if exists {
        // BoxLang's message really does carry the braces.
        return Err(database_error(vm, "Savepoint {} already exists, not creating again".to_string()));
    }
    // Listeners see the savepoint before it exists, as in BoxLang.
    announce(vm, "onTransactionSetSavepoint", holds_connection(), Some(Some(&name)))?;
    let on_connection = CURRENT.with(|current| current.borrow().as_ref().and_then(|tx| tx.pinned.as_ref()).is_some_and(|p| p.begun));
    let sql_name = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let tx = current.as_mut().expect("a transaction is open");
        tx.next_savepoint += 1;
        let sql_name = format!("mb_savepoint_{}", tx.next_savepoint);
        tx.savepoints.push(Savepoint { name: name.clone(), key, sql_name: sql_name.clone(), created: false });
        sql_name
    });
    if on_connection {
        let sql = control_sql(&dialect(), "set", &sql_name);
        run(vm, &sql)?;
        mark_created(&sql_name);
    }
    Ok(BxValue::new_null())
}

/// Records that a savepoint exists on the connection.
fn mark_created(sql_name: &str) {
    CURRENT.with(|current| {
        if let Some(tx) = current.borrow_mut().as_mut() {
            if let Some(savepoint) = tx.savepoints.iter_mut().find(|s| s.sql_name == sql_name) {
                savepoint.created = true;
            }
        }
    });
}

/// `transactionReleaseSavepoint( name )`: forgets the savepoint and the later ones, without committing or rolling back.
///
/// # Errors
///
/// Fails outside a transaction block, when the savepoint is blank or unknown, or when the database cannot release it.
pub fn transaction_release_savepoint(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if !is_open() {
        return Err(not_started(vm));
    }
    release(vm, args.first().copied())?;
    Ok(BxValue::new_null())
}

/// Releases the savepoint `value` names and the ones set after it.
fn release(vm: &mut dyn BxVM, value: Option<BxValue>) -> Result<(), String> {
    let name = savepoint_name(vm, value)?;
    let key = name.to_lowercase();
    let found = CURRENT.with(|current| {
        let current = current.borrow();
        let tx = current.as_ref()?;
        let position = tx.savepoints.iter().position(|s| s.key == key)?;
        Some((position, tx.savepoints[position].sql_name.clone(), tx.savepoints[position].created))
    });
    let Some((position, sql_name, created)) = found else {
        return Err(database_error(vm, format!("Savepoint not found: {name}")));
    };
    if created {
        let dialect = dialect();
        if dialect == "mssql" {
            return Err(database_error(vm, "SQL Server does not support releasing a savepoint".to_string()));
        }
        let sql = control_sql(&dialect, "release", &sql_name);
        run(vm, &sql)?;
    }
    CURRENT.with(|current| {
        if let Some(tx) = current.borrow_mut().as_mut() {
            tx.savepoints.truncate(position);
        }
    });
    announce(vm, "onTransactionReleaseSavepoint", holds_connection(), Some(Some(&name)))
}

/// `isInTransaction()`.
///
/// # Errors
///
/// Never fails.
pub fn is_in_transaction(_vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    Ok(BxValue::new_bool(is_open()))
}

/// `bx:transaction action="..." [savepoint="..."];` inside a block. Outside a block every action is ignored.
///
/// # Errors
///
/// Fails like the function of the action.
pub fn transaction_action(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let attributes = args.first().copied();
    let action = text_attribute(vm, attributes, "action").unwrap_or_else(|| "begin".to_string()).to_lowercase();
    let savepoint = attributes.and_then(|a| a.as_gc_id()).map(|id| vm.struct_get(id, "savepoint")).filter(|v| !v.is_null());
    if !is_open() {
        return Ok(BxValue::new_null());
    }
    match action.as_str() {
        "commit" => commit_all(vm)?,
        "rollback" => match savepoint {
            Some(value) => rollback_to(vm, Some(value))?,
            None => rollback_all(vm)?,
        },
        "setsavepoint" => {
            transaction_set_savepoint(vm, &[savepoint.unwrap_or_else(BxValue::new_null)])?;
        }
        "releasesavepoint" => release(vm, savepoint)?,
        _ => {}
    }
    Ok(BxValue::new_null())
}

/// Whether the statement of a query on `datasource` belongs to the open transaction, taking the
/// transaction's connection if it has none yet. Fires `onTransactionAcquire` for a new connection.
///
/// # Errors
///
/// Fails with a `database` exception when the connection cannot be opened or the database cannot start the transaction.
pub fn attach(vm: &mut dyn BxVM, datasource: &str) -> Result<bool, String> {
    let wanted = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let tx = current.as_mut()?;
        match &tx.datasource {
            Some(own) if !own.eq_ignore_ascii_case(datasource) => None,
            Some(_) => Some(()),
            None => {
                tx.datasource = Some(datasource.to_string());
                Some(())
            }
        }
    });
    if wanted.is_none() {
        return Ok(false);
    }
    let has_connection = holds_connection();
    if !has_connection {
        let Some(driver) = registry::get(datasource) else { return Ok(false) };
        let conn = driver.connect().map_err(|e| database_error(vm, e))?;
        let dialect = driver.name().to_string();
        CURRENT.with(|current| {
            if let Some(tx) = current.borrow_mut().as_mut() {
                tx.pinned = Some(Pinned { dialect, conn, begun: false });
            }
        });
    }
    open_database_transaction(vm)?;
    if !has_connection {
        announce(vm, "onTransactionAcquire", true, None)?;
    }
    Ok(true)
}

/// Starts the database transaction when none is open, and creates the savepoints that waited for it.
fn open_database_transaction(vm: &mut dyn BxVM) -> Result<(), String> {
    let (begun, dialect, isolation) = CURRENT.with(|current| {
        let current = current.borrow();
        let tx = current.as_ref().expect("a transaction is open");
        let pinned = tx.pinned.as_ref().expect("a connection is held");
        (pinned.begun, pinned.dialect.clone(), tx.isolation.clone())
    });
    if begun {
        return Ok(());
    }
    for sql in begin_sql(&dialect, isolation.as_deref()) {
        run(vm, &sql)?;
    }
    CURRENT.with(|current| {
        if let Some(pinned) = current.borrow_mut().as_mut().and_then(|tx| tx.pinned.as_mut()) {
            pinned.begun = true;
        }
    });
    let waiting: Vec<String> = CURRENT.with(|current| {
        let current = current.borrow();
        current.as_ref().map(|tx| tx.savepoints.iter().filter(|s| !s.created).map(|s| s.sql_name.clone()).collect()).unwrap_or_default()
    });
    for sql_name in waiting {
        run(vm, &control_sql(&dialect, "set", &sql_name))?;
        mark_created(&sql_name);
    }
    Ok(())
}

/// Runs a statement on the transaction's connection, after [`attach`] returned `true`. With a
/// `timeout` the statement is cancelled when the time is up, as `queryExecute()` does outside a transaction.
///
/// # Errors
///
/// Fails with the driver's error.
pub fn execute(sql: &str, params: &[QueryParam], timeout: Option<std::time::Duration>) -> Result<QueryResult, String> {
    CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let pinned = current.as_mut().and_then(|tx| tx.pinned.as_mut()).ok_or("The transaction holds no connection")?;
        match timeout {
            Some(timeout) if !pinned.conn.set_query_timeout(timeout) => {
                super::datasource::run_on_connection_with_timeout(pinned.conn.as_mut(), sql, params, timeout)
            }
            _ => pinned.conn.execute(sql, params),
        }
    })
}

/// The JDBC constant of an isolation level.
fn isolation_constant(level: &str) -> Option<f64> {
    match level {
        "read_uncommitted" => Some(1.0),
        "read_committed" => Some(2.0),
        "repeatable_read" => Some(4.0),
        "serializable" => Some(8.0),
        _ => None,
    }
}

/// The `transaction` of the transaction events: BoxLang's `Transaction`. It reads and acts on the open
/// transaction, so it holds no data of its own.
#[derive(Debug)]
struct TransactionObject;

impl BxNativeObject for TransactionObject {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    /// `getDataSource()`, `getIsolationLevel()`, `getSavepoints()`, `getConnection()` and
    /// `getBoxConnection()`, and `commit()`, `rollback( [savepoint] )`, `setSavepoint( name )` and
    /// `releaseSavepoint( name )`, which do what the functions of the same name do.
    ///
    /// # Errors
    ///
    /// Fails like the function it calls, or for any other method. `getConnection()` fails with an
    /// `Application` exception when the transaction has no datasource yet, as in BoxLang.
    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            "getdatasource" => {
                let datasource = CURRENT.with(|current| current.borrow().as_ref().and_then(|tx| tx.datasource.clone()));
                Ok(match datasource {
                    Some(name) => crate::datasource::events::data_source_object(vm, &name),
                    None => BxValue::new_null(),
                })
            }
            "getisolationlevel" => {
                let level = CURRENT.with(|current| current.borrow().as_ref().and_then(|tx| tx.isolation.clone()));
                Ok(level.as_deref().and_then(isolation_constant).map_or_else(BxValue::new_null, BxValue::new_number))
            }
            "getsavepoints" => {
                let names: Vec<String> = CURRENT.with(|current| current.borrow().as_ref().map(|tx| tx.savepoints.iter().map(|s| s.name.clone()).collect()).unwrap_or_default());
                let id = vm.struct_new();
                for name in names {
                    let value = BxValue::new_ptr(vm.string_new(name.clone()));
                    vm.struct_set(id, &name, value);
                }
                Ok(BxValue::new_ptr(id))
            }
            "getconnection" | "getboxconnection" => {
                let (datasource, held) = CURRENT.with(|current| {
                    let current = current.borrow();
                    (current.as_ref().and_then(|tx| tx.datasource.clone()), current.as_ref().is_some_and(|tx| tx.pinned.is_some()))
                });
                let Some(datasource) = datasource else {
                    let message = "Transaction does not have a set datasource; cannot acquire connection.";
                    let _ = vm.raise_typed_exception("Application", message, "");
                    return Err(message.to_string());
                };
                if !held {
                    attach(vm, &datasource)?;
                }
                Ok(crate::datasource::events::native_value(vm, ConnectionObject))
            }
            "commit" => transaction_commit(vm, &[]),
            "rollback" => transaction_rollback(vm, args),
            "setsavepoint" => transaction_set_savepoint(vm, args),
            "releasesavepoint" => transaction_release_savepoint(vm, args),
            _ => Err(format!("The transaction has no method {name}")),
        }
    }
}

/// The `connection` of the transaction events: a small part of BoxLang's `BoxConnection`. There is no
/// JDBC connection to hand over, so it answers the questions about the state of the transaction.
#[derive(Debug)]
struct ConnectionObject;

impl BxNativeObject for ConnectionObject {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    /// `getAutoCommit()` (always false), `getTransactionIsolation()`, `getCatalog()` (null),
    /// `isReadOnly()` (false), `isClosed()` (false), `commit()` and `rollback( [savepoint] )`.
    ///
    /// # Errors
    ///
    /// Fails for any other method.
    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            "getautocommit" | "isreadonly" | "isclosed" => Ok(BxValue::new_bool(false)),
            "getcatalog" => Ok(BxValue::new_null()),
            "gettransactionisolation" => {
                let level = CURRENT.with(|current| current.borrow().as_ref().and_then(|tx| tx.isolation.clone()));
                Ok(BxValue::new_number(level.as_deref().and_then(isolation_constant).unwrap_or(2.0)))
            }
            "commit" => transaction_commit(vm, &[]),
            "rollback" => transaction_rollback(vm, args),
            _ => Err(format!("The connection has no method {name}")),
        }
    }
}
