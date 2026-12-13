//! A persisted scheduled task that runs a template works in a native binary as it does from source: the runner
//! has `__bxIncludeTemplate`, served from the templates packed into the program, and a task that fails is logged.

use std::{fs, path::{Path, PathBuf}, process::Command};

/// `path` as the inside of a JSON string. A Windows path has backslashes, which JSON reads as escapes.
fn json_path(path: &Path) -> String {
    path.display().to_string().replace('\\', "\\\\").replace('"', "\\\"")
}

/// The real path of `path`, as a plain path on Windows: `canonicalize` gives a `\\?\` path there, which keeps `/` as a
/// character, and the runtime joins its home with `/` (`${boxlang-home}/logs`), so such a home is not usable (os error
/// 123). On macOS the real path matters: the temporary folder is a link, and the working folder a program sees is the
/// real one, so a template named through the link would not be found among the packed ones.
fn real_path(path: &Path) -> PathBuf {
    let real = fs::canonicalize(path).unwrap();
    match real.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(plain) if !plain.starts_with("UNC") => PathBuf::from(plain),
        _ => real,
    }
}

/// A scratch app folder with the entry script, two task templates, the tasks file and a config that names it.
fn app(name: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("matchbox-sched-tpl-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("app")).unwrap();
    fs::create_dir_all(dir.join("home")).unwrap();
    let dir = real_path(&dir);
    let app = dir.join("app");
    let marker = dir.join("ran.txt");
    fs::write(
        app.join("main.bxs"),
        "bx:schedule action=\"run\" task=\"good\";\nbx:schedule action=\"run\" task=\"bad\";\nsleep( 1500 );\nschedulerShutdown( \"bxschedule\" );\nprintln( \"done\" );\n",
    )
    .unwrap();
    fs::write(app.join("job.bxs"), format!("fileWrite( \"{}\", \"template ran\" );\n", json_path(&marker))).unwrap();
    fs::write(app.join("bad.bxs"), "throw( type = \"Application\", message = \"boom from the template\" );\n").unwrap();
    let task = |n: &str, file: &str| format!("{{ \"task\": \"{n}\", \"scheduler\": \"bxschedule\", \"path\": \"{}\", \"file\": \"{file}\", \"interval\": \"3600\", \"startDate\": \"2099-01-01\" }}", json_path(&app));
    fs::write(dir.join("tasks.json"), format!("[ {}, {} ]", task("good", "job.bxs"), task("bad", "bad.bxs"))).unwrap();
    fs::write(dir.join("cfg.json"), format!("{{ \"scheduler\": {{ \"tasksFile\": \"{}\" }} }}", json_path(&dir.join("tasks.json")))).unwrap();
    (dir, marker)
}

#[test]
fn a_native_binary_runs_a_persisted_task_that_names_a_template() {
    let (dir, marker) = app("native");
    let exe = dir.join(if cfg!(windows) { "program.exe" } else { "program" });
    let built = Command::new(env!("CARGO_BIN_EXE_matchbox"))
        .current_dir(dir.join("app"))
        .args(["--target", "native", "--output", exe.to_str().unwrap(), "main.bxs"])
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // The templates are in the program: the task runs them with the files gone from disk.
    fs::remove_file(dir.join("app/job.bxs")).unwrap();
    fs::remove_file(dir.join("app/bad.bxs")).unwrap();

    let out = Command::new(&exe)
        .current_dir(dir.join("app"))
        .env("MATCHBOX_HOME", dir.join("home"))
        .env("MATCHBOX_CONFIG", dir.join("cfg.json"))
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.contains("done"), "{text}");
    assert_eq!(fs::read_to_string(&marker).unwrap_or_default(), "template ran", "the task's template did not run: {text}");
    let log = fs::read_to_string(dir.join("home/logs/scheduler.log")).unwrap_or_default();
    assert!(log.contains("[ERROR]") && log.contains("Task [bxschedule.bad] has failed with") && log.contains("boom from the template"), "{log}");
    let _ = fs::remove_dir_all(dir);
}
