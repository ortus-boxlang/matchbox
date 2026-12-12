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
//!
//! The runtime announces BoxLang's lifecycle events to interceptors (`boxRegisterInterceptor()`, a
//! module's `interceptors`): `onConfigurationLoad` when the services start, `onRuntimeStart` once the
//! modules are loaded and before the program runs ([`announce_runtime_start`]), and `onRuntimeShutdown`
//! when the program has ended and before the modules unload ([`announce_runtime_shutdown`]).

use crate::types::{BxValue, BxVM};
use std::{cell::RefCell, path::Path};

/// The lifecycle events of the runtime, in the order they are announced.
pub const EVENTS: [&str; 3] = ["onConfigurationLoad", "onRuntimeStart", "onRuntimeShutdown"];

/// Makes the lifecycle events known to the interceptor service, so listeners can register for them. A host
/// that loads modules calls this before it does, because their interceptors register while they load.
pub fn register_events(vm: &mut dyn BxVM) {
    let _ = vm.append_interception_points(EVENTS.iter().map(|name| (*name).to_string()).collect());
}

/// Announces `event` with the given fields, when something listens for it.
fn announce_event(vm: &mut dyn BxVM, event: &str, fields: Vec<(&str, BxValue)>) -> Result<(), String> {
    if !vm.has_interceptors(event) {
        return Ok(());
    }
    let data = vm.struct_new();
    for (key, value) in fields {
        vm.struct_set(data, key, value);
    }
    vm.announce(event, BxValue::new_ptr(data))
}

/// Announces `onRuntimeStart`: the services run and the modules are loaded, the program has not
/// started. A host that loads modules calls this between the two.
///
/// # Errors
///
/// Fails when a listener throws.
pub fn announce_runtime_start(vm: &mut dyn BxVM) -> Result<(), String> {
    announce_event(vm, "onRuntimeStart", Vec::new())
}

/// Announces `onRuntimeShutdown` with `runtime` (the `boxRuntime` object, when the host has one) and
/// `force`: the program has ended, the modules have not unloaded yet.
///
/// # Errors
///
/// Fails when a listener throws.
pub fn announce_runtime_shutdown(vm: &mut dyn BxVM, force: bool) -> Result<(), String> {
    if !vm.has_interceptors("onRuntimeShutdown") {
        return Ok(());
    }
    let mut fields = Vec::new();
    if let Ok(runtime) = vm.box_runtime() {
        fields.push(("runtime", runtime));
    }
    fields.push(("force", BxValue::new_bool(force)));
    announce_event(vm, "onRuntimeShutdown", fields)
}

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

    /// Whether the service shuts down before the others, which then shut down in the reverse of their
    /// start order. BoxLang ends its applications first.
    fn shuts_down_first(&self) -> bool {
        false
    }
}

/// The application service: ends the applications that are still running when the runtime goes down,
/// as BoxLang's `ApplicationService.onShutdown` does, so their `onApplicationEnd` side (their caches)
/// runs even when the program did not end them.
struct ApplicationService;

