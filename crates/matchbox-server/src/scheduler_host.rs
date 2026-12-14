//! The server's scheduler service: one VM on its own thread that runs the scheduler.
//!
//! A server runs one VM per application, and each only runs while a request is being served, so the
//! tasks of a scheduler would stall between requests. The scheduler service therefore gets a VM and a
//! thread of its own. It starts the persisted tasks and the schedulers of `scheduler.schedulers`, watches
//! the tasks file when `scheduler.reloadOnChange` is on, and shuts them down when the server stops.
//! Tasks there see what the processes share (the cache, datasources, files), not the variables of an
//! application's VM. A `bx:schedule` call made while serving a request is sent here as text and answered
//! here (`__bxSchedulerServe`), so there is one scheduler for the whole server.

use matchbox_compiler::{compile_with_treeshaking, parser};
use matchbox_vm::{services, types::BxNativeFunction, vm::VM};
use std::thread::JoinHandle;

/// The program the scheduler thread runs: it waits until the server stops. While it waits the VM runs
/// the task fibers; when it ends the services shut down.
const HOST_PROGRAM: &str = "while ( !__bxSchedulerStopped() ) { __bxSchedulerServe(); sleep( 20 ); }\n__bxSchedulerShutdownAll( false );\n";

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
        // Open the way for `bx:schedule` calls now, before the thread has compiled and started anything: a request
        // that comes early waits for the scheduler instead of running the tag in its own VM.
        let inbox = matchbox_vm::bifs::scheduler::open_remote_calls();
        let thread = std::thread::Builder::new()
            .name("matchbox-scheduler-service".into())
            .stack_size(crate::VM_THREAD_STACK_SIZE)
            .spawn(move || {
                if let Err(error) = host_main(inbox) {
                    eprintln!("[matchbox] scheduler service stopped: {error:#}");
                }
            })?;
        Ok(Self { thread: Some(thread) })
    }

    /// Asks the scheduler thread to stop and waits for it: running tasks get the shutdown grace period.
    pub(crate) fn stop(mut self) {
        matchbox_vm::bifs::scheduler::request_stop();
        if let Some(thread) = self.thread.take() {
            // The thread parks until the server stops when it has nothing to run.
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

/// The scheduler thread: configures the services, starts them, and keeps them until the server stops.
///
/// The services end with the server and not before: they include the cache service, whose shutdown
/// removes every cache, and the caches are shared by every worker VM of the server. So the thread
/// never shuts them down on its own, not when it has no work and not when its VM fails; it waits for
/// [`SchedulerHost::stop`] first.
fn host_main(inbox: matchbox_vm::bifs::scheduler::RemoteInbox) -> anyhow::Result<()> {
    // A task that runs a template (`path` and `file` in the tasks file) includes it with the same functions a program
    // run from source has, so it resolves the path with the one resolver and can include more templates.
    let mut bifs = std::collections::HashMap::new();
    bifs.insert("__bxinclude".to_string(), matchbox_compiler::include::include_bif as BxNativeFunction);
    bifs.insert("__bxIncludeTemplate".to_string(), matchbox_compiler::include::include_disk_template_bif as BxNativeFunction);
    let mut vm = VM::new_with_bifs(bifs, std::collections::HashMap::new());
    if let Some((raw, home)) = services::process_config() {
        services::configure(&services::ServiceConfig { raw: &raw, home: &home }).map_err(anyhow::Error::msg)?;
    }
    // The server has a compiler, but the service loads the same compiled chunk a native binary carries.
    let keep = services::SCRIPT_ROOTS.iter().map(|root| (*root).to_string()).collect();
    services::set_boot_chunk(compile_with_treeshaking("scheduler-boot", &[], "", keep, false, false, false, &[])?);
    // Requests send their `bx:schedule` calls here, so this thread always runs its loop: a call can come at any time.
    inbox.serve();
    services::start(&mut vm).map_err(anyhow::Error::msg)?;
    let ran = parser::parse(HOST_PROGRAM, Some("scheduler-service"))
        .map_err(anyhow::Error::from)
        .and_then(|ast| compile_with_treeshaking("scheduler-service", &ast, HOST_PROGRAM, Vec::new(), false, false, false, &[]))
        .and_then(|chunk| vm.interpret(chunk).map(|_| ()));
    // The loop ended (the server stops, or the VM failed): calls that come now are refused, not left waiting.
    matchbox_vm::bifs::scheduler::stop_serving_remote_calls();
    while !matchbox_vm::bifs::scheduler::stop_requested() {
        std::thread::park();
    }
    let stopped = services::shutdown(&mut vm, false).map_err(anyhow::Error::msg);
    ran?;
    stopped
}
