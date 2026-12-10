//! The server's scheduler service: one VM on its own thread that runs the scheduler.
//!
//! A server runs one VM per application, and each only runs while a request is being served, so the
//! tasks of a scheduler would stall between requests. The scheduler service therefore gets a VM and a
//! thread of its own. It starts the persisted tasks and the schedulers of `scheduler.schedulers`, watches
//! the tasks file when `scheduler.reloadOnChange` is on, and shuts them down when the server stops.
//! Tasks there see what the processes share (the cache, datasources, files), not the variables of an
//! application's VM.

use matchbox_compiler::{compile_with_treeshaking, parser};
use matchbox_vm::{services, vm::VM};
use std::thread::JoinHandle;

/// The program the scheduler thread runs: it waits until the server stops. While it waits the VM runs
/// the task fibers; when it ends the services shut down.
const HOST_PROGRAM: &str = "while ( !__bxSchedulerStopped() ) { sleep( 100 ); }\n";

/// The running scheduler thread of a server.
pub(crate) struct SchedulerHost {
    /// The thread, until [`SchedulerHost::stop`] joins it.
    thread: Option<JoinHandle<()>>,
}

impl SchedulerHost {
    /// Starts the scheduler thread. The thread configures the services from the process configuration
    /// ([`services::process_config`]); without one the services keep their defaults.
    ///
    /// # Errors
    ///
    /// Fails when the thread cannot be spawned. A scheduler that cannot start is logged and does not stop the server.
    pub(crate) fn start() -> anyhow::Result<Self> {
        let thread = std::thread::Builder::new()
            .name("matchbox-scheduler-service".into())
            .stack_size(crate::VM_THREAD_STACK_SIZE)
            .spawn(|| {
                if let Err(error) = host_main() {
                    eprintln!("[matchbox] scheduler service stopped: {error:#}");
                }
            })?;
        Ok(Self { thread: Some(thread) })
    }

    /// Asks the scheduler thread to stop and waits for it: running tasks get the shutdown grace period.
    pub(crate) fn stop(mut self) {
        matchbox_vm::bifs::scheduler::request_stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The scheduler thread: configures the services, starts them, and runs the VM until the server stops.
fn host_main() -> anyhow::Result<()> {
    let mut vm = VM::new();
    if let Some((raw, home)) = services::process_config() {
        services::configure(&services::ServiceConfig { raw: &raw, home: &home }).map_err(anyhow::Error::msg)?;
    }
    // The server has a compiler, but the service loads the same compiled chunk a native binary carries.
    let keep = vec!["__bxSchedulerBoot".to_string(), "__bxSchedulerShutdownAll".to_string()];
    services::set_boot_chunk(compile_with_treeshaking("scheduler-boot", &[], "", keep, false, false, false, &[])?);
    services::start(&mut vm).map_err(anyhow::Error::msg)?;
    // Nothing to run (no tasks, no schedulers, no watched file): the thread has no work to wait for.
    if !matchbox_vm::bifs::scheduler::has_startup_work_or_watch() {
        return services::shutdown(&mut vm, false).map_err(anyhow::Error::msg);
    }
    let ast = parser::parse(HOST_PROGRAM, Some("scheduler-service"))?;
    let chunk = compile_with_treeshaking("scheduler-service", &ast, HOST_PROGRAM, Vec::new(), false, false, false, &[])?;
    let ran = vm.interpret(chunk).map(|_| ());
    let stopped = services::shutdown(&mut vm, false).map_err(anyhow::Error::msg);
    ran?;
    stopped
}
