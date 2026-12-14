//! `matchbox file.bxs`: the process ends when the script's main fiber does, whatever threads still run.

use std::{fs, process::Command, time::Duration};

/// Runs `source` as a script and returns whether it exited within `limit`, with its stdout.
fn run(name: &str, source: &str, limit: Duration) -> (bool, String) {
    let dir = std::env::temp_dir().join(format!("matchbox-main-exit-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    fs::write(&path, source).unwrap();
    let home = dir.join("home");
    let mut child = Command::new(env!("CARGO_BIN_EXE_matchbox"))
        .arg(&path)
        .env("MATCHBOX_HOME", home)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            let output = child.wait_with_output().unwrap();
            return (true, String::from_utf8_lossy(&output.stdout).into_owned());
        }
        if start.elapsed() > limit {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            return (false, String::from_utf8_lossy(&output.stdout).into_owned());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_looping_thread_does_not_keep_the_script_alive() {
    let (exited, out) = run(
        "loop.bxs",
        "ticks = { n: 0 };\nthreadNew( () => { while( true ) { ticks.n++; sleep( 10 ); } }, {}, \"looper\" );\nsleep( 100 );\nprintln( \"main done\" );\n",
        Duration::from_secs(10),
    );
    assert!(exited, "the script did not end with its main fiber: {out}");
    assert!(out.contains("main done"), "{out}");
}

#[test]
fn a_busy_thread_does_not_starve_main() {
    let (exited, out) = run(
        "busy.bxs",
        "c = { n: 0 };\nthreadNew( () => { while( true ) { c.n++; } }, {}, \"busy\" );\nsleep( 50 );\nprintln( \"main resumed \" & ( c.n > 0 ) );\n",
        Duration::from_secs(10),
    );
    assert!(exited, "main never got the CPU back from the busy thread: {out}");
    assert!(out.contains("main resumed true"), "{out}");
}
