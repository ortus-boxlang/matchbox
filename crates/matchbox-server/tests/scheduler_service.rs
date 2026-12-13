//! The server hosts the scheduler service: persisted tasks start with it and shut down with it.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Kills the server when the test ends, whatever happened.
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `path` as the inside of a JSON string. A Windows path has backslashes, which JSON reads as escapes.
fn json_path(path: &std::path::Path) -> String {
    path.display().to_string().replace('\\', "\\\\").replace('"', "\\\"")
}

/// Waits up to 30 seconds for `log` to contain `line`.
fn wait_for_log(log: &std::path::Path, line: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if text.contains(line) || Instant::now() > deadline {
            return text;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(unix)]
#[test]
fn the_server_starts_the_persisted_tasks_and_shuts_them_down_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let webroot = dir.path().join("web");
    std::fs::create_dir_all(&webroot).unwrap();
    std::fs::write(webroot.join("index.bxs"), "writeOutput( 'ok' );").unwrap();
    let tasks = dir.path().join("tasks.json");
    std::fs::write(
        &tasks,
        r#"[ { "task": "t", "scheduler": "bxschedule", "url": "http://127.0.0.1:1/x", "interval": "3600", "startDate": "2099-01-01" } ]"#,
    )
    .unwrap();
    let config = dir.path().join("cfg.json");
    std::fs::write(&config, format!("{{ \"scheduler\": {{ \"tasksFile\": \"{}\" }} }}", json_path(&tasks))).unwrap();
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_matchbox_server"))
            .args(["--port", "0", "--host", "127.0.0.1", "--webroot"])
            .arg(&webroot)
            .env("MATCHBOX_HOME", &home)
            .env("MATCHBOX_CONFIG", &config)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdout = BufReader::new(server.0.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert!(line.contains("listening on http://127.0.0.1:"), "{line}");

    let log = home.join("logs/scheduler.log");
    let started = wait_for_log(&log, "+ Scheduler Service started in [");
    for expected in ["+ Starting up Scheduler Service...", "+ Registered scheduler [bxschedule]", "+ Scheduler [bxschedule] started in ["] {
        assert!(started.contains(expected), "missing {expected:?} in\n{started}");
    }

    // SIGTERM: the server stops, and the scheduler service shuts down with it.
    let status = Command::new("kill").args(["-TERM", &server.0.id().to_string()]).status().unwrap();
    assert!(status.success());
    let ended = wait_for_log(&log, "+ Scheduler Service shutdown");
    assert!(ended.contains("+ Shutting down scheduler [bxschedule]"), "{ended}");
    assert!(ended.contains("+ Scheduler Service shutdown"), "{ended}");
    let deadline = Instant::now() + Duration::from_secs(30);
    while server.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the server did not exit after SIGTERM");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Sends `raw` to the server on `port` and returns the whole response.
fn http(port: u16, raw: &str) -> String {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    stream.write_all(raw.as_bytes()).unwrap();
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    response
}

/// Starts the server on `webroot` with `config`, returns it and its port.
fn start_server(home: &std::path::Path, webroot: &std::path::Path, config: &std::path::Path) -> (Server, u16, BufReader<std::process::ChildStdout>) {
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_matchbox_server"))
            .args(["--port", "0", "--host", "127.0.0.1", "--webroot"])
            .arg(webroot)
            .env("MATCHBOX_HOME", home)
            .env("MATCHBOX_CONFIG", config)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut stdout = BufReader::new(server.0.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert!(line.contains("listening on http://127.0.0.1:"), "{line}");
    let port = line.trim().rsplit(':').next().unwrap().parse::<u16>().unwrap();
    (server, port, stdout)
}

#[cfg(unix)]
#[test]
fn bx_schedule_in_a_request_reaches_the_one_scheduler_of_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let webroot = dir.path().join("web");
    std::fs::create_dir_all(&webroot).unwrap();
    // There is no tasks file when the server starts: the tag has to work all the same.
    let tasks = dir.path().join("tasks.json");
    std::fs::write(
        webroot.join("index.bxs"),
        r#"
        bx:schedule action="create" task="viaRequest" url="http://127.0.0.1:1/x" interval="3600" startDate="2099-01-01";
        bx:schedule action="list" result="tasks";
        writeOutput( tasks.len() & ":" & tasks[ 1 ].name );
        try {
            bx:schedule action="create" task="viaRequest" url="http://127.0.0.1:1/x" interval="3600" startDate="2099-01-01";
        } catch ( any e ) {
            writeOutput( "|" & e.type & "|" & e.message );
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        webroot.join("list.bxs"),
        "bx:schedule action=\"list\" result=\"tasks\";\nwriteOutput( tasks.len() & \":\" & tasks[ 1 ].name );\n",
    )
    .unwrap();
    let config = dir.path().join("cfg.json");
    std::fs::write(&config, format!("{{ \"scheduler\": {{ \"tasksFile\": \"{}\" }} }}", tasks.display())).unwrap();
    let (mut server, port, _stdout) = start_server(&home, &webroot, &config);

    let response = http(port, "GET /index.bxs HTTP/1.0\r\nHost: localhost\r\n\r\n");
    let body = response.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
    assert!(
        body.starts_with("1:viaRequest|Application|Task [viaRequest] already exists in scheduler [bxschedule]. Use action=\"update\" to overwrite it."),
        "{response}"
    );
    // The scheduler service holds the task and saved it: one scheduler for the whole server.
    assert!(std::fs::read_to_string(&tasks).unwrap_or_default().contains("viaRequest"), "the task is persisted");
    let log = wait_for_log(&home.join("logs/scheduler.log"), "+ Registered scheduler [bxschedule]");
    assert!(log.contains("+ Registered scheduler [bxschedule]"), "the scheduler service registered it: {log}");

    // A later request sees the same task: it is the scheduler's, not the first request's VM's.
    let again = http(port, "GET /list.bxs HTTP/1.0\r\nHost: localhost\r\n\r\n");
    assert!(again.ends_with("1:viaRequest"), "{again}");

    let status = Command::new("kill").args(["-TERM", &server.0.id().to_string()]).status().unwrap();
    assert!(status.success());
    let ended = wait_for_log(&home.join("logs/scheduler.log"), "+ Scheduler Service shutdown");
    assert!(ended.contains("+ Scheduler Service shutdown"), "{ended}");
    let deadline = Instant::now() + Duration::from_secs(30);
    while server.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the server did not exit after SIGTERM");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[test]
fn a_persisted_task_runs_its_template_in_the_scheduler_service_and_logs_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let webroot = dir.path().join("web");
    std::fs::create_dir_all(&webroot).unwrap();
    let marker = dir.path().join("ran.txt");
    std::fs::write(dir.path().join("job.bxs"), format!("fileWrite( \"{}\", \"template ran\" );\n", json_path(&marker))).unwrap();
    std::fs::write(dir.path().join("bad.bxs"), "throw( type = \"Application\", message = \"boom from the template\" );\n").unwrap();
    // `run` starts a task that is not due until 2099, so the test does not wait for a tick.
    std::fs::write(webroot.join("index.bxs"), "bx:schedule action=\"run\" task=\"good\";\nbx:schedule action=\"run\" task=\"bad\";\nwriteOutput( 'asked' );\n").unwrap();
    let task = |name: &str, file: &str| format!("{{ \"task\": \"{name}\", \"scheduler\": \"bxschedule\", \"path\": \"{}\", \"file\": \"{file}\", \"interval\": \"3600\", \"startDate\": \"2099-01-01\" }}", json_path(dir.path()));
    let tasks = dir.path().join("tasks.json");
    std::fs::write(&tasks, format!("[ {}, {} ]", task("good", "job.bxs"), task("bad", "bad.bxs"))).unwrap();
    let config = dir.path().join("cfg.json");
    std::fs::write(&config, format!("{{ \"scheduler\": {{ \"tasksFile\": \"{}\" }} }}", json_path(&tasks))).unwrap();
    let (_server, port, _stdout) = start_server(&home, &webroot, &config);

    let response = http(port, "GET /index.bxs HTTP/1.0\r\nHost: localhost\r\n\r\n");
    assert!(response.ends_with("asked"), "{response}");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(std::fs::read_to_string(&marker).unwrap_or_default(), "template ran", "the task's template did not run");
    let log = wait_for_log(&home.join("logs/scheduler.log"), "Task [bxschedule.bad] has failed with");
    assert!(log.contains("Task [bxschedule.bad] has failed with") && log.contains("boom from the template"), "{log}");
}
