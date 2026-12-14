# Scheduler parity

Status: design, no code. Goal: a BoxLang 1.20 scheduler (`Scheduler.bx`, the `ScheduledTask` DSL, the `scheduler*` BIFs, `bx:schedule`, `matchbox schedule`) that behaves the same on MatchBox, with BoxLang as the oracle.

## Decisions

1. **Parity first.** BoxLang defines the behavior. When it looks wrong, fix BoxLang first (own ticket and PR), then match it. The JVM scheduler fixes are merged (BoxLang PRs 730 to 740), so the oracle is stable.
2. **Fibers on every runtime.** One driver, the VM's cooperative fibers (`wait_until`), so a scheduler works the same on native, WebAssembly, ESP32 and Lambda. Tasks share the VM's state, as in BoxLang, and take turns: a task that never yields delays the others (see Concurrency). Threads on native can be added later behind the same driver trait if someone needs parallel tasks.
3. **Time zones: `chrono-tz`**, behind a feature so ESP32 and size-sensitive builds can leave the database out (then only UTC and fixed offsets work, and a named zone fails with a clear error).
4. **Cron: a port of BoxLang's parser**, not a crate, so the accepted syntax, the next-run results and the error messages are the same.
5. **Clustering** (`onOneServer`, `TaskClusterClaim`, heartbeat) is built on the cache, which now exists (`JDBCStore` or any shared store as the claim table). It goes last.

## What exists today

- `Executor*` BIFs only track names (`io-tasks`, `cpu-tasks`, `scheduled-tasks`) and run nothing.
- `Future*` and `AsyncAll` BIFs, fibers with `wait_until`, and a `schedulePump` host hook for the browser.
- `chrono` in the VM crate. No scheduler, no cron parser, no time zone database, no `matchbox schedule`.

## Concurrency: why fibers

| | Fibers (chosen) | Threads on native, fibers elsewhere |
| --- | --- | --- |
| Runtimes | all of them, one code path | native only, plus a second path for the rest |
| State | tasks see the same variables, like BoxLang | each thread needs its own VM, so state is copied or shared through the cache |
| Parallel tasks | no: tasks take turns | yes |
| Long task | blocks the others until it yields or ends | does not block |
| Parity risk | low | higher: copied state changes what a script can see |

A task yields at every `sleep()`, HTTP call, query and future wait, so ordinary tasks do not starve each other. A pure CPU loop does.

## API shape (what a user sees)

```
matchbox schedule ./Scheduler.bx      # blocks, Ctrl+C shuts down gracefully, exit 1 on failure
matchbox schedule --report            # the report BoxLang prints
```

- **Scheduler class**: `configure()`, `task( "x" )`, `onStartup`, `onShutdown`, `beforeAnyTask`, `afterAnyTask`, `onAnyTaskSuccess`, `onAnyTaskError`, `setTimezone`, `setShutdownTimeout`, `getTaskStats`, `hasStarted`, `startup`, `shutdown`, `restart`.
- **`ScheduledTask` DSL** (183 public members in BoxLang, all of them): `call`, `every*`, `everyDayAt`, `everyWeekOn`, `everyMonthOn`, `everyYearOn`, `on<Weekday>s`, `onWeekdays`, `onWeekends`, `onFirst/LastBusinessDayOfTheMonth`, `delay`, `spacedDelay`, `between`, `startOn`, `endOn`, `cron`, `when`, `before`, `after`, `onSuccess`, `onFailure`, `withNoOverlaps`, `onOneServer`, `setTimezone`, `setMeta`, `useExecutor`, `enable`, `disable`, `run`, `getStats`, `isConstrained`, `getLastResult`, and the `in*` unit setters.
- **BIFs**: `schedulerNew`, `schedulerGet`, `schedulerGetAll`, `schedulerList`, `schedulerStart`, `schedulerRestart`, `schedulerShutdown`, `schedulerStats`, and `executorGet( "scheduled-tasks" ).newTask( ... )` really running tasks.
- **Component**: `bx:schedule` with the actions and attributes of BoxLang's `Schedule` component.
- **Errors and validations**: the same names, messages and exception types as BoxLang (windows, delay units, leap-day `everyYearOn`, name and callable checks).

## Rust shape

A new module `crates/matchbox-vm/src/scheduler/`, VM-free like the cache so it can be tested with a fake clock. The VM glue (`bifs/scheduler.rs`) does what `bifs/cache.rs` does for the cache.

