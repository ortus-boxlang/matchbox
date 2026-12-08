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
