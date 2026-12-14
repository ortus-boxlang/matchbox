//! `matchbox schedule`: the usage errors, and a scheduler class that runs until it is interrupted.

use std::{io::Read, process::{Command, Stdio}, time::Duration};

/// The `matchbox` binary under test.
fn matchbox() -> Command {
    Command::new(env!("CARGO_BIN_EXE_matchbox"))
}

#[test]
fn rejects_a_file_that_is_not_bx() {
    let out = matchbox().args(["schedule", "jobs.bxs"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&out.stderr).trim(), "Scheduler must be a .bx file, found: jobs.bxs");
}

#[test]
fn rejects_a_missing_file() {
    let out = matchbox().args(["schedule", "missing-scheduler.bx"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("Scheduler file not found: "));
}

#[cfg(unix)]
#[test]
fn runs_until_interrupted_and_shuts_down() {
    let dir = std::env::temp_dir().join(format!("mb-schedule-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("Jobs.bx"),
        "class {\n function configure() { scheduler.task(\"tick\").call(function(){ println(\"tick ran\"); }).every(100, \"milliseconds\"); }\n function onStartup() { println(\"started\"); }\n function onShutdown() { println(\"stopped\"); }\n}\n",
    )
    .unwrap();
    let mut child = matchbox().args(["schedule", "Jobs.bx"]).current_dir(&dir).stdout(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap();
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "{out}");
    for line in ["- Starting scheduler from file: [Jobs.bx]", "√ Scheduler registered successfully", "started", "tick ran", "- Shutting down scheduler...", "stopped"] {
        assert!(out.contains(line), "missing {line:?} in {out}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// `path` as the inside of a JSON string. A Windows path has backslashes, which JSON reads as escapes.
fn json_path(path: &std::path::Path) -> String {
    path.display().to_string().replace('\\', "\\\\").replace('"', "\\\"")
}

/// A scratch directory with a `cfg.json` that points `scheduler.tasksFile` at `tasks.json` in it.
fn report_dir(name: &str, tasks: Option<&str>) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("mb-report-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(dir.join("cfg.json"), format!("{{ \"scheduler\": {{ \"tasksFile\": \"{}\" }} }}", json_path(&dir.join("tasks.json")))).unwrap();
    if let Some(text) = tasks {
        std::fs::write(dir.join("tasks.json"), text).unwrap();
    }
    dir
}

/// Runs `matchbox schedule` with the config of `dir` and `extra` arguments.
fn report(dir: &std::path::Path, extra: &[&str]) -> String {
    let out = matchbox()
        .args(["schedule", "--bx-home", dir.join("home").to_str().unwrap(), "--bx-config", dir.join("cfg.json").to_str().unwrap()])
        .args(extra)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn the_report_says_when_there_is_no_tasks_file() {
    let dir = report_dir("none", None);
    let text = report(&dir, &[]);
    for line in ["⏰ MatchBox Scheduler Report", "  • Executor          : scheduled-tasks", "  • Boot Schedulers   : (none configured)", "📡 LOADED SCHEDULERS (0)", "  (file not found — no persisted tasks configured yet)"] {
        assert!(text.contains(line), "missing {line:?} in\n{text}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_report_lists_persisted_tasks() {
    let dir = report_dir("tasks", Some(r#"[ { "task": "sync", "interval": "3600", "class": "Sync", "method": "run", "paused": true } ]"#));
    let text = report(&dir, &[]);
    assert!(text.contains("  1 task(s) defined:"), "{text}");
    assert!(text.contains("  ▸ sync  [scheduler: bxschedule]  [schedule: interval(3600)]  [target: Class Sync::run]  [paused: true]"), "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_report_names_a_corrupt_tasks_file() {
    let dir = report_dir("corrupt", Some("{ not json"));
    let text = report(&dir, &[]);
    assert!(text.contains("⚠ Unable to read tasks.json: Scheduled tasks file ["), "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_json_report_has_boxlangs_shape_and_no_credentials() {
    let dir = report_dir("json", Some(r#"[ { "task": "a", "url": "http://x", "username": "u", "password": "p", "proxyUser": "pu", "proxyPassword": "pp" } ]"#));
    let text = report(&dir, &["--json"]);
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["configuration"]["executor"], "scheduled-tasks");
    assert_eq!(json["configuration"]["bootSchedulers"], serde_json::json!([]));
    assert_eq!(json["loadedSchedulers"], serde_json::json!([]));
    assert_eq!(json["tasksFile"]["exists"], true);
    assert_eq!(json["tasksFile"]["error"], serde_json::Value::Null);
    assert_eq!(json["tasksFile"]["tasks"], serde_json::json!([{ "task": "a", "url": "http://x" }]));
    assert!(text.contains("\"loadedSchedulers\" : [ ],"), "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn help_describes_the_command() {
    let out = matchbox().args(["schedule", "--help"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success());
    assert!(text.contains("matchbox schedule --json"), "{text}");
    assert!(text.contains("SCHEDULER LIFECYCLE"), "{text}");
}

/// Runs a script in a directory whose configuration keeps the tasks file in it, and returns what it printed.
fn run_component_script(name: &str, script: &str) -> (String, std::path::PathBuf) {
    let dir = report_dir(name, None);
    std::fs::write(dir.join("script.bxs"), script).unwrap();
    let out = matchbox()
        .args(["--bx-home", dir.join("home").to_str().unwrap(), "--bx-config", dir.join("cfg.json").to_str().unwrap(), "script.bxs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    (format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)), dir)
}

#[test]
fn bx_schedule_manages_tasks_and_the_tasks_file() {
    let (text, dir) = run_component_script(
        "component",
        r#"
class Job { function run() { server.jobRuns = ( server.jobRuns ?: 0 ) + 1; return "ok"; } }
bx:schedule action="create" task="job" class="Job" interval="3600" group="g";
bx:schedule action="list" result="tasks";
println( "listed " & tasks.len() & " " & tasks[ 1 ].name & " " & tasks[ 1 ].class & " " & tasks[ 1 ].group & " " & tasks[ 1 ].disabled );
bx:schedule action="run" task="job";
println( "runs " & server.jobRuns );
bx:schedule action="pause" task="job";
bx:schedule action="list" result="tasks";
println( "paused " & tasks[ 1 ].disabled );
saved = deserializeJSON( fileRead( __bxSchedulerTasksFile() ) );
println( "saved " & saved.len() & " " & saved[ 1 ].task & " " & saved[ 1 ].scheduler & " " & saved[ 1 ].paused );
bx:schedule action="resume" task="job";
bx:schedule action="list" result="tasks";
println( "resumed " & tasks[ 1 ].disabled );
try { bx:schedule action="create" task="job" class="Job" interval="3600"; } catch ( any e ) { println( e.message ); }
try { bx:schedule action="update" task="x" interval="3600"; } catch ( any e ) { println( e.message ); }
try { bx:schedule action="update" task="x" class="Job"; } catch ( any e ) { println( e.message ); }
try { bx:schedule action="update" task="x" class="Job" interval="30"; } catch ( any e ) { println( e.message ); }
try { bx:schedule action="run" task="nope"; } catch ( any e ) { println( e.message ); }
try { bx:schedule action="delete"; } catch ( any e ) { println( e.message ); }
bx:schedule action="delete" task="job";
bx:schedule action="list" result="tasks";
println( "deleted " & tasks.len() & " " & deserializeJSON( fileRead( __bxSchedulerTasksFile() ) ).len() );
schedulerShutdown( "bxschedule" );
"#,
    );
    for line in [
        "listed 1 job Job g false",
        "runs 1",
        "paused true",
        "saved 1 job bxschedule true",
        "resumed false",
        "Task [job] already exists in scheduler [bxschedule]. Use action=\"update\" to overwrite it.",
        "Exactly one of [url] or [class] is required for schedule action [update] - they are mutually exclusive",
        "Either [interval], [cronTime], or [isDaily=true] is required for schedule action [update]",
        "Interval in seconds must be >= 60. Got: 30",
        "No task found with the name: (nope). Registered tasks are (",
        "The [task] attribute is required for this schedule action",
        // A failed update leaves its task registered, unsaved, as BoxLang does: only [x] is left.
        "deleted 1 0",
    ] {
        assert!(text.contains(line), "missing {line:?} in\n{text}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn bx_schedule_loads_the_tasks_file() {
    let dir = report_dir("loads", Some(r#"[ { "task": "kept", "scheduler": "bxschedule", "url": "http://127.0.0.1:1/x", "interval": "3600", "startDate": "2099-01-01", "paused": true } ]"#));
    std::fs::write(
        dir.join("script.bxs"),
        "bx:schedule action=\"list\" result=\"tasks\";\nprintln( \"loaded \" & tasks.len() & \" \" & tasks[ 1 ].name & \" \" & tasks[ 1 ].disabled );\nschedulerShutdown( \"bxschedule\" );\n",
    )
    .unwrap();
    let out = matchbox()
        .args(["--bx-home", dir.join("home").to_str().unwrap(), "--bx-config", dir.join("cfg.json").to_str().unwrap(), "script.bxs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("loaded 1 kept true"), "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

/// The script that creates a task with credentials and prints what the tasks file holds.
const CREDENTIAL_SCRIPT: &str = r#"
bx:schedule action="create" task="a" url="http://127.0.0.1:9/a" interval="3600" startDate="2099-01-01" username="user" password="p@ssw0rd";
saved = jsonDeserialize( fileRead( __bxSchedulerTasksFile() ) );
println( "password " & saved[ 1 ].password );
println( "username " & left( saved[ 1 ].username, 9 ) );
bx:schedule action="reload";
bx:schedule action="list" result="tasks";
println( "reloaded " & tasks.len() );
schedulerShutdown( "bxschedule" );
"#;

#[test]
fn credentials_are_encrypted_with_the_configured_seed() {
    let dir = report_dir("seeded", None);
    std::fs::write(
        dir.join("cfg.json"),
        format!(
            "{{ \"scheduler\": {{ \"tasksFile\": \"{}\" }}, \"security\": {{ \"secretSeed\": \"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\" }} }}",
            json_path(&dir.join("tasks.json"))
        ),
    )
    .unwrap();
    std::fs::write(dir.join("script.bxs"), CREDENTIAL_SCRIPT).unwrap();
    let out = matchbox()
        .args(["--bx-home", dir.join("home").to_str().unwrap(), "--bx-config", dir.join("cfg.json").to_str().unwrap(), "script.bxs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    // The ciphertext BoxLang writes for this password and seed.
    assert!(text.contains("password bxsecret:ZT1BJ/vp+MBBb1bn/BGleA=="), "{text}");
    assert!(text.contains("username bxsecret:"), "{text}");
    assert!(text.contains("reloaded 1"), "{text}");
    let file = std::fs::read_to_string(dir.join("tasks.json")).unwrap();
    assert!(!file.contains("p@ssw0rd"), "{file}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_key_is_created_in_the_home_when_there_is_no_seed() {
    let dir = report_dir("unseeded", None);
    std::fs::write(dir.join("script.bxs"), CREDENTIAL_SCRIPT).unwrap();
    let out = matchbox()
        .args(["--bx-home", dir.join("home").to_str().unwrap(), "--bx-config", dir.join("cfg.json").to_str().unwrap(), "script.bxs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("password bxsecret:"), "{text}");
    assert!(text.contains("reloaded 1"), "{text}");
    let seed = std::fs::read_to_string(dir.join("home/config/.seed")).unwrap();
    assert_eq!(seed.trim().len(), 44, "a 256 bit key in Base64: {seed}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.join("home/config/.seed")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_task_requests_its_url_on_the_port_it_is_given() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(_) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(20)),
                Err(_) => return String::from("no request arrived"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        let mut buffer = [0u8; 2048];
        let read = stream.read(&mut buffer).unwrap();
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
        String::from_utf8_lossy(&buffer[..read]).lines().next().unwrap_or_default().to_string()
    });
    let (text, dir) = run_component_script(
        "port",
        &format!(
            r#"
bx:schedule action="create" task="p" url="http://127.0.0.1:1/ping?x=1" port="{port}" interval="3600" startDate="2099-01-01";
bx:schedule action="run" task="p";
sleep( 500 );
schedulerShutdown( "bxschedule" );
"#
        ),
    );
    let request = server.join().unwrap();
    assert_eq!(request, "GET /ping?x=1 HTTP/1.1", "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_persisted_task_without_a_url_runs_its_template() {
    let dir = report_dir("template", None);
    let marker = dir.join("ran.txt");
    std::fs::write(dir.join("job.bxs"), format!("fileWrite( \"{}\", \"template ran\" );\n", marker.display())).unwrap();
    std::fs::write(
        dir.join("tasks.json"),
        format!("[ {{ \"task\": \"t\", \"scheduler\": \"bxschedule\", \"path\": \"{}\", \"file\": \"job.bxs\", \"interval\": \"3600\", \"startDate\": \"2099-01-01\" }} ]", json_path(&dir)),
    )
    .unwrap();
    std::fs::write(dir.join("script.bxs"), "bx:schedule action=\"run\" task=\"t\";\nsleep( 300 );\nschedulerShutdown( \"bxschedule\" );\n").unwrap();
    let out = matchbox()
        .args(["--bx-home", dir.join("home").to_str().unwrap(), "--bx-config", dir.join("cfg.json").to_str().unwrap(), "script.bxs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(std::fs::read_to_string(&marker).unwrap_or_default(), "template ran", "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_task_with_no_target_is_refused_by_the_tag_and_by_the_loader() {
    let (text, dir) = run_component_script(
        "notarget",
        r#"
try { bx:schedule action="create" task="n" path="/tmp" interval="3600"; } catch ( any e ) { println( e.message ); }
"#,
    );
    assert!(text.contains("Exactly one of [url] or [class] is required for schedule action [update]"), "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Runs `matchbox script.bxs` with the config of `dir` and returns what it printed, failing when the
/// process does not end by itself within 60 seconds (a scheduler that is never shut down holds it).
fn run_script_with_deadline(dir: &std::path::Path) -> String {
    let mut child = matchbox()
        .args(["--bx-home", dir.join("home").to_str().unwrap(), "--bx-config", dir.join("cfg.json").to_str().unwrap(), "script.bxs"])
        .current_dir(dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!("the process did not end by itself: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let out = child.wait_with_output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[test]
fn persisted_tasks_are_started_when_the_runtime_starts() {
    let dir = report_dir("startup", None);
    std::fs::write(dir.join("job.bxs"), "// nothing\n").unwrap();
    std::fs::write(
        dir.join("tasks.json"),
        format!("[ {{ \"task\": \"t\", \"scheduler\": \"bxschedule\", \"path\": \"{}\", \"file\": \"job.bxs\", \"interval\": \"3600\", \"startDate\": \"2099-01-01\" }} ]", json_path(&dir)),
    )
    .unwrap();
    std::fs::write(
        dir.join("script.bxs"),
        "println( schedulerList().toList() );\nprintln( schedulerGet( \"bxschedule\" ).hasStarted() );\nprintln( schedulerGet( \"bxschedule\" ).hasTask( \"t\" ) );\n",
    )
    .unwrap();
    let text = run_script_with_deadline(&dir);
    assert_eq!(text.lines().collect::<Vec<_>>(), vec!["bxschedule", "true", "true"], "{text}");
    // BoxLang's scheduler service writes its lifecycle to scheduler.log.
    let log = std::fs::read_to_string(dir.join("home/logs/scheduler.log")).unwrap_or_default();
    for line in [
        "+ Starting up Scheduler Service...",
        "+ Loading persisted schedule tasks from [",
        "+ Registered scheduler [bxschedule]",
        "  + Loaded persisted task [t]",
        "+ Scheduler [bxschedule] started in [",
        "+ Scheduler Service started in [",
        "+ Shutting down scheduler [bxschedule]",
        "+ Scheduler Service shutdown",
    ] {
        assert!(log.contains(line), "missing {line:?} in\n{log}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn without_a_tasks_file_nothing_starts() {
    let dir = report_dir("nostartup", None);
    std::fs::write(dir.join("script.bxs"), "println( schedulerList().len() );\n").unwrap();
    let text = run_script_with_deadline(&dir);
    assert_eq!(text.trim(), "0", "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_task_added_while_the_program_runs_is_still_possible() {
    // No tasks file at startup does not mean no scheduling: the tag creates the scheduler on demand.
    let dir = report_dir("late", None);
    std::fs::write(
        dir.join("script.bxs"),
        "bx:schedule action=\"create\" task=\"late\" url=\"http://127.0.0.1:1/x\" interval=\"3600\" startDate=\"2099-01-01\";\nprintln( schedulerGet( \"bxschedule\" ).hasTask( \"late\" ) );\nschedulerShutdown( \"bxschedule\" );\n",
    )
    .unwrap();
    let text = run_script_with_deadline(&dir);
    assert_eq!(text.trim(), "true", "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn scheduler_classes_of_the_configuration_are_registered_and_started() {
    let dir = report_dir("classes", None);
    std::fs::write(dir.join("MyScheduler.bx"), "class {\n    function configure() {\n        scheduler.setSchedulerName( \"configured\" );\n    }\n}\n").unwrap();
    std::fs::write(
        dir.join("cfg.json"),
        format!("{{ \"scheduler\": {{ \"tasksFile\": \"{}\", \"schedulers\": [ \"{}\" ] }} }}", json_path(&dir.join("tasks.json")), json_path(&dir.join("MyScheduler.bx"))),
    )
    .unwrap();
    std::fs::write(dir.join("script.bxs"), "println( schedulerList().toList() );\nprintln( schedulerGet( \"configured\" ).hasStarted() );\n").unwrap();
    let text = run_script_with_deadline(&dir);
    assert_eq!(text.lines().collect::<Vec<_>>(), vec!["configured", "true"], "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A task record for the tasks file.
fn url_task(name: &str) -> String {
    format!("{{ \"task\": \"{name}\", \"scheduler\": \"bxschedule\", \"url\": \"http://127.0.0.1:1/x\", \"interval\": \"3600\", \"startDate\": \"2099-01-01\" }}")
}

/// A directory whose config has `reloadOnChange` set to `reload`.
fn watch_dir(name: &str, reload: bool) -> std::path::PathBuf {
    let dir = report_dir(name, None);
    std::fs::write(
        dir.join("cfg.json"),
        format!("{{ \"scheduler\": {{ \"tasksFile\": \"{}\", \"reloadOnChange\": {reload} }} }}", json_path(&dir.join("tasks.json"))),
    )
    .unwrap();
    dir
}

/// Runs `script.bxs` in `dir`, and runs `during` on another thread once the script has started (the runtime
/// is up, so a watcher runs), and returns what the script printed.
fn run_script_while(dir: &std::path::Path, during: impl FnOnce() + Send + 'static) -> String {
    let marker = dir.join("started.txt");
    let script = std::fs::read_to_string(dir.join("script.bxs")).unwrap();
    std::fs::write(dir.join("script.bxs"), format!("fileWrite( \"{}\", \"1\" );\n{script}", marker.display())).unwrap();
    let helper = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(40);
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // Let the watcher settle before the file changes.
        std::thread::sleep(std::time::Duration::from_millis(300));
        during();
    });
    let text = run_script_with_deadline(dir);
    helper.join().unwrap();
    text
}

/// A script that waits up to 15 seconds for a task named `task` in `bxschedule`, then prints what it found.
fn wait_for_task_script(task: &str) -> String {
    format!(
        "found = false;\nfor ( i = 1; i <= 60; i++ ) {{\n    if ( schedulerList().contains( \"bxschedule\" ) && schedulerGet( \"bxschedule\" ).hasTask( \"{task}\" ) ) {{ found = true; break; }}\n    sleep( 250 );\n}}\nprintln( \"found \" & found );\nschedulerShutdown( \"bxschedule\" );\n"
    )
}

#[test]
fn a_tasks_file_that_appears_later_is_loaded_when_reload_on_change_is_on() {
    let dir = watch_dir("watch-new", true);
    std::fs::write(dir.join("script.bxs"), wait_for_task_script("later")).unwrap();
    let file = dir.join("tasks.json");
    let text = run_script_while(&dir, move || std::fs::write(file, format!("[ {} ]", url_task("later"))).unwrap());
    assert_eq!(text.trim(), "found true", "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_edit_of_the_tasks_file_reloads_the_scheduler() {
    let dir = watch_dir("watch-edit", true);
    std::fs::write(dir.join("tasks.json"), format!("[ {} ]", url_task("first"))).unwrap();
    std::fs::write(
        dir.join("script.bxs"),
        "found = false;\nfor ( i = 1; i <= 60; i++ ) {\n    if ( schedulerList().contains( \"bxschedule\" ) && schedulerGet( \"bxschedule\" ).hasTask( \"second\" ) ) { found = true; break; }\n    sleep( 250 );\n}\nprintln( \"second \" & found & \" first \" & schedulerGet( \"bxschedule\" ).hasTask( \"first\" ) );\nschedulerShutdown( \"bxschedule\" );\n",
    )
    .unwrap();
    let file = dir.join("tasks.json");
    let text = run_script_while(&dir, move || std::fs::write(file, format!("[ {} ]", url_task("second"))).unwrap());
    assert_eq!(text.trim(), "second true first false", "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_tasks_file_that_appears_later_is_ignored_without_reload_on_change() {
    let dir = watch_dir("watch-off", false);
    std::fs::write(dir.join("script.bxs"), "sleep( 3000 );\nprintln( \"lists \" & schedulerList().len() );\n").unwrap();
    let file = dir.join("tasks.json");
    let text = run_script_while(&dir, move || std::fs::write(file, format!("[ {} ]", url_task("later"))).unwrap());
    assert_eq!(text.trim(), "lists 0", "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_services_own_write_does_not_reload_the_scheduler() {
    let dir = watch_dir("watch-self", true);
    std::fs::write(
        dir.join("script.bxs"),
        "bx:schedule action=\"create\" task=\"mine\" url=\"http://127.0.0.1:1/x\" interval=\"3600\" startDate=\"2099-01-01\";\nbefore = schedulerGet( \"bxschedule\" ).getSchedulerName();\nsleep( 2500 );\nprintln( \"has \" & schedulerGet( \"bxschedule\" ).hasTask( \"mine\" ) & \" started \" & schedulerGet( \"bxschedule\" ).hasStarted() );\nschedulerShutdown( \"bxschedule\" );\n",
    )
    .unwrap();
    let text = run_script_with_deadline(&dir);
    assert!(text.contains("has true"), "{text}");
    let log = std::fs::read_to_string(dir.join("home/logs/scheduler.log")).unwrap_or_default();
    assert!(!log.contains("The tasks file changed"), "{log}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_corrupt_tasks_file_keeps_the_tasks_in_memory_and_is_reported() {
    let dir = watch_dir("watch-corrupt", true);
    std::fs::write(dir.join("tasks.json"), format!("[ {} ]", url_task("kept"))).unwrap();
    std::fs::write(dir.join("script.bxs"), "sleep( 3000 );\nprintln( \"kept \" & schedulerGet( \"bxschedule\" ).hasTask( \"kept\" ) );\nschedulerShutdown( \"bxschedule\" );\n").unwrap();
    let file = dir.join("tasks.json");
    let text = run_script_while(&dir, move || std::fs::write(file, "this is not json").unwrap());
    assert_eq!(text.trim(), "kept true", "{text}");
    let log = std::fs::read_to_string(dir.join("home/logs/scheduler.log")).unwrap_or_default();
    assert!(log.contains("cannot be read, the tasks in memory are kept"), "{log}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Builds `script.bxs` of `dir` as a native binary named `app` there, and fails when the build does.
fn build_native(dir: &std::path::Path) {
    let out = matchbox()
        .current_dir(dir)
        .env("MATCHBOX_NATIVE_CACHE", dir.join("cache"))
        .args(["--target", "native", "--output", "app", "script.bxs"])
        .output()
        .unwrap();
    assert!(out.status.success(), "build failed: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

/// Runs the native binary `app` of `dir` with the home and config of `dir`, and returns what it printed. Fails
/// when it does not end by itself within 60 seconds.
fn run_native_with_deadline(dir: &std::path::Path) -> String {
    let mut child = std::process::Command::new(dir.join("app"))
        .current_dir(dir)
        .env("MATCHBOX_HOME", dir.join("home"))
        .env("MATCHBOX_CONFIG", dir.join("cfg.json"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!("the binary did not end by itself: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let out = child.wait_with_output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[cfg(unix)]
#[test]
fn a_native_binary_starts_the_tasks_file_that_exists_when_it_runs() {
    let dir = report_dir("native", None);
    std::fs::write(
        dir.join("script.bxs"),
        "println( schedulerList().toList() );\nprintln( schedulerGet( \"bxschedule\" ).hasStarted() );\n",
    )
    .unwrap();
    // Built before there is a tasks file: the binary still has to start the scheduler when one appears.
    build_native(&dir);
    std::fs::write(dir.join("tasks.json"), format!("[ {} ]", url_task("t"))).unwrap();
    let text = run_native_with_deadline(&dir);
    assert_eq!(text.lines().collect::<Vec<_>>(), vec!["bxschedule", "true"], "{text}");
    let log = std::fs::read_to_string(dir.join("home/logs/scheduler.log")).unwrap_or_default();
    assert!(log.contains("+ Scheduler Service shutdown"), "{log}");
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn a_native_binary_without_a_tasks_file_starts_nothing() {
    let dir = report_dir("nativenone", None);
    std::fs::write(dir.join("script.bxs"), "println( schedulerList().len() );\n").unwrap();
    build_native(&dir);
    let text = run_native_with_deadline(&dir);
    assert_eq!(text.trim(), "0", "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_task_that_is_still_waiting_when_the_program_ends_is_interrupted_after_the_grace() {
    let dir = report_dir("interrupt", None);
    std::fs::write(
        dir.join("Sleeper.bx"),
        "class {\n    function configure() {\n        scheduler.setSchedulerName( \"sleeper\" );\n        scheduler.task( \"slow\" ).call( function() { sleep( 60000 ); } ).every( 60, \"seconds\" );\n    }\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("cfg.json"),
        format!(
            "{{ \"scheduler\": {{ \"tasksFile\": \"{}\", \"schedulers\": [ \"{}\" ], \"shutdownGraceSeconds\": 1, \"shutdownInterruptGraceSeconds\": 2 }} }}",
            json_path(&dir.join("tasks.json")),
            json_path(&dir.join("Sleeper.bx"))
        ),
    )
    .unwrap();
    std::fs::write(dir.join("script.bxs"), "sleep( 500 );\nprintln( \"done\" );\n").unwrap();
    let began = std::time::Instant::now();
    let text = run_script_with_deadline(&dir);
    let took = began.elapsed();
    assert_eq!(text.trim(), "done", "{text}");
    assert!(took < std::time::Duration::from_secs(20), "the task held the process for {took:?}");
    let log = std::fs::read_to_string(dir.join("home/logs/scheduler.log")).unwrap_or_default();
    assert!(log.contains("task(s) still running after [1s], interrupting them"), "{log}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A program that fails while a scheduler still runs must fail: the error used to be printed as an
/// "Async Task Error" and the process exited 0, so a failing assertion in a scheduler script passed.
#[test]
fn a_failing_program_exits_non_zero_while_a_scheduler_runs() {
    let dir = std::env::temp_dir().join(format!("mb-main-fails-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("main_fails.bxs");
    std::fs::write(
        &script,
        "class FailingJobs {\n function configure() { scheduler.task( \"tick\" ).call( function() { sleep( 50 ); } ).every( 100, \"milliseconds\" ); }\n}\ns = schedulerStart( \"FailingJobs\" );\nsleep( 250 );\ns.shutdown( true );\nthrow( \"main program failed\" );\n",
    )
    .unwrap();
    let mut child = matchbox().arg(&script).current_dir(&dir).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let began = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if began.elapsed() > Duration::from_secs(30) {
            child.kill().unwrap();
            panic!("the failing program did not end");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
    std::fs::remove_dir_all(&dir).ok();
    assert!(!status.success(), "exit status {status:?}, stderr: {err}");
    assert!(err.contains("main program failed"), "{err}");
}
