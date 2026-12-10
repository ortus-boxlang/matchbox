//! The runtime's services and their lifecycle, as BoxLang's `BoxRuntime` runs them.
//!
//! A [`Service`] is a part of the runtime that is configured when the layered configuration is
//! known, started once the runtime is up, and shut down when it ends. The [`Runtime`] owns the
//! services, starts them in a fixed order and stops them in the reverse order, so a host (the
//! command line, the server, a native binary) does not call each subsystem by hand.
//!
//! The order follows BoxLang: the cache service comes before the scheduler service. Services that
//! modules register (BoxLang's global services) start after the core ones and stop before them.
//!
//! Each host calls [`configure`], [`start`] and [`shutdown`] on the runtime of its thread.

use crate::types::BxVM;
use std::{cell::RefCell, path::Path};

/// The merged configuration that services read their settings from.
pub struct ServiceConfig<'a> {
    /// The merged `boxlang.json` of all configuration tiers.
    pub raw: &'a serde_json::Value,
    /// The MatchBox home.
    pub home: &'a Path,
}

/// A part of the runtime with a lifecycle: configured, started and shut down.
///
/// Every step has a default that does nothing, so a service implements the steps it needs.
pub trait Service {
    /// The name of the service, such as `cache` or `scheduler`.
    fn name(&self) -> &'static str;

    /// Reads the settings of the service from the merged configuration. Called once, before any
    /// service starts.
    ///
    /// # Errors
    ///
    /// Fails with the message of a setting the service cannot accept.
    fn on_configuration_load(&mut self, _config: &ServiceConfig) -> Result<(), String> {
        Ok(())
    }

    /// Starts the service. Called once, after every service is configured.
    ///
    /// # Errors
    ///
    /// Fails when the service cannot start.
    fn on_startup(&mut self, _vm: &mut dyn BxVM) -> Result<(), String> {
        Ok(())
    }

    /// Shuts the service down. `force` skips the grace period a service would otherwise give running work.
    ///
    /// # Errors
    ///
    /// Fails when the service cannot shut down cleanly. The other services still shut down.
    fn on_shutdown(&mut self, _vm: &mut dyn BxVM, _force: bool) -> Result<(), String> {
        Ok(())
    }
}

/// The cache service: reads the `caches` setting, and announces its end when the runtime ends.
struct CacheService;

impl Service for CacheService {
    fn name(&self) -> &'static str {
        "cache"
    }

    fn on_configuration_load(&mut self, config: &ServiceConfig) -> Result<(), String> {
        crate::bifs::cache::set_configured_caches(config.raw)
    }

    fn on_shutdown(&mut self, vm: &mut dyn BxVM, _force: bool) -> Result<(), String> {
        crate::bifs::cache::service_shutdown(vm)
    }
}

/// The scheduler service: reads the `scheduler`, `cluster` and `security` settings.
struct SchedulerService;

impl Service for SchedulerService {
    fn name(&self) -> &'static str {
        "scheduler"
    }

    fn on_configuration_load(&mut self, config: &ServiceConfig) -> Result<(), String> {
        crate::bifs::scheduler::configure(config.raw, config.home)
    }
}

/// The services of a runtime, in start order.
pub struct Runtime {
    /// The core services, in BoxLang's start order.
    services: Vec<Box<dyn Service>>,
    /// Whether [`Runtime::start`] ran and [`Runtime::shutdown`] has not.
    started: bool,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    /// A runtime with the core services: cache, then scheduler.
    pub fn new() -> Self {
        Self { services: vec![Box::new(CacheService), Box::new(SchedulerService)], started: false }
    }

    /// The names of the services, in start order.
    pub fn service_names(&self) -> Vec<&'static str> {
        self.services.iter().map(|service| service.name()).collect()
    }

    /// Hands the merged configuration to every service, in start order.
    ///
    /// # Errors
    ///
    /// Fails with the first service's message, naming the service.
    pub fn configure(&mut self, config: &ServiceConfig) -> Result<(), String> {
        for service in &mut self.services {
            service.on_configuration_load(config).map_err(|e| format!("{} service: {e}", service.name()))?;
        }
        Ok(())
    }

    /// Starts every service, in order. Does nothing when the runtime already started.
    ///
    /// # Errors
    ///
    /// Fails with the first service's message, naming the service. Services that started stay started.
    pub fn start(&mut self, vm: &mut dyn BxVM) -> Result<(), String> {
        if self.started {
            return Ok(());
        }
        self.started = true;
        for service in &mut self.services {
            service.on_startup(vm).map_err(|e| format!("{} service: {e}", service.name()))?;
        }
        Ok(())
    }

    /// Shuts every service down, in reverse start order. Does nothing when the runtime never
    /// started or already shut down. Every service gets its turn even when one fails.
    ///
    /// # Errors
    ///
    /// Fails with the first failure, naming the service.
    pub fn shutdown(&mut self, vm: &mut dyn BxVM, force: bool) -> Result<(), String> {
        if !self.started {
            return Ok(());
        }
        self.started = false;
        let mut first = None;
        for service in self.services.iter_mut().rev() {
            if let Err(e) = service.on_shutdown(vm, force) {
                first.get_or_insert(format!("{} service: {e}", service.name()));
            }
        }
        first.map_or(Ok(()), Err)
    }
}

