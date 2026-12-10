//! The runtime announces BoxLang's lifecycle events to interceptors.

use std::{fs, process::Command};

/// Runs `matchbox` in `dir` with `args` and returns what it printed.
fn run(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_matchbox")).args(args).current_dir(dir).output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// A module's interceptor hears `onConfigurationLoad` and `onRuntimeStart` before the program body and `onRuntimeShutdown`
/// after it, with `force` and the `boxRuntime` object, as BoxLang's modules do.
#[test]
fn a_module_hears_the_start_and_the_shutdown_around_the_program() {
    let dir = tempfile::tempdir().unwrap();
    let module = dir.path().join("module");
    fs::create_dir_all(module.join("interceptors")).unwrap();
    fs::write(module.join("ModuleConfig.bx"), r#"
class {
    function configure() {
        interceptors = [ { class: "interceptors.Lifecycle", properties: {} } ];
    }
}
"#)
    .unwrap();
    fs::write(
        module.join("interceptors/Lifecycle.bx"),
        r#"
class {
    function onConfigurationLoad( data ) { println( "config " & isStruct( data.config ) ); }
    function onRuntimeStart( data ) { println( "start [" & data.keyList() & "]" ); }
    function onRuntimeShutdown( data ) { println( "shutdown force=" & data.force & " runtime=" & !isNull( data.runtime ) ); }
}
"#,
    )
    .unwrap();
    fs::write(dir.path().join("app.bxs"), r#"println( "body" );"#).unwrap();
    let text = run(dir.path(), &["--module", "module", "app.bxs"]);
    assert_eq!(text.lines().collect::<Vec<_>>(), vec!["config true", "start []", "body", "shutdown force=false runtime=true"], "{text}");
}

/// A script that registers its own listener hears the shutdown, not the start (which came first).
#[test]
fn a_script_listener_hears_the_shutdown_only() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("app.bxs"),
        r#"
boxRegisterInterceptor( ( data ) => { println( "start" ); }, "onRuntimeStart" );
boxRegisterInterceptor( ( data ) => { println( "shutdown force=" & data.force ); }, "onRuntimeShutdown" );
println( "body" );
"#,
    )
    .unwrap();
    let text = run(dir.path(), &["app.bxs"]);
    assert_eq!(text.lines().collect::<Vec<_>>(), vec!["body", "shutdown force=false"], "{text}");
}
