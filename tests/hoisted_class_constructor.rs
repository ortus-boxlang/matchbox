//! A hoisted function that runs `new Name()` on a class declared later in the same script
//! calls the class's `init()`, as it did before functions were hoisted.

use std::{fs, path::PathBuf, process::Command};

/// Writes `body` to `main.bxs` in a fresh directory under the temp dir and returns the directory.
///
/// # Arguments
/// * `body` - The script source.
fn project(body: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "matchbox-hoisted-class-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("main.bxs"), body).unwrap();
    dir
}

/// Runs the `matchbox` binary on `main.bxs` inside `dir` and returns (success, stdout, stderr).
///
/// # Arguments
/// * `dir` - The directory made by [`project`].
fn run(dir: &PathBuf) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_matchbox"))
        .current_dir(dir)
        .arg("main.bxs")
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// `new Writer()` inside a hoisted function runs `Writer.init()`, and `new Child()` runs the
/// `init()` that `Child` inherits from `Base`. Before the fix both returned objects whose
/// `init()` never ran, so the values it sets were null (the browser bundle tests
/// `browser_bundle_js_array_indexing` and `browser_bundle_js_import_constructor_inside_class`
/// failed the same way).
#[test]
fn a_hoisted_function_calls_init_of_a_class_declared_later() {
    let dir = project(
        r#"class Base {
            function init() { variables.ready = "yes"; return this; }
            function isReady() { return variables.ready; }
        }
        class Child extends="Base" {}
        class Writer {
            function init() { variables.n = 42; return this; }
            function get() { return variables.n; }
        }
        function make() { return new Writer().get(); }
        function makeChild() { return new Child().isReady(); }
        println( "own=" & make() );
        println( "inherited=" & makeChild() );"#,
    );
    let (ok, out, err) = run(&dir);
    assert!(ok, "{err}");
    assert!(out.contains("own=42"), "{out}");
    assert!(out.contains("inherited=yes"), "{out}");
}
