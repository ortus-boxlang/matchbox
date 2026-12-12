//! A native build compiles every template under the entry script's folder and its mappings into the program, and
//! `include` serves them through the one path resolver, with no parser or compiler in the runner.

use std::{fs, path::{Path, PathBuf}, process::Command};

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("matchbox-packed-{}-{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    for (file, body) in files {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    fs::canonicalize(&dir).unwrap()
}

fn run(program: &Path, cwd: &Path, args: &[&str]) -> (bool, String) {
    let output = Command::new(program).current_dir(cwd).args(args).output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    (output.status.success(), text.replace('\\', "/"))
}

/// Builds `main.bxs` of `app` (from `app`) to a native program in `out` and returns its path.
fn build(app: &Path, out: &Path) -> PathBuf {
    fs::create_dir_all(out).unwrap();
    let exe = out.join(if cfg!(windows) { "program.exe" } else { "program" });
    let (ok, text) = run(Path::new(env!("CARGO_BIN_EXE_matchbox")), app, &["--target", "native", "--output", exe.to_str().unwrap(), "main.bxs"]);
    assert!(ok, "{text}");
    exe
}

const MAIN: &str = r#"
include "views/page.bxm";
println( "" );
include "/Views/PAGE.bxm";
println( "" );
include "/EXT/widget.bxm";
println( "" );
try { include "views/nope.bxm"; } catch ( any e ) { println( "missing=" & e.message ); }
"#;

fn app(name: &str) -> PathBuf {
    project(
        name,
        &[
            ("app/main.bxs", MAIN),
            ("app/boxlang.json", r#"{ "mappings": { "/ext": "${user-dir}/../ext" } }"#),
            // tags, a prelude function main.bxs never calls, and a relative include inside a packed template
            ("app/views/page.bxm", "<bx:set total = arraySum( [ 1, 2, 3 ] )><bx:output>page total=#total# </bx:output><bx:script>include 'part.bxm';</bx:script>"),
            ("app/views/part.bxm", "<bx:output>part(<bx:script>include 'deep/leaf.bxm';</bx:script>)</bx:output>"),
            ("app/views/deep/leaf.bxm", "<bx:output>leaf</bx:output>"),
            // a mapping outside the entry folder, with a relative include inside it
            ("ext/widget.bxm", "<bx:output>widget+</bx:output><bx:script>include 'sub/inner.bxm';</bx:script>"),
            ("ext/sub/inner.bxm", "<bx:output>inner</bx:output><bx:script>include 'sibling.bxm';</bx:script>"),
            ("ext/sub/sibling.bxm", "<bx:output>+sibling</bx:output>"),
        ],
    )
}

#[test]
fn a_native_program_runs_its_templates_from_another_folder() {
    let root = app("another-folder");
    let exe = build(&root.join("app"), &root.join("out"));
    let elsewhere = project("elsewhere", &[("keep.txt", "")]);
    let moved = elsewhere.join(exe.file_name().unwrap());
    fs::rename(&exe, &moved).or_else(|_| fs::copy(&exe, &moved).map(|_| ())).unwrap();
    // the folders the program was built from are gone: it has to serve every template itself
    fs::remove_dir_all(&root).unwrap();
    assert!(!root.exists());

    let (ok, text) = run(&moved, &elsewhere, &[]);
    assert!(ok, "{text}");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "page total=6 part(leaf)", "{text}");
    assert_eq!(lines[1], "page total=6 part(leaf)", "case-insensitive lookup: {text}");
    assert_eq!(lines[2], "widget+inner+sibling", "non-root mapping: {text}");
    assert!(lines[3].starts_with("missing=Include file not found: "), "{text}");
    assert!(lines[3].ends_with("views/nope.bxm"), "{text}");
}

#[test]
fn the_runner_has_no_parser_or_compiler() {
    let root = app("no-compiler");
    let exe = build(&root.join("app"), &root.join("out"));
    // the compiler's prelude source is the marker: it is linked in only where the compiler is
    let marker = b"function arrayToList(array, delimiter";
    let contains = |bytes: &[u8]| bytes.windows(marker.len()).any(|w| w == marker);
    assert!(contains(&fs::read(env!("CARGO_BIN_EXE_matchbox")).unwrap()), "control: the CLI carries the compiler");
    assert!(!contains(&fs::read(&exe).unwrap()), "the native program carries a compiler");
}
