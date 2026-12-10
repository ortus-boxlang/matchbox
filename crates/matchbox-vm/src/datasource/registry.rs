//! The datasources of the process, by name, with the settings each was opened from.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use super::traits::{DatasourceConfig, DbDriver};

/// A registered datasource: its settings and the driver opened from them.
struct Entry {
    /// The settings the driver was opened from.
    config: DatasourceConfig,
    /// The driver, which holds the pool.
    driver: Arc<dyn DbDriver>,
}

/// The registry. A name maps to its entry, and `credentials` holds the drivers opened for one call
/// with a `username` and `password`, keyed by name, user and password.
#[derive(Default)]
struct Registry {
    /// The datasources by name.
    entries: HashMap<String, Entry>,
    /// Drivers opened with other credentials than the datasource declares, by `(name, user, password)`.
    credentials: HashMap<(String, String, String), Arc<dyn DbDriver>>,
}

// A process-wide registry so pools are never dropped on a test thread: dropping
// an r2d2_postgres pool triggers tokio-postgres cleanup which requires the Tokio
// thread-local context to still be alive.  A global static outlives any
// individual thread, avoiding the "Tokio context thread-local variable has been
// destroyed" panic during thread teardown.
static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();

/// The registry, created on first use.
fn registry() -> &'static Mutex<Registry> {
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}

/// Registers a datasource under `name`, replacing one of that name, and forgets the drivers
/// opened for it with other credentials.
pub fn register(name: &str, driver: Arc<dyn DbDriver>, config: DatasourceConfig) {
    let mut registry = registry().lock().unwrap();
    registry.credentials.retain(|(n, _, _), _| n != name);
    registry.entries.insert(name.to_string(), Entry { config, driver });
}

/// Removes a datasource and the drivers opened for it with other credentials.
pub fn unregister(name: &str) {
    let mut registry = registry().lock().unwrap();
    registry.credentials.retain(|(n, _, _), _| n != name);
    registry.entries.remove(name);
}

/// The driver of a datasource, `None` when no datasource has that name.
pub fn get(name: &str) -> Option<Arc<dyn DbDriver>> {
    registry().lock().unwrap().entries.get(name).map(|entry| entry.driver.clone())
}

/// The settings a datasource was registered with, `None` when no datasource has that name.
pub fn config(name: &str) -> Option<DatasourceConfig> {
    registry().lock().unwrap().entries.get(name).map(|entry| entry.config.clone())
}

/// A driver for a datasource that connects as `username` with `password`, as the `username` and
/// `password` options of `queryExecute()` ask. The driver is opened with one connection on first
/// use and kept for later calls with the same credentials.
///
/// `Ok(None)` when no datasource has that name.
///
/// # Errors
///
/// Fails with the driver's message when it cannot be opened.
#[cfg(feature = "bif-datasource")]
pub fn get_with_credentials(name: &str, username: &str, password: &str) -> Result<Option<Arc<dyn DbDriver>>, String> {
    let key = (name.to_string(), username.to_string(), password.to_string());
    let config = {
        let registry = registry().lock().unwrap();
        if let Some(driver) = registry.credentials.get(&key) {
            return Ok(Some(driver.clone()));
        }
        match registry.entries.get(name) {
            Some(entry) => entry.config.clone(),
            None => return Ok(None),
        }
    };
    let config = DatasourceConfig { username: username.to_string(), password: password.to_string(), max_connections: 1, ..config };
    let driver = super::drivers::create(&config)?;
    registry().lock().unwrap().credentials.insert(key, driver.clone());
    Ok(Some(driver))
}

/// The names of the registered datasources, in alphabetical order.
pub fn names() -> Vec<String> {
    let mut names: Vec<String> = registry().lock().unwrap().entries.keys().cloned().collect();
    names.sort();
    names
}