thread_local! {
    /// The runtime of this process's main thread. Scheduler and cache state are per thread too.
    static RUNTIME: RefCell<Runtime> = RefCell::new(Runtime::new());
}

/// Configures the services of this thread's runtime from the merged configuration.
///
/// # Errors
///
/// See [`Runtime::configure`].
pub fn configure(config: &ServiceConfig) -> Result<(), String> {
    RUNTIME.with(|runtime| runtime.borrow_mut().configure(config))
}

/// Starts the services of this thread's runtime.
///
/// # Errors
///
/// See [`Runtime::start`].
pub fn start(vm: &mut dyn BxVM) -> Result<(), String> {
    RUNTIME.with(|runtime| runtime.borrow_mut().start(vm))
}

/// Shuts the services of this thread's runtime down.
///
/// # Errors
///
/// See [`Runtime::shutdown`].
pub fn shutdown(vm: &mut dyn BxVM, force: bool) -> Result<(), String> {
    RUNTIME.with(|runtime| runtime.borrow_mut().shutdown(vm, force))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A service that records the steps it ran.
    struct Probe {
        name: &'static str,
        log: std::rc::Rc<RefCell<Vec<String>>>,
        fail_on_shutdown: bool,
    }

    impl Service for Probe {
        fn name(&self) -> &'static str {
            self.name
        }
        fn on_configuration_load(&mut self, _: &ServiceConfig) -> Result<(), String> {
            self.log.borrow_mut().push(format!("{} configure", self.name));
            Ok(())
        }
        fn on_startup(&mut self, _: &mut dyn BxVM) -> Result<(), String> {
            self.log.borrow_mut().push(format!("{} start", self.name));
            Ok(())
        }
        fn on_shutdown(&mut self, _: &mut dyn BxVM, force: bool) -> Result<(), String> {
            self.log.borrow_mut().push(format!("{} shutdown force={force}", self.name));
            if self.fail_on_shutdown { Err("broke".to_string()) } else { Ok(()) }
        }
    }

    /// The core services are the cache, then the scheduler.
    #[test]
    fn the_core_services_start_in_boxlangs_order() {
        assert_eq!(Runtime::new().service_names(), vec!["cache", "scheduler"]);
    }

    /// Services configure and start in order, and shut down in the reverse order, every one even when one fails.
    #[test]
    fn services_stop_in_reverse_order_and_one_failure_does_not_stop_the_rest() {
        let log = std::rc::Rc::new(RefCell::new(Vec::new()));
        let probe = |name, fail_on_shutdown| Box::new(Probe { name, log: log.clone(), fail_on_shutdown }) as Box<dyn Service>;
        let mut runtime = Runtime { services: vec![probe("a", false), probe("b", true), probe("c", false)], started: false };
        let value = serde_json::json!({});
        let mut vm = crate::vm::VM::new();
        runtime.configure(&ServiceConfig { raw: &value, home: Path::new(".") }).unwrap();
        runtime.start(&mut vm).unwrap();
        let ended = runtime.shutdown(&mut vm, true);
        assert_eq!(ended, Err("b service: broke".to_string()));
        assert_eq!(
            *log.borrow(),
            vec![
                "a configure", "b configure", "c configure", "a start", "b start", "c start",
                "c shutdown force=true", "b shutdown force=true", "a shutdown force=true",
            ]
        );
    }

    /// Starting twice starts once, and shutting down a runtime that never started does nothing.
    #[test]
    fn start_and_shutdown_run_once() {
        let log = std::rc::Rc::new(RefCell::new(Vec::new()));
        let mut runtime = Runtime { services: vec![Box::new(Probe { name: "a", log: log.clone(), fail_on_shutdown: false })], started: false };
        let mut vm = crate::vm::VM::new();
        runtime.shutdown(&mut vm, false).unwrap();
        runtime.start(&mut vm).unwrap();
        runtime.start(&mut vm).unwrap();
        runtime.shutdown(&mut vm, false).unwrap();
        runtime.shutdown(&mut vm, false).unwrap();
        assert_eq!(*log.borrow(), vec!["a start", "a shutdown force=false"]);
    }
}
