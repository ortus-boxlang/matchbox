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
