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

/// A scratch directory with a `cfg.json` that points `scheduler.tasksFile` at `tasks.json` in it.
fn report_dir(name: &str, tasks: Option<&str>) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("mb-report-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(dir.join("cfg.json"), format!("{{ \"scheduler\": {{ \"tasksFile\": \"{}\" }} }}", dir.join("tasks.json").display())).unwrap();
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