| File | Holds |
| --- | --- |
| `time.rs` | `TimeUnit`, `Duration` arithmetic, `ZoneId` (UTC, fixed offsets, `chrono-tz` names), the clock trait `Clock { now() }` |
| `cron.rs` | port of BoxLang's cron parser and `next( after, zone )` |
| `task.rs` | `TaskSpec` (everything the DSL sets), `TaskState`, `TaskStats`, `next_run( spec, state, now )`, constraints (`between`, `startOn`, `endOn`, weekdays, business days, `when`), validations |
| `scheduler.rs` | `SchedulerCore<T>`: tasks by name, lifecycle (`startup`, `shutdown( grace )`, `restart`), hooks, stats. Generic over a task payload `T` the way the cache is generic over `V` |
| `driver.rs` | `trait Driver { fn next_wake( &self ) ; fn run_due( &mut self, now ) }`: the fiber driver asks the core what is due, spawns a fiber per run, and parks on `wait_until( next wake )` |
| `cluster.rs` | `ClusterClaim` over a cache: claim, heartbeat, release |

The core never reads the clock or starts a fiber: time is a parameter and a due list is the output, so every rule is a plain unit test.

## Oracle

Same harness as the cache: `tests/scheduler_oracle/{cases,expected}` with scripts that print deterministic lines (`nextRun` for a fixed `now` through a test hook, stats, validation errors, DSL return values, lifecycle order), recorded from BoxLang 1.20 and diffed against MatchBox by `oracle.py` and a `cargo test`. Time dependent behavior (a task that runs twice in a second) uses short real timeouts like cache case 22, never counts that depend on timing.

## Tasks

