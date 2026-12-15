//! `matchbox module:<name> args` and `matchbox <name> args` run `ModuleConfig.main( args )`, as
//! `boxlang module:<name> args` does. The expectations were recorded from BoxLang 1.20.1: only the words
//! after the module name reach `main`, `--help`/`-h`/`--version`/`-v` among them; the integer `main`
//! returns is the exit code and anything else exits 0; a throw, a missing `main` and an unknown module
//! exit 1.
#![cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// Runs the `matchbox` CLI in `dir`.
fn matchbox(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_matchbox"))
        .current_dir(dir)
        .env("MATCHBOX_NATIVE_CACHE", dir.join("cache"))
        .env_remove("MATCHBOX_MODULES_HOME")
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Writes module `folder` with the given `ModuleConfig.bx` class body and `box.json` text.
fn write_module(root: &Path, folder: &str, body: &str, box_json: Option<&str>) -> PathBuf {
    let module = root.join(folder);
    fs::create_dir_all(module.join("models")).unwrap();
    fs::write(module.join("ModuleConfig.bx"), format!("class {{ {body} }}")).unwrap();
    fs::write(module.join("models/Launcher.bx"), "class { function run() { return 'launched'; } }").unwrap();
    if let Some(json) = box_json {
        fs::write(module.join("box.json"), json).unwrap();
    }
    module
}

/// A module whose `main` prints its arguments as JSON and returns 3.
const SAMPLE: &str = r#"
    this.mapping = "sampleapp";
    function configure() { println( "configure" ); }
    function onLoad() { println( "onLoad" ); }
    function main( args ) { println( "main " & jsonSerialize( args ) ); return 3; }
"#;

/// The output lines and exit code of a run.
fn run(dir: &Path, args: &[&str]) -> (Vec<String>, Option<i32>, String) {
    let output = matchbox(dir, args);
    (text(&output.stdout).lines().map(str::to_owned).collect(), output.status.code(), text(&output.stderr))
}

#[test]
fn main_gets_the_words_after_the_module_name_and_its_integer_is_the_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let module = write_module(dir.path(), "sampleapp", SAMPLE, None);
    let module = module.to_str().unwrap();
    for (args, expected) in [
        (vec!["module:sampleapp", "a", "b", "--x"], r#"main ["a","b","--x"]"#),
        (vec!["module:sampleapp"], "main []"),
        (vec!["module:SAMPLEAPP", "x"], r#"main ["x"]"#),
        (vec!["module:sampleapp", "--help"], r#"main ["--help"]"#),
        (vec!["module:sampleapp", "-h"], r#"main ["-h"]"#),
        (vec!["module:sampleapp", "--version"], r#"main ["--version"]"#),
        (vec!["module:sampleapp", "-v"], r#"main ["-v"]"#),
    ] {
        let mut full = vec!["--module", module];
        full.extend(args);
        let (lines, code, stderr) = run(dir.path(), &full);
        assert_eq!(lines, ["configure", "onLoad", expected], "{full:?}\n{stderr}");
        assert_eq!(code, Some(3), "{full:?}");
    }
}

#[test]
fn a_bare_module_name_runs_main_and_wins_over_a_file_of_the_same_name() {
    let dir = tempfile::tempdir().unwrap();
    let module = write_module(&dir.path().join("mods"), "sampleapp", SAMPLE, None);
    fs::write(dir.path().join("sampleapp"), "println( 'file' );").unwrap();
    fs::create_dir(dir.path().join("sampleapp.d")).unwrap();
    let (lines, code, stderr) = run(dir.path(), &["--module", module.to_str().unwrap(), "sampleapp", "a", "b"]);
    assert_eq!(lines, ["configure", "onLoad", r#"main ["a","b"]"#], "{stderr}");
    assert_eq!(code, Some(3));
}

#[test]
fn a_script_is_still_a_script_when_no_module_has_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let module = write_module(dir.path(), "sampleapp", SAMPLE, None);
    fs::write(dir.path().join("tool.bxs"), "println( 'script' );").unwrap();
    let (lines, code, _) = run(dir.path(), &["--module", module.to_str().unwrap(), "tool.bxs"]);
    assert_eq!(&lines[2..], ["script"]);
    assert_eq!(code, Some(0));
}

#[test]
fn a_void_or_non_integer_main_exits_zero() {
    let dir = tempfile::tempdir().unwrap();
    let void = write_module(dir.path(), "voidapp", "function main( args ) { println( 'void' ); }", None);
    let text_result = write_module(dir.path(), "textapp", "function main( args ) { return 'x'; }", None);
    let (lines, code, _) = run(dir.path(), &["--module", void.to_str().unwrap(), "module:voidapp"]);
    assert_eq!((lines, code), (vec!["void".to_string()], Some(0)));
    let (_, code, _) = run(dir.path(), &["--module", text_result.to_str().unwrap(), "module:textapp"]);
    assert_eq!(code, Some(0));
}

#[test]
fn a_throw_a_missing_main_and_an_unknown_module_exit_one() {
    let dir = tempfile::tempdir().unwrap();
    let thrower = write_module(dir.path(), "thrower", "function main( args ) { throw 'boom'; }", None);
    let bare = write_module(dir.path(), "nomain", "", None);
    let (_, code, stderr) = run(dir.path(), &["--module", thrower.to_str().unwrap(), "module:thrower"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("boom"), "{stderr}");
    let (_, code, stderr) = run(dir.path(), &["--module", bare.to_str().unwrap(), "module:nomain"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("Module is not executable. It must have a 'main' method in its ModuleConfig.bx descriptor."), "{stderr}");
    let (_, code, stderr) = run(dir.path(), &["--module", bare.to_str().unwrap(), "module:nope"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("Can't execute module [nope] as it does not exist. Loaded modules are: [nomain]"), "{stderr}");
}

/// BoxLang names a module by `box.json` `boxlang.moduleName`, else its folder; `this.mapping` only sets the
/// class path (`bxModules.<mapping>`), so it never names the module for `module:<name>`.
#[test]
fn the_module_name_is_box_json_module_name_else_the_folder_and_never_this_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let body = r#"this.mapping = "mapz"; function main( args ) { println( "ranz" ); }"#;
    let module = write_module(dir.path(), "folderz", body, Some(r#"{"boxlang":{"moduleName":"namez"}}"#));
    let module = module.to_str().unwrap();
    let (lines, code, _) = run(dir.path(), &["--module", module, "module:namez"]);
    assert_eq!((lines, code), (vec!["ranz".to_string()], Some(0)));
    for wrong in ["module:folderz", "module:mapz"] {
        let (_, code, stderr) = run(dir.path(), &["--module", module, wrong]);
        assert_eq!(code, Some(1), "{wrong}");
        assert!(stderr.contains("does not exist. Loaded modules are: [namez]"), "{wrong}: {stderr}");
    }
    fs::write(dir.path().join("classes.bxs"), "println( new bxModules.mapz.models.Launcher().run() );").unwrap();
    let (lines, code, stderr) = run(dir.path(), &["--module", module, "classes.bxs"]);
    assert_eq!((lines.last().map(String::as_str), code), (Some("launched"), Some(0)), "{stderr}");
}

#[test]
fn module_config_is_instantiable_like_any_class() {
    let dir = tempfile::tempdir().unwrap();
    let module = write_module(dir.path(), "sampleapp", SAMPLE, None);
    fs::write(dir.path().join("new.bxs"), "c = new bxModules.sampleapp.ModuleConfig(); println( 'ctor ok' ); c.main( [ 'z' ] );").unwrap();
    let (lines, _, stderr) = run(dir.path(), &["--module", module.to_str().unwrap(), "new.bxs"]);
    assert_eq!(&lines[2..], ["ctor ok", r#"main ["z"]"#], "{stderr}");
}

#[test]
fn a_native_build_of_a_module_entry_runs_main_with_its_own_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let module = write_module(dir.path(), "sampleapp", SAMPLE, None);
    let app = dir.path().join("app");
    let build = matchbox(dir.path(), &["--target", "native", "--module", module.to_str().unwrap(), "--output", app.to_str().unwrap(), "module:sampleapp"]);
    assert!(build.status.success(), "{}", text(&build.stderr));
    let output = Command::new(&app).current_dir(dir.path()).args(["x", "--help"]).output().unwrap();
    assert_eq!(text(&output.stdout).lines().collect::<Vec<_>>(), ["configure", "onLoad", r#"main ["x","--help"]"#]);
    assert_eq!(output.status.code(), Some(3));
}

#[test]
fn a_native_build_of_a_module_without_main_fails_at_build_time() {
    let dir = tempfile::tempdir().unwrap();
    let module = write_module(dir.path(), "nomain", "", None);
    let app = dir.path().join("app");
    let build = matchbox(dir.path(), &["--target", "native", "--module", module.to_str().unwrap(), "--output", app.to_str().unwrap(), "module:nomain"]);
    assert!(!build.status.success());
    assert!(text(&build.stderr).contains("It must have a 'main' method"), "{}", text(&build.stderr));
    assert!(!app.exists());
}