impl Service for ApplicationService {
    fn name(&self) -> &'static str {
        "application"
    }

    fn on_shutdown(&mut self, vm: &mut dyn BxVM, _force: bool) -> Result<(), String> {
        crate::bifs::cache::end_running_applications(vm)
    }

    fn shuts_down_first(&self) -> bool {
        true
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

/// Loads the scheduler's script code into a VM: what a host with a compiler provides to the scheduler
/// service. The code defines `__bxSchedulerBoot` and `__bxSchedulerShutdownAll`.
pub type BootLoader = fn(&mut dyn BxVM) -> Result<(), String>;

thread_local! {
    /// The boot loader of this thread's host, when it has a compiler.
    static BOOT_LOADER: RefCell<Option<BootLoader>> = const { RefCell::new(None) };
}

thread_local! {
    /// The compiled scheduler code of a host that has no compiler (a native binary), until it is loaded.
    static BOOT_CHUNK: RefCell<Option<crate::vm::chunk::Chunk>> = const { RefCell::new(None) };
}

/// Tells the scheduler service how to load the scheduler's script code. A host with a compiler (the
/// command line) calls this before [`start`]; without it or a [boot chunk](set_boot_chunk) the service
/// has no way to start persisted tasks.
pub fn set_boot_loader(loader: BootLoader) {
    BOOT_LOADER.with(|l| *l.borrow_mut() = Some(loader));
}

/// Hands the service the compiled scheduler code, for a host that cannot compile it (a native binary
/// carries it from build time). Call it before [`start`].
pub fn set_boot_chunk(chunk: crate::vm::chunk::Chunk) {
    BOOT_CHUNK.with(|c| *c.borrow_mut() = Some(chunk));
}

/// Loads the scheduler's script code with the host's loader, or from the boot chunk. `None` when the
/// host has neither.
fn load_scheduler_code(vm: &mut dyn BxVM) -> Option<Result<(), String>> {
    if let Some(loader) = BOOT_LOADER.with(|l| *l.borrow()) {
        return Some(loader(vm));
    }
    let chunk = BOOT_CHUNK.with(|c| c.borrow_mut().take())?;
    Some(vm.interpret_chunk(chunk).map(|_| ()))
}

/// The script functions the services call. A host compiles (or a native binary carries) the prelude code
/// these need, and nothing else of the prelude.
pub const SCRIPT_ROOTS: [&str; 3] = ["__bxSchedulerBoot", "__bxSchedulerShutdownAll", "__bxClusterProbe"];

thread_local! {
    /// Whether the services' script code is loaded into this thread's VM.
    static CODE_LOADED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Loads the services' script code once. `None` when the host cannot provide it.
fn ensure_script_code(vm: &mut dyn BxVM) -> Option<Result<(), String>> {
    if CODE_LOADED.with(|c| c.get()) {
        return Some(Ok(()));
    }
    let loaded = load_scheduler_code(vm)?;
    if loaded.is_ok() {
        CODE_LOADED.with(|c| c.set(true));
    }
    Some(loaded)
}

/// Registers what runs when the program ends while task fibers still run (the VM would wait for them
/// forever): the cluster node leaves and the schedulers the service started shut down.
fn register_end_hook(vm: &mut dyn BxVM) {
    vm.set_main_end_hook(|vm| {
        crate::bifs::scheduler::set_cluster_service_up(false);
        let _ = shutdown_booted_schedulers(vm, false);
    });
}

/// The cluster service: with `cluster.enabled` it proves the coordination cache at startup, failing loudly
/// as BoxLang's does, and keeps the node in the cluster from startup to shutdown. The node record is
/// published while the service is up and withdrawn when it ends.
struct ClusterService;

impl Service for ClusterService {
    fn name(&self) -> &'static str {
        "cluster"
    }

    fn on_startup(&mut self, vm: &mut dyn BxVM) -> Result<(), String> {
        let Some((node, name, cache, mode, key)) = crate::bifs::scheduler::cluster_service_info() else {
            return Ok(());
        };
        crate::bifs::scheduler::log_line(
            "information",
            &format!("+ Cluster service [cluster] starting as node [{node}] in cluster [{name}], cache [{cache}], mode [{mode}]"),
        );
        match ensure_script_code(vm) {
            Some(loaded) => loaded?,
            None => return Ok(()),
        }
        // Fail at startup, not on the first claim: the cache has to exist and work.
        let function = vm.get_global_value("__bxClusterProbe").ok_or("__bxClusterProbe is not loaded")?;
        let chunk = vm.current_chunk().unwrap_or_default();
        let args = vec![BxValue::new_ptr(vm.string_new(cache)), BxValue::new_ptr(vm.string_new(key))];
        vm.call_function_by_value(&function, args, chunk)?;
        crate::bifs::scheduler::set_cluster_service_up(true);
        register_end_hook(vm);
        Ok(())
    }

    fn on_shutdown(&mut self, _vm: &mut dyn BxVM, _force: bool) -> Result<(), String> {
        // The node loop withdraws the record when it sees the service is down.
        crate::bifs::scheduler::set_cluster_service_up(false);
        Ok(())
    }
}

/// The scheduler service: reads the `scheduler`, `cluster` and `security` settings, starts the
/// scheduler classes of `scheduler.schedulers` and the persisted tasks when the runtime starts, and
/// shuts the schedulers down when it ends.
///
/// It is always registered. Whether there is anything to start is decided when the runtime starts,
/// because tasks can be added at any time (`bx:schedule`, a module, another process).
struct SchedulerService;

thread_local! {
    /// Whether this thread's scheduler service started schedulers, which it then shuts down.
    static BOOTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Shuts the schedulers the service started down, once: when the program ends while their tasks still
/// run (the VM would otherwise wait for them forever), or when the runtime shuts down.
fn shutdown_booted_schedulers(vm: &mut dyn BxVM, force: bool) -> Result<(), String> {
    if !BOOTED.with(|b| b.replace(false)) {
        return Ok(());
    }
    let ended = call_global(vm, "__bxSchedulerShutdownAll", vec![BxValue::new_bool(force)]);
    crate::bifs::scheduler::set_ended(true);
    ended
}

impl Service for SchedulerService {
    fn name(&self) -> &'static str {
        "scheduler"
    }

    fn on_configuration_load(&mut self, config: &ServiceConfig) -> Result<(), String> {
        crate::bifs::scheduler::configure(config.raw, config.home)
    }

    fn on_startup(&mut self, vm: &mut dyn BxVM) -> Result<(), String> {
        if !crate::bifs::scheduler::has_startup_work_or_watch() {
            return Ok(());
        }
        match ensure_script_code(vm) {
            Some(loaded) => loaded?,
            None => return Ok(()),
        }
        crate::bifs::scheduler::set_ended(false);
        BOOTED.with(|b| b.set(true));
        register_end_hook(vm);
        call_global(vm, "__bxSchedulerBoot", Vec::new())
    }

    fn on_shutdown(&mut self, vm: &mut dyn BxVM, force: bool) -> Result<(), String> {
        shutdown_booted_schedulers(vm, force)
    }
}

/// Calls the script function `name` of the VM's globals.
fn call_global(vm: &mut dyn BxVM, name: &str, args: Vec<BxValue>) -> Result<(), String> {
    let function = vm.get_global_value(name).ok_or_else(|| format!("{name} is not loaded"))?;
    let chunk = vm.current_chunk().unwrap_or_default();
    vm.call_function_by_value(&function, args, chunk).map(|_| ())
}

/// The services of a runtime, in start order.
pub struct Runtime {
    /// The core services, in BoxLang's start order.
    services: Vec<Box<dyn Service>>,
    /// Whether [`Runtime::start`] ran and [`Runtime::shutdown`] has not.
    started: bool,
    /// The merged configuration [`Runtime::configure`] was given, announced as `onConfigurationLoad`.
    config: Option<serde_json::Value>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    /// A runtime with the core services, in BoxLang's start order: application, cache, cluster, scheduler.
    pub fn new() -> Self {
        Self {
            services: vec![Box::new(ApplicationService), Box::new(CacheService), Box::new(ClusterService), Box::new(SchedulerService)],
            started: false,
            config: None,
        }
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
        self.config = Some(config.raw.clone());
        Ok(())
    }

    /// Starts every service, in order, after announcing `onConfigurationLoad` (only listeners
    /// registered before this point hear it). Does nothing when the runtime already started.
    ///
    /// # Errors
    ///
    /// Fails with the first service's message, naming the service. Services that started stay started.
    pub fn start(&mut self, vm: &mut dyn BxVM) -> Result<(), String> {
        if self.started {
            return Ok(());
        }
        self.started = true;
        register_events(vm);
        if let Some(config) = self.config.clone() {
            let config = crate::bifs::json::json_to_bx(vm, config);
            announce_event(vm, "onConfigurationLoad", vec![("config", config)])?;
        }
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
        // The services that shut down first (applications), then the others in the reverse of their start order.
        let order: Vec<usize> = (0..self.services.len())
            .filter(|&i| self.services[i].shuts_down_first())
            .chain((0..self.services.len()).rev().filter(|&i| !self.services[i].shuts_down_first()))
            .collect();
        for index in order {
            let service = &mut self.services[index];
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

/// The merged configuration of the process, as the last [`configure`] call received it, for a thread that
/// hosts services of its own (the server's scheduler thread) and configures them from the same settings.
static PROCESS_CONFIG: std::sync::Mutex<Option<(serde_json::Value, std::path::PathBuf)>> = std::sync::Mutex::new(None);

/// The merged configuration and the MatchBox home the process was configured with, `None` before [`configure`].
pub fn process_config() -> Option<(serde_json::Value, std::path::PathBuf)> {
    PROCESS_CONFIG.lock().ok().and_then(|config| config.clone())
}

/// Configures the services of this thread's runtime from the merged configuration, and remembers it for
/// [`process_config`].
///
/// # Errors
///
/// See [`Runtime::configure`].
pub fn configure(config: &ServiceConfig) -> Result<(), String> {
    if let Ok(mut stored) = PROCESS_CONFIG.lock() {
        *stored = Some((config.raw.clone(), config.home.to_path_buf()));
    }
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

    /// The core services start in BoxLang's order: application, cache, cluster, scheduler.
    #[test]
    fn the_core_services_start_in_boxlangs_order() {
        assert_eq!(Runtime::new().service_names(), vec!["application", "cache", "cluster", "scheduler"]);
    }

    /// Services configure and start in order, and shut down in the reverse order, every one even when one fails.
    #[test]
    fn services_stop_in_reverse_order_and_one_failure_does_not_stop_the_rest() {
        let log = std::rc::Rc::new(RefCell::new(Vec::new()));
        let probe = |name, fail_on_shutdown| Box::new(Probe { name, log: log.clone(), fail_on_shutdown }) as Box<dyn Service>;
        let mut runtime = Runtime { services: vec![probe("a", false), probe("b", true), probe("c", false)], started: false, config: None };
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
        let mut runtime = Runtime { services: vec![Box::new(Probe { name: "a", log: log.clone(), fail_on_shutdown: false })], started: false, config: None };
        let mut vm = crate::vm::VM::new();
        runtime.shutdown(&mut vm, false).unwrap();
        runtime.start(&mut vm).unwrap();
        runtime.start(&mut vm).unwrap();
        runtime.shutdown(&mut vm, false).unwrap();
        runtime.shutdown(&mut vm, false).unwrap();
        assert_eq!(*log.borrow(), vec!["a start", "a shutdown force=false"]);
    }
}