| # | Task | Output |
| --- | --- | --- |
| S0 | Oracle harness and the first cases (done) | `tests/scheduler_oracle` with three cases, driven by `tests/cache_oracle/oracle.py` through `ORACLE_ROOT`, `cargo test --test scheduler_oracle_tests` with a `pending.txt` ratchet |
| S1 | Time core (done) | `time.rs`: `TimeUnit`, `validate_time`, `ZoneId`, `Clock`; `timezones` feature (`chrono-tz`), on by default, in the `js` feature, off for ESP32 |
| S2 | Cron (done) | `cron.rs`, a port of `CronExpression`, tested against 189 results BoxLang's own class wrote (`tests/scheduler_oracle/cron_fixture.txt`, made by `gen_cron_fixture.bxs`) |
| S3 | Task engine | `task.rs`, in five steps S3a to S3e (see "S3: the task engine") |
| S4 (done) | Scheduler core | `scheduler.rs` (`SchedulerCore<T>`: registration with BoxLang's errors, `startup` returning what each task asks of the executor, `begin_shutdown` and `complete_shutdown`, restart helpers) and `record.rs` (`TaskRecord<T>`, the stats, and the run protocol `begin_run` and `finish_run`: disabled, constraints, the `when` or cron gate, the counters and the next run). Hooks, the task body and the cluster claim stay in the glue |
| S5 (done: objects, BIFs and manual runs; the executor is S6, and `schedulerStart` with a class is S7) | VM glue and BIFs | `bifs/scheduler.rs`: the scheduler and task objects with the whole DSL and getters, `schedulerNew`, `Get`, `GetAll`, `List`, `Stats`, `Shutdown`, `Restart`, and `run()` with the hooks, `Attempt` results and counters. Oracle cases 01 to 05 pass; the default zone is the machine's (`ZoneId::system()`, no new dependency) |
| S6 (done) | Fiber driver | no `driver.rs`: each started task gets a fiber that runs `__bxSchedulerLoop` (a function of the prelude, so it is only in programs that call `schedulerNew`). The loop asks the native side how long to sleep (`__bxSchedulerWait`), decides the tick (`__bxSchedulerBegin`: constraints, the `when` or cron gate, the `before` hook), calls the body itself in script code (so a body that sleeps yields to the other tasks) and records the outcome (`__bxSchedulerEnd`: the hooks, counters, next tick). A fixed rate counts from when a tick was due, a fixed delay from the end of a run. Shutdown and restart end the fibers by changing the run id. The browser needs nothing extra: fibers that sleep are driven by the host's pump. Oracle cases 06 and 07 run started schedulers against BoxLang. S11 added the graceful drain: `shutdown_scheduler` closes the gates and, when runs are in progress, spawns `__bxSchedulerDrain`, which waits `shutdownGraceSeconds`, then `shutdownInterruptGraceSeconds`, and completes the shutdown (`__bxSchedulerRunning`, `__bxSchedulerFinish`). The VM has no way to interrupt a fiber, so a run is left to finish after the grace |
| S7 (done: classes and the command; the report and `bx:schedule` are not built) | CLI and scheduler classes | `schedulerStart( className )` (prelude: `__bxSchedulerLoad` constructs the class, `__bxSchedulerClass` injects `scheduler`, keeps the instance as the scheduler's target and runs `configure()`), hooks called through the target (`beforeAnyTask`, `afterAnyTask`, `onAnyTaskSuccess`, `onAnyTaskError`, `onStartup`, `onShutdown`), `BxVM::set_instance_variable_value`, and `matchbox schedule File.bx` (`ClassEntry::Scheduler` appends `__bxSchedulerHost`, which waits on `__bxSchedulerStopped`; `ctrlc` calls `request_stop`). `matchbox schedule` without a file is a usage error: BoxLang's report reads its `boxlang.json` and `tasks.json`, which MatchBox does not have |
| S8 (done: the claim core, eager mode) | Clustering | `scheduler/cluster.rs` (settings from `boxlang.json`, occurrence ids, keys, the 4 second floor, freshness, BoxLang's start-up errors) and the claim protocol in the prelude (`__bxClusterClaim`, `__bxClusterBeatLoop`, `__bxClusterFinish`), run in the task's fiber because it sleeps. `run_begin` is split into `run_check` and `run_commit` so the claim sits between the constraints and the hooks, as in BoxLang. Records are plain structs in the cache named by `cluster.cacheName`. Not ported: balanced mode, node records and load tracking. S10 then added the layered config (`init_runtime` hands the merged `boxlang.json` to `ClusterConfig::from_json`), global `caches` declared in config (`set_configured_caches`), the application name in keys, and the startup probe of the coordination cache (`__bxClusterProbe`, called from `startup()`) |
| S9 (done) | Docs and skills | matchbox-docs page, release notes, CHANGELOG, a `scheduler-oracle` skill, `differences-from-boxlang.md` |

Each layer works end to end before the next starts. S0 to S4 need no fibers at all.

## Open questions

- Does a task that never yields get a warning, or a forced yield after N milliseconds? BoxLang has no such limit, so the proposal is to do nothing and document it.
- `chrono-tz` adds a few hundred KB. Default on for native and WebAssembly, off for ESP32?

## S3: the task engine

### How BoxLang works, which the engine copies

A `ScheduledTask` is a bag of fields that the DSL setters fill. Nothing computes a "next run" up front. At `start()` the fields become a plan for the executor: an initial delay, then one of three kinds (`schedule` once, `scheduleAtFixedRate` with `period`, `scheduleWithFixedDelay` with `spacedDelay`). At every tick the task asks `isConstrained( at )` and the `when` predicate whether to skip this tick. A cron task is a one-second or one-minute fixed rate whose `when` gate is the cron match. `nextRun` in the stats is computed separately for reporting (`setNextRunTime`). Calendar helpers (`everyDayAt`, `everyMonthOn`, `onWeekdays`, ...) read the clock when called and turn "next occurrence" into an initial delay plus a period of one day, week and so on in seconds.

The engine keeps exactly this shape, with the clock passed in.

### Types

```rust
/// Everything the DSL sets, as plain data. No callbacks and no script values: those belong to the VM glue.
pub struct TaskSpec {
    pub name: String, pub group: String, pub method: String,        // "run"
    pub initial_delay: i64, pub initial_delay_unit: Option<TimeUnit>,
    pub period: i64, pub spaced_delay: i64, pub time_unit: TimeUnit, // Milliseconds
    pub cron: Option<CronExpression>,
    pub annual_date: Option<(u32, u32)>,                             // month, day
    pub day_of_month: u32, pub day_of_week: u32,                     // 0 = none
    pub weekdays: bool, pub weekends: bool,
    pub first_business_day: bool, pub last_business_day: bool,
    pub task_time: String, pub start_time: String, pub end_time: String,
    pub start_on: Option<NaiveDateTime>, pub end_on: Option<NaiveDateTime>,
    pub no_overlaps: bool, pub overlap: Option<String>, pub cluster: Option<bool>,
    pub disabled: bool, pub scheduled: bool, pub timezone: ZoneId,
}

impl TaskSpec {
    pub fn new( name: &str, group: &str, timezone: ZoneId ) -> Result<Self, String>;
    // The DSL. Each mirrors the BoxLang method and its checks. `now` is the task's local time,
    // read by BoxLang through getNow(), and passed in here.
    pub fn every( &mut self, period: f64, unit: &str ) -> Result<(), String>;
    pub fn delay( &mut self, delay: i64, unit: &str ) -> Result<(), String>;
    pub fn spaced_delay( &mut self, delay: i64 ) -> Result<(), String>;
    pub fn every_day_at( &mut self, time: &str, now: NaiveDateTime ) -> Result<(), String>;
    pub fn every_month_on( &mut self, day: u32, time: &str, now: NaiveDateTime ) -> Result<(), String>;
    pub fn on_weekdays( &mut self, time: &str, now: NaiveDateTime ) -> Result<(), String>;
    pub fn cron( &mut self, expression: &str ) -> Result<(), String>;
    pub fn between( &mut self, start: &str, end: &str ) -> Result<(), String>;
    // ... one method per DSL member, 183 in all, grouped as in the list below

    /// The skip decision of one tick. `when` is the result of the `when` predicate, if any.
    pub fn is_constrained( &self, at: NaiveDateTime, when: Option<bool> ) -> bool;
    /// What `start()` hands the executor.
    pub fn plan( &mut self, now: NaiveDateTime ) -> Result<Plan, String>;
    /// The `nextRun` stat.
    pub fn next_run( &self, now: NaiveDateTime ) -> NaiveDateTime;
}

pub enum Plan {
    Once { delay: Duration },
    FixedRate { delay: Duration, period: Duration },
    FixedDelay { delay: Duration, spaced: Duration },
}
```

Callbacks (`before`, `after`, `onSuccess`, `onFailure`, `when`), the task body, the metadata struct and the stats values stay in the glue's payload, so the engine stays free of the VM.

### Steps

| Step | Contents | Checked against |
| --- | --- | --- |
| S3a (done) | `TaskSpec`, `new`, `every`, `delay`, `spacedDelay`, `cron` with its gate (`cron_due`, the checkpoint), the unit setters, flags. The name check and the default time zone are the scheduler's and the glue's: the zone is a parameter, so the `iana-time-zone` question waits for S5 | oracle cases 01 to 03 (they pass in S5), unit tests |
| S3b (done) | the calendar helpers, `everyDayAt` to `everyYearOn`, `on<Weekday>s`, weekdays and weekends, business days | `tests/scheduler_oracle/calendar_fixture.txt`, written by BoxLang's own task methods (`gen_calendar_fixture.bxs`): every field a helper sets, and the first-run delay checked against the clock readings around the call. Two BoxLang bugs found on the way (`getFirstBusinessDayOfTheMonth` returns the first Monday, `daysInMonth` counts 29 days for every February) are being fixed in BoxLang first; the Rust port does the correct thing and the first business day rows join the fixture once BoxLang is fixed |
| S3c (done) | `is_constrained`, `between`, `startOn`, `endOn`, `when` | `tests/scheduler_oracle/constraint_fixture.txt`: 608 answers of BoxLang's `isConstrained( at )` for 16 task configurations over 38 times (`gen_constraint_fixture.bxs`). February past the 28th and the first business day are left out until the BoxLang fixes land |
| S3d (done) | `plan` (no-overlap spacing, start-time aligned delay, unit normalization) and `next_run` | unit tests with a fake clock and hand derived values; the S5 oracle compares the reported next run within a window. The glue wraps the messages of the methods BoxLang declares with a checked exception in `Error invoking method everyDayAt() for class ortus.boxlang.runtime.async.tasks.ScheduledTask. Due to: ...` (oracle case 02) |
| S3e (done, in the S3d pull request: the messages were already ported with each method) | the validation errors and their exact messages | oracle case 02 and a fixture |

### Open questions

- **The default time zone.** BoxLang uses `ZoneId.systemDefault()`. MatchBox would read the `TZ` environment variable and then the system setting through the `iana-time-zone` crate, and fall back to UTC where there is none (WebAssembly and ESP32). Is a new small dependency fine for that?
- **Business days** are Monday to Friday with no holiday calendar in BoxLang. The engine copies that.

## S12: the report

`src/schedule_report.rs` prints `matchbox schedule` (text), `--json` (BoxLang's key set, pretty printed the way its printer does, `"key" : value`) and `--help`. It reads `SchedulerSettings` (`scheduler/settings.rs`: executor, cacheName, tasksFile, reloadOnChange, schedulers, and the shutdown grace) and `tasks.json` as a plain JSON array. BoxLang also registers the persisted tasks in a started scheduler named `bxschedule` when its runtime starts, which the report then lists. That needs the persisted task runtime (URL and class tasks), which is S13.

## S13: bx:schedule

The compiler turns `bx:schedule` into a call of the prelude function `__bxScheduleComponent( attributes )` (and an assignment for `result`), and the dependency tracker keeps the function and what it calls only in programs that use the tag. The tasks are ordinary scheduler tasks in the scheduler `bxschedule`: a URL task calls `http()`, a class task calls the method of an instance with `scheduler` injected (`__bxInjectVariable`). The tasks file is a JSON array of records (BoxLang's keys) read and written in script. Not ported: BoxLang encrypts credentials with a key of its runtime, MatchBox keeps them in memory, proxy attributes, `retryCount` retries (metadata only in BoxLang), and loading the tasks when the runtime starts.

## S14: balanced mode and node records

`scheduler/cluster.rs` gained `ClusterMode`, the balanced pushback by rank (`balanced_pushback_millis`) and the node keys. The node fiber (`__bxClusterNodeLoop`, in the prelude) starts when the startup probe of a clustered scheduler succeeds (`__bxClusterJoin`), samples `__bxSchedulerRunningTotal()` every second into a 60 second window, writes the node record and the member list every heartbeat, and ends when `__bxClusterActive()` says no clustered scheduler runs. `__bxClusterDelay` gives the wait before a claim. Not ported: `sweepPeerRuns` (reporting the runs of vanished peers), hostname and IP.

## Node identity

`cluster::local_hostname()` and `cluster::local_ip()` (read once, standard library only) follow BoxLang's `NetworkUtil`: the host's name and the address it resolves to, `localhost` and `127.0.0.1` when they cannot be read. The node record and the claim records carry them (`__bxClusterSettings` and `claim_info` hand them to the prelude).

## S16: credentials

`bx:schedule` keeps the credentials of a task in the tasks file as BoxLang does: `bxsecret:` and `encrypt( value, seed, "AES", "Base64" )`. The seed is `security.secretSeed`, else the key in `config/.seed` of the MatchBox home (`generateSecretKey`, mode 0600), read through `__bxSchedulerSecurity()`. `__bxScheduleRead` decrypts every `bxsecret:` value, `__bxScheduleWrite` encrypts the credential keys again, and `__bxSchedulePersist` writes BoxLang's record shape. Same seed, same ciphertext as BoxLang (oracle case 09). `date_time_add` saturates, which a task with `interval="once"` needs.

## S17: port and template tasks

`__bxScheduleFetcher` rewrites the port of the `url` with `reReplace` (`$1:port`; MatchBox's `reReplace` reads `$1`, not `\1`) and, for a task with no `url`, returns a closure that runs `include "#template#";` where `template` is `path/file` or `path`. The tag needs exactly one of `url` or `class` (as BoxLang's does); the loader also accepts a template (`path`), and refuses a record with none of the three. `include_bif` now runs the template in the calling task (`interpret_chunk_with_receiver`), because the legacy path queued a fiber.

## S18: runtime services

BoxLang's `BoxRuntime` owns services (`IService`: `onConfigurationLoad`, `onStartup`, `onShutdown( force )`), starts them in a fixed order and stops them in another, and announces runtime events that modules hear. A scheduler that starts its persisted tasks at startup, watches `tasks.json` and stops at the end of the runtime is a service, so it needs this lifecycle.

- **S18a** `matchbox_vm::services`: the `Service` trait and the `Runtime` (configure and start in order, shutdown in reverse, every service gets its turn). Cache then scheduler. Hosts call `services::configure`, `start` and `shutdown` on their thread. The CLI wrapper, `matchbox schedule` and native bundles use it; the server (one VM per application on its own thread) and the plain native runner join in S18c, because the scheduler needs a dedicated service VM there.
- **S18b** the lifecycle events `onConfigurationLoad`, `onRuntimeStart` and `onRuntimeShutdown`. `onRuntimeStart` must come after the modules load (BoxLang does the same), so `Application::run` announces it between loading and the program (the services start there too, after the modules load, and the lifecycle events are registered before the modules load so their interceptors can listen), and `onRuntimeShutdown` between the program and the unload. Global services that modules register already exist (`globalServices` in `ModuleConfig.bx`), so this step adds no new registration API.
- **S18c** the scheduler service loads `tasks.json` and `scheduler.schedulers` at startup, watches the tasks file with `notify` (parent directory, 500 ms debounce, ignores its own writes), and shuts down gracefully. It is always registered: tasks can be added at any time (`bx:schedule`, a module, another process), so there is no compile time or startup decision that the scheduler is not needed.
- **S18d** application and cluster services.

### S18c-1: startup in the command line

`SchedulerService.on_startup` checks `has_startup_work()` (classes in `scheduler.schedulers`, or a tasks file with a task). With work it asks the host's boot loader to compile the scheduler code (`compile_with_treeshaking` with the roots `__bxSchedulerBoot` and `__bxSchedulerShutdownAll`, no program) and calls `__bxSchedulerBoot()`: `__bxLoadClassFile( path )` (a host native that names a nameless class after the file) and `__bxSchedulerLoad` for each configured class, `__bxScheduleLoad` for each scheduler named in the tasks file, then `startup()` on every scheduler. It also registers a VM main-end hook: the VM runs until every fiber ends, so the hook shuts the schedulers down when the program fiber ends while task fibers still run. A task fiber then stops by itself, and a drain fiber runs for tasks in progress. A class task whose class does not exist at startup is skipped with a warning (BoxLang does the same). The server and native bundles follow in S18c-3.

### S18c-2: reloadOnChange

`__bxSchedulerWatchStart()` (native, `notify`) watches the directory of the tasks file, non-recursively, and records the time of the last create or modify of that file name. A prelude fiber (`__bxSchedulerWatchLoop`) asks every 250 ms whether the change has been quiet for 500 ms and was not the service's own write within the last 5 s (`__bxScheduleWrite` stamps it), then `__bxSchedulerReloadFromFile` reloads the union of the schedulers loaded from the file and the ones the file names with `__bxScheduleReload`. A corrupt file keeps the tasks in memory and logs an error. When the runtime ends the watcher stops, and a global `ended` flag makes any task fiber of a scheduler started afterwards end at its first wait (the VM preempts fibers, so a reload can be in flight at that moment). The VM also fires the main-end hook when the program fiber fails.

### S18c-3: native binaries, the server and the log

- **Native binaries** always carry the scheduler's compiled code: `Application` (the native envelope) gained `scheduler: Option<Chunk>`, built with `compile_with_treeshaking` and the roots `__bxSchedulerBoot` and `__bxSchedulerShutdownAll` (about 35 KB), and every desktop native binary uses that envelope. `Application::run` loads the modules, starts the services (BoxLang starts its scheduler service after the modules), announces `onRuntimeStart`, runs the program, announces `onRuntimeShutdown`, unloads the modules and shuts the services down. The runner configures the services from the layered config. The code is loaded only when there is work or a watched file, so a `tasks.json` added after the build still works.
- **The server** starts a `matchbox-scheduler-service` thread with its own VM (`scheduler_host.rs`). It configures the services from `services::process_config()` (the config the host passed to `services::configure`), starts them, and runs a tiny program that waits for `__bxSchedulerStopped()`, so the VM runs the task fibers; stopping the server calls `request_stop()` and joins the thread, and the main-end hook shuts the schedulers down. The webroot server now has a graceful shutdown on Ctrl+C and SIGTERM. Known gap: a `bx:schedule` call inside a request registers its task in that request's VM; moving it to the service VM needs messaging between the VMs.
- **The log**: `bifs::scheduler::log_line` writes BoxLang's `SchedulerService` lines to `scheduler.log`; the service-level lines are written by `__bxSchedulerBoot`, `__bxSchedulerShutdownAll` and the reload functions. The default `config/boxlang.json` has a `scheduler` logger at `INFO`.

## S18d: application and cluster services

The registry now holds four services in BoxLang's start order: application, cache, cluster, scheduler. A service may shut down first (`shuts_down_first`); the application service does, as BoxLang ends its applications before anything else, and the others shut down in the reverse of their start order. **Application**: `cache::application_start` records the application and the names of the caches it declared, `application_end` forgets it, and the service's shutdown ends what is left. **Cluster**: with `cluster.enabled` it loads the services' script code (`SCRIPT_ROOTS`: the scheduler boot and shutdown functions and `__bxClusterProbe`), calls `__bxClusterProbe` with the coordination cache, which proves it and joins the node, and flips a flag that keeps the node loop (`__bxClusterActive`) running until the service shuts down or the program ends (the main-end hook clears it). Startup now fails for a missing or unshared coordination cache, which BoxLang does too; the cache has to be declared in the configuration.

## S19: interrupting a run

A Java thread that is interrupted raises `InterruptedException` where it blocks. A fiber (`BxFiber`) gets the same: `interrupt` holds the message and `interrupt_armed` says the fiber waits with an interruption pending. `BxVM::interrupt_fiber( handle, message )` wakes a sleeping fiber and arms it; a running fiber is armed by its next `sleep`. `run_fiber` raises the exception before it resumes the fiber, at the point where it waited, so `catch`, `finally` and the task loop's own failure recording run. The handle is the fiber's future id, which stays stable when the fibers are reordered. The task loop's fiber runs the body, so `finish_begin` records the loop fiber's handle in the task's payload (`fibers`) and `driver_end` removes it; a manual `task.run()` runs on the caller's fiber and is not recorded, so it is never interrupted. The drain (`__bxSchedulerDrain`) calls `__bxSchedulerInterrupt` when the grace period ends, and a forced shutdown interrupts at once. Not covered: a body that never waits, a wait on a future, and a `sleep` inside an `include`d template (an `include` runs a nested VM loop, where `sleep` blocks the thread).

## Server: `bx:schedule` in a request

VM values cannot cross threads, so the call crosses as text. The scheduler thread calls `serve_remote_calls()`, which installs a channel (`REMOTE`, a process-wide sender; an inbox on the thread) and runs a loop that calls `__bxSchedulerServe()` every 20 ms. In any other thread `__bxScheduleComponent` asks `__bxSchedulerRemote()`: when a scheduler thread serves calls and this is not it, the attributes are sent as JSON (`__bxSchedulerRemoteCall`, which blocks the request's thread up to 120 s), `__bxSchedulerServe` runs the same function there and answers with the result as JSON or the message of the error (`__bxSchedulerRemoteReply`), which is raised in the request as an `Application` error. `list` without `result` prints in the request, not on the scheduler thread. When the scheduler thread stops serving, calls get an error and later `bx:schedule` calls fall back to the request's own VM. Only the tag is forwarded.

## Cluster record reads

A node only reads the records of its peers and never rewrites them. `__bxClusterRead` is the one function that reads a cluster record and it uses `getQuiet`. MatchBox's file store used to write the access counters back on `get`, which could recreate a record its owner had just withdrawn; like BoxLang's, it no longer writes on a read (`tests/cache_file_store_race.rs` holds it to that). The quiet read stays, because a plain `get` still counts a hit or a miss in the coordination cache's statistics, and removes (and announces the removal of) a record that has expired, which is the owner's and the reaper's business, not a reader's.


## Template tasks in a native binary and in the server scheduler

A task with no `url` runs a template through `__bxIncludeTemplate` (see S17). That function is the include of a
program run from source, so the two runtimes that do not run from source register their own, both resolving the path
with the one path resolver (`docs/design/path-resolution.md`):

- the native runner (and a native program built by the CLI) registers `matchbox_vm::templates::include_template_bif`, which is `include`
  without `forceRelative` and serves the template from the packed store;
- the server's scheduler VM registers `matchbox_compiler::include::include_disk_template_bif` (and `include`), as a
  program run from source does, because the server has a compiler.

A failed run is logged like BoxLang's default `onAnyTaskError`: `Task [<scheduler>.<task>] has failed with <message>`
at `ERROR` in `scheduler.log`. A scheduler class that defines its own `onAnyTaskError` replaces the line, as it does in
BoxLang. The message of a template that throws carries the VM's `VM Runtime Error: <type>:` prefix, because the error
crosses the include call as text.
