//! `.bxb` module bundles: build a module with `matchbox --build-module`, install the file after an app was
//! built, and check the small native runner loads it without a compiler.
#![cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
use matchbox_vm::module_bundle::ModuleBundle;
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

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "status={}\nstdout={}\nstderr={}",
        output.status,
        text(&output.stdout),
        text(&output.stderr)
    );
}

/// A module `name` in `root/name` with one BIF, `<Name>Hi()`, that returns `greeting` and the module's own
/// `templates/hello.txt` resource.
fn write_module(root: &Path, name: &str, greeting: &str) -> PathBuf {
    let module = root.join(name);
    fs::create_dir_all(module.join("bifs")).unwrap();
    fs::create_dir_all(module.join("resources/templates")).unwrap();
    fs::write(module.join("ModuleConfig.bx"), "class { function configure() {} }").unwrap();
    let bif = format!("{}{}Hi", name[..1].to_uppercase(), &name[1..]);
    fs::write(
        module.join(format!("bifs/{bif}.bx")),
        format!(r#"class {{ function invoke() {{ return "{greeting}:" & resourceRead( "templates/hello.txt@{name}" ); }} }}"#),
    )
    .unwrap();
    fs::write(module.join("resources/templates/hello.txt"), format!("{name} file")).unwrap();
    module
}

/// Builds `module` into `output` and returns the CLI result.
fn build_module(dir: &Path, module: &Path, output: &Path, extra: &[&str]) -> Output {
    let mut args = vec!["--build-module", module.to_str().unwrap(), "--output", output.to_str().unwrap()];
    args.extend_from_slice(extra);
    matchbox(dir, &args)
}

/// Builds a native app from `script` that loads bundles from `home`; returns the app path.
fn build_app(dir: &Path, script: &str, home: &Path, extra: &[&str]) -> PathBuf {
    fs::write(dir.join("app.bxs"), script).unwrap();
    let app = dir.join(if cfg!(windows) { "app.exe" } else { "app" });
    let mut args = vec!["--target", "native", "--modules-home", home.to_str().unwrap(), "--output", app.to_str().unwrap()];
    args.extend_from_slice(extra);
    args.push("app.bxs");
    success(&matchbox(dir, &args));
    app
}

fn run_app(dir: &Path, app: &Path) -> Output {
    Command::new(app)
        .current_dir(dir)
        .env("MATCHBOX_NATIVE_CACHE", dir.join("cache"))
        .env_remove("MATCHBOX_MODULES_HOME")
        .output()
        .unwrap()
}

#[test]
fn two_bundles_built_separately_load_into_an_app_built_without_them() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    // Built on their own, so both would have been module 0 under position-based names.
    let src = dir.path().join("src");
    let alpha = write_module(&src, "alpha", "A");
    let beta = write_module(&src, "beta", "B");
    success(&build_module(dir.path(), &alpha, &home.join("alpha.bxb"), &[]));
    success(&build_module(dir.path(), &beta, &home.join("beta.bxb"), &[]));
    // Build the app while its modules home is empty, and install the bundles afterwards.
    let empty = dir.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    let app = build_app(dir.path(), "println( alphaHi() & '|' & betaHi() );", &empty, &[]);
    let failed = run_app(dir.path(), &app);
    assert!(!failed.status.success(), "alphaHi must not exist before the module is installed");
    // Install after the build: the same app now sees both modules.
    for name in ["alpha.bxb", "beta.bxb"] {
        fs::copy(home.join(name), empty.join(name)).unwrap();
    }
    let output = run_app(dir.path(), &app);
    success(&output);
    assert_eq!(text(&output.stdout).trim(), "A:alpha file|B:beta file");
}

#[test]
fn the_app_does_not_need_the_compiler() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let module = write_module(&dir.path().join("src"), "greeter", "hi");
    success(&build_module(dir.path(), &module, &home.join("greeter.bxb"), &[]));
    let app = build_app(dir.path(), "println( greeterHi() );", &home, &[]);
    let output = run_app(dir.path(), &app);
    success(&output);
    assert_eq!(text(&output.stdout).trim(), "hi:greeter file");
    // The runner stub is the VM alone; the full executable also holds the compiler.
    let full = fs::metadata(env!("CARGO_BIN_EXE_matchbox")).unwrap().len();
    let small = fs::metadata(&app).unwrap().len();
    assert!(small * 2 < full, "app is {small} bytes, the full matchbox is {full}");
}

#[test]
fn three_levels_of_nested_modules_build_into_one_bundle() {
    let dir = tempfile::tempdir().unwrap();
    let outer = write_module(&dir.path().join("src"), "outer", "O");
    let middle = write_module(&outer.join("modules"), "middle", "M");
    write_module(&middle.join("modules"), "inner", "I");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let output = build_module(dir.path(), &outer, &home.join("outer.bxb"), &[]);
    success(&output);
    assert!(text(&output.stdout).contains("3 module(s)"), "{}", text(&output.stdout));
    let bundle = ModuleBundle::from_bytes(&fs::read(home.join("outer.bxb")).unwrap()).unwrap();
    let names: Vec<_> = bundle.modules.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["outer", "middle", "inner"]);
    assert_eq!(bundle.modules[2].parent_module.as_deref(), Some("middle"));
    let app = build_app(dir.path(), "println( outerHi() & '|' & middleHi() & '|' & innerHi() );", &home, &[]);
    let output = run_app(dir.path(), &app);
    success(&output);
    assert_eq!(text(&output.stdout).trim(), "O:outer file|M:middle file|I:inner file");
}

#[test]
fn a_bundle_inside_another_modules_modules_folder_is_merged() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    let child = write_module(&src, "child", "C");
    let child_bundle = dir.path().join("child.bxb");
    success(&build_module(dir.path(), &child, &child_bundle, &[]));
    let parent = write_module(&src, "parent", "P");
    fs::create_dir_all(parent.join("modules")).unwrap();
    fs::copy(&child_bundle, parent.join("modules/child.bxb")).unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let output = build_module(dir.path(), &parent, &home.join("parent.bxb"), &[]);
    success(&output);
    assert!(text(&output.stdout).contains("2 module(s)"), "{}", text(&output.stdout));
    let bundle = ModuleBundle::from_bytes(&fs::read(home.join("parent.bxb")).unwrap()).unwrap();
    assert_eq!(bundle.modules[0].nested_modules, ["child"]);
    assert_eq!(bundle.modules[1].parent_module.as_deref(), Some("parent"));
    let app = build_app(dir.path(), "println( parentHi() & '|' & childHi() );", &home, &[]);
    let output = run_app(dir.path(), &app);
    success(&output);
    assert_eq!(text(&output.stdout).trim(), "P:parent file|C:child file");
}

#[test]
fn a_module_built_into_the_app_wins_over_an_installed_bundle() {
    let dir = tempfile::tempdir().unwrap();
    let builtin = write_module(&dir.path().join("builtin"), "greeter", "builtin");
    let installed = write_module(&dir.path().join("installed"), "greeter", "installed");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    success(&build_module(dir.path(), &installed, &home.join("greeter.bxb"), &[]));
    let app = build_app(dir.path(), "println( greeterHi() );", &home, &["--module", builtin.to_str().unwrap()]);
    let output = run_app(dir.path(), &app);
    success(&output);
    assert_eq!(text(&output.stdout).trim(), "builtin:greeter file");
    assert!(text(&output.stderr).contains("wins"), "{}", text(&output.stderr));
}

#[test]
fn two_installed_bundles_with_the_same_module_name_are_an_error_naming_both_files() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let module = write_module(&dir.path().join("src"), "greeter", "x");
    success(&build_module(dir.path(), &module, &home.join("one.bxb"), &[]));
    fs::copy(home.join("one.bxb"), home.join("two.bxb")).unwrap();
    let app = build_app(dir.path(), "println( 1 );", &home, &[]);
    let output = run_app(dir.path(), &app);
    assert!(!output.status.success());
    let stderr = text(&output.stderr);
    assert!(stderr.contains("one.bxb") && stderr.contains("two.bxb") && stderr.contains("greeter"), "{stderr}");
}

#[test]
fn damaged_and_foreign_files_fail_with_a_message_that_names_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    let module = write_module(&src, "greeter", "x");
    let good = dir.path().join("good.bxb");
    success(&build_module(dir.path(), &module, &good, &[]));
    let good_bytes = fs::read(&good).unwrap();
    let bundle = ModuleBundle::from_bytes(&good_bytes).unwrap();

    let mut wrong_target = bundle.clone();
    wrong_target.target = Some("riscv64-unknown-none".into());
    let mut wrong_version = bundle.clone();
    wrong_version.matchbox_version = "0.0.1".into();
    // a program built with --build, not a module
    fs::write(dir.path().join("prog.bxs"), "println( 1 );").unwrap();
    success(&matchbox(dir.path(), &["--build", "--output", "prog.bxb", "prog.bxs"]));

    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("garbage.bxb", b"this is not a bundle".to_vec(), "not a MatchBox module bundle"),
        ("truncated.bxb", good_bytes[..good_bytes.len() / 2].to_vec(), "corrupt or truncated"),
        ("target.bxb", wrong_target.to_bytes().unwrap(), "built for riscv64-unknown-none"),
        ("version.bxb", wrong_version.to_bytes().unwrap(), "built with MatchBox 0.0.1"),
        ("prog.bxb", fs::read(dir.path().join("prog.bxb")).unwrap(), "not a module bundle"),
    ];
    let app_home = dir.path().join("home");
    fs::create_dir_all(&app_home).unwrap();
    let app = build_app(dir.path(), "println( 1 );", &app_home, &[]);
    for (file, bytes, expected) in cases {
        let _ = fs::remove_dir_all(&app_home);
        fs::create_dir_all(&app_home).unwrap();
        fs::write(app_home.join(file), bytes).unwrap();
        let output = run_app(dir.path(), &app);
        assert!(!output.status.success(), "{file} should not load");
        let stderr = text(&output.stderr);
        assert!(stderr.contains(file) && stderr.contains(expected), "{file}: {stderr}");
    }
}

#[test]
fn a_source_module_in_the_home_is_skipped_with_a_notice_and_the_app_still_starts() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let module = write_module(&dir.path().join("src"), "greeter", "ok");
    success(&build_module(dir.path(), &module, &home.join("greeter.bxb"), &[]));
    write_module(&home, "notes", "source");
    let app = build_app(dir.path(), "println( greeterHi() );", &home, &[]);
    let output = run_app(dir.path(), &app);
    success(&output);
    assert_eq!(text(&output.stdout).trim(), "ok:greeter file");
    let stderr = text(&output.stderr);
    assert!(stderr.contains("Skipping source module 'notes'") && stderr.contains("--build-module"), "{stderr}");
}

#[test]
fn the_environment_replaces_the_modules_home_of_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let built_with = dir.path().join("built-with");
    let other = dir.path().join("other");
    fs::create_dir_all(&built_with).unwrap();
    fs::create_dir_all(&other).unwrap();
    let module = write_module(&dir.path().join("src"), "greeter", "env");
    success(&build_module(dir.path(), &module, &other.join("greeter.bxb"), &[]));
    let app = build_app(dir.path(), "println( greeterHi() );", &built_with, &[]);
    let output = Command::new(&app)
        .current_dir(dir.path())
        .env("MATCHBOX_NATIVE_CACHE", dir.path().join("cache"))
        .env("MATCHBOX_MODULES_HOME", &other)
        .output()
        .unwrap();
    success(&output);
    assert_eq!(text(&output.stdout).trim(), "env:greeter file");
}

#[test]
fn a_bundle_has_no_source_no_build_machine_path_and_documentation_only_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let module = write_module(&dir.path().join("src"), "greeter", "x");
    fs::write(
        module.join("bifs/GreeterHi.bx"),
        "// SECRETMARKER\nclass { function invoke() { return 1; } }",
    )
    .unwrap();
    fs::write(module.join("ModuleConfig.bx"), "/** NOTEMARKER */\nclass { function configure() {} }").unwrap();
    let stripped = dir.path().join("stripped.bxb");
    let kept = dir.path().join("kept.bxb");
    success(&build_module(dir.path(), &module, &stripped, &[]));
    success(&build_module(dir.path(), &module, &kept, &["--keep-documentation"]));
    let contains = |bytes: &[u8], needle: &str| bytes.windows(needle.len()).any(|w| w == needle.as_bytes());
    let stripped_bytes = fs::read(&stripped).unwrap();
    let kept_bytes = fs::read(&kept).unwrap();
    for bytes in [&stripped_bytes, &kept_bytes] {
        assert!(!contains(bytes, "SECRETMARKER") && !contains(bytes, "function configure"));
    }
    assert!(!contains(&stripped_bytes, "NOTEMARKER") && contains(&kept_bytes, "NOTEMARKER"));
    let build_dir = dir.path().to_str().unwrap();
    assert!(!contains(&stripped_bytes, build_dir) && !contains(&kept_bytes, build_dir), "the build machine path leaked");
    assert!(contains(&stripped_bytes, "bxModules/greeter/ModuleConfig.bx"));
}

#[test]
fn resources_are_per_module_and_can_be_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    let alpha = write_module(&src, "alpha", "A");
    let beta = write_module(&src, "beta", "B");
    // a file read outside resources/ is not packed, and the build says so
    fs::write(alpha.join("stray.json"), "{}").unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let output = build_module(dir.path(), &alpha, &home.join("alpha.bxb"), &[]);
    success(&output);
    assert!(text(&output.stderr).contains("stray.json"), "{}", text(&output.stderr));
    success(&build_module(dir.path(), &beta, &home.join("beta.bxb"), &["--no-resources"]));
    let script = r#"
        println( resourceRead( "templates/hello.txt@alpha" ) );
        println( resourceExists( "templates/hello.txt@beta" ) );
        println( resourceExists( "templates/hello.txt" ) );
        println( resourceList( "templates@alpha" ).toList() );
    "#;
    let app = build_app(dir.path(), script, &home, &[]);
    let output = run_app(dir.path(), &app);
    success(&output);
    let lines: Vec<_> = text(&output.stdout).lines().map(str::to_owned).collect();
    assert_eq!(lines, ["alpha file", "false", "false", "templates/hello.txt@alpha"]);
}

#[test]
fn modules_home_needs_a_native_target() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("app.bxs"), "println( 1 );").unwrap();
    let output = matchbox(dir.path(), &["--modules-home", "x", "--target", "wasi", "app.bxs"]);
    assert!(!output.status.success());
    assert!(text(&output.stderr).contains("--modules-home"), "{}", text(&output.stderr));
}

/// A module with one tag component, `<bx:shout text="..."/>`, that writes its text in capitals.
fn write_tag_module(root: &Path, name: &str) -> PathBuf {
    let module = root.join(name);
    fs::create_dir_all(module.join("components")).unwrap();
    fs::write(module.join("ModuleConfig.bx"), "class { function configure() {} }").unwrap();
    fs::write(
        module.join("components/Shout.bx"),
        "@AllowsBody(true)\nclass { function invoke( context, attributes, body, executionState ) { writeOutput( '<' & uCase( attributes.text ) & '>' ); } }",
    )
    .unwrap();
    module
}

/// An app that writes a `.bxm` template at run time (the way a view renderer does) and includes it by a
/// path that is only known then, then does more work after the include returns.
const RUNTIME_TEMPLATE_APP: &str = r#"
    // include looks a path up from the root mapping (the working folder), as BoxLang's include does, never as a disk path
    folder = "matchbox-include-" & createUUID();
    directoryCreate( expandPath( "/" & folder ) );
    fileWrite( expandPath( "/" & folder & "/page.bxm" ), '<bx:shout text="one"/>-<bx:shout text="two"/>' );
    target = "/" & folder & "/page.bxm";
    include target;
    println( "" );
    println( "after=" & uCase( "still running" ) );
    directoryDelete( expandPath( "/" & folder ), true );
"#;

/// An app that includes a template by a path that is only known while it runs, then does more work after the
/// include returns. The template is packed into a native program at build time.
const PACKED_TEMPLATE_APP: &str = r#"
    name = "/views/" & "page.bxm";
    include name;
    println( "" );
    println( "after=" & uCase( "still running" ) );
"#;

#[test]
fn a_native_app_includes_a_packed_template_that_uses_module_tags_from_a_bundle() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let module = write_tag_module(&dir.path().join("src"), "tags");
    success(&build_module(dir.path(), &module, &home.join("tags.bxb"), &[]));
    fs::create_dir_all(dir.path().join("views")).unwrap();
    fs::write(dir.path().join("views/page.bxm"), r#"<bx:shout text="one"/>-<bx:shout text="two"/>"#).unwrap();
    let app = build_app(dir.path(), PACKED_TEMPLATE_APP, &home, &[]);
    // the template folder is gone: the binary serves the template itself
    fs::remove_dir_all(dir.path().join("views")).unwrap();
    let output = run_app(dir.path(), &app);
    success(&output);
    let out = text(&output.stdout);
    assert!(out.contains("<ONE>-<TWO>"), "{out}");
    assert!(out.contains("after=STILL RUNNING"), "{out}");
}

#[test]
fn run_from_source_and_native_include_the_same_template_the_same_way() {
    let dir = tempfile::tempdir().unwrap();
    let module = write_tag_module(&dir.path().join("src"), "tags");
    fs::write(dir.path().join("app.bxs"), RUNTIME_TEMPLATE_APP).unwrap();
    let output = matchbox(dir.path(), &["--module", module.to_str().unwrap(), "app.bxs"]);
    success(&output);
    let out = text(&output.stdout);
    assert!(out.contains("<ONE>-<TWO>") && out.contains("after=STILL RUNNING"), "{out}");
}

#[test]
fn a_native_app_reports_an_include_that_cannot_be_found() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let app = build_app(dir.path(), "name = 'nowhere/missing.bxm'; include name;", &home, &[]);
    let output = run_app(dir.path(), &app);
    assert!(!output.status.success());
    assert!(text(&output.stderr).contains("Include file not found"), "{}", text(&output.stderr));
}

/// A module with a BIF that uses `models.Thing` and `models.deep.Leaf` (read through `models`), a resource, and the
/// classes in `lib/`. Returns the module folder.
#[cfg(unix)]
fn linkable_module(root: &Path) -> PathBuf {
    let module = root.join("linked");
    fs::create_dir_all(module.join("bifs")).unwrap();
    fs::create_dir_all(module.join("resources/t")).unwrap();
    fs::create_dir_all(module.join("lib/deep")).unwrap();
    fs::write(module.join("ModuleConfig.bx"), "class { function configure() {} }").unwrap();
    fs::write(module.join("bifs/LinkHi.bx"), r#"class { function invoke() { return resourceRead( "t/a.txt@linked" ) & new models.Thing@linked().name() & new models.deep.Leaf@linked().name(); } }"#).unwrap();
    fs::write(module.join("resources/t/a.txt"), "file").unwrap();
    fs::write(module.join("lib/Thing.bx"), r#"class { function name() { return ":thing"; } }"#).unwrap();
    fs::write(module.join("lib/deep/Leaf.bx"), r#"class { function name() { return ":leaf"; } }"#).unwrap();
    module
}

/// A module whose class folder is a symbolic link inside the module, plus a link back up the tree, loads: classes
/// found through links count as part of the package, and the loop link is skipped.
#[cfg(unix)]
#[test]
fn a_module_with_links_inside_it_loads_in_source_and_in_a_native_build() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let module = linkable_module(dir.path());
    symlink("lib", module.join("models")).unwrap();
    // a link back to the folder that holds it: a walk that follows links must not run forever
    symlink("..", module.join("lib/deep/up")).unwrap();
    fs::write(dir.path().join("app.bxs"), "println( linkHi() );").unwrap();

    let source = matchbox(dir.path(), &["--module", module.to_str().unwrap(), "app.bxs"]);
    success(&source);
    assert_eq!(text(&source.stdout).trim(), "file:thing:leaf");

    let app = dir.path().join("app");
    success(&matchbox(dir.path(), &["--target", "native", "--module", module.to_str().unwrap(), "--output", app.to_str().unwrap(), "app.bxs"]));
    let output = run_app(dir.path(), &app);
    success(&output);
    assert_eq!(text(&output.stdout).trim(), "file:thing:leaf");
}

/// A link to a class folder or class file outside the module is refused, naming the link and where it leads.
#[cfg(unix)]
#[test]
fn a_link_that_leaves_the_module_is_refused_with_its_target() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("app.bxs"), "println( 1 );").unwrap();
    let outside = dir.path().join("outside");
    fs::create_dir_all(outside.join("shared")).unwrap();
    fs::write(outside.join("shared/Other.bx"), "class {}").unwrap();
    fs::write(outside.join("Loose.bx"), "class {}").unwrap();
    for (name, target) in [("folder", outside.join("shared")), ("file", outside.join("Loose.bx"))] {
        let module = dir.path().join(name).join("linked");
        fs::create_dir_all(&module).unwrap();
        fs::write(module.join("ModuleConfig.bx"), "class { function configure() {} }").unwrap();
        symlink(&target, module.join(if name == "folder" { "models" } else { "Loose.bx" })).unwrap();
        let output = matchbox(dir.path(), &["--module", module.to_str().unwrap(), "app.bxs"]);
        assert!(!output.status.success(), "{name}: {}", text(&output.stdout));
        let message = text(&output.stderr);
        let real = fs::canonicalize(&target).unwrap().to_string_lossy().replace('\\', "/");
        assert!(message.contains("escapes module package") && message.replace('\\', "/").contains(&real), "{name}: {message}");
    }
}

/// A module `greet` in `root/greet` whose class includes its own templates: a `.bxm` view and a `.bxs` script
/// with no class, by a literal path and by a path held in a variable. Returns the module folder.
fn write_view_module(root: &Path) -> PathBuf {
    let module = root.join("greet");
    fs::create_dir_all(module.join("views")).unwrap();
    fs::write(module.join("ModuleConfig.bx"), r#"class { this.title = "greet"; this.version = "1.0.0"; function configure() {} }"#).unwrap();
    fs::write(module.join("views/hello.bxm"), r#"<bx:set result = "hello from " & name & " " & uCase( "x" )>"#).unwrap();
    fs::write(module.join("views/calc.bxs"), "x = 41 + 1;").unwrap();
    fs::write(
        module.join("Greeter.bx"),
        r#"class {
	function render( name ) { include "views/hello.bxm"; return result; }
	function calc() { include "views/calc.bxs"; return x; }
	function dyn( name ) { var path = "views/" & "hello.bxm"; include path; return result; }
}"#,
    )
    .unwrap();
    module
}

/// The app that uses [`write_view_module`].
const VIEW_APP: &str = r#"
g = new bxModules.greet.Greeter();
println( "bxm: " & g.render( "mod" ) );
println( "bxs: " & g.calc() );
println( "dynamic bxm: " & g.dyn( "dyn" ) );
"#;

/// Checks the output of [`VIEW_APP`]: what BoxLang prints.
fn assert_views(output: &Output) {
    success(output);
    let out = text(&output.stdout);
    for line in ["bxm: hello from mod X", "bxs: 42", "dynamic bxm: hello from dyn X"] {
        assert!(out.lines().any(|l| l == line), "missing `{line}` in:\n{out}");
    }
}

#[test]
fn a_dynamic_include_in_a_module_function_sees_its_arguments_from_source_and_native() {
    let dir = tempfile::tempdir().unwrap();
    let module = write_view_module(&dir.path().join("mods"));
    fs::create_dir_all(dir.path().join("app")).unwrap();
    fs::write(dir.path().join("app/main.bxs"), VIEW_APP).unwrap();
    assert_views(&matchbox(dir.path(), &["--module", module.to_str().unwrap(), "app/main.bxs"]));

    let program = dir.path().join(if cfg!(windows) { "prog.exe" } else { "prog" });
    success(&matchbox(dir.path(), &["--target", "native", "--module", module.to_str().unwrap(), "--output", program.to_str().unwrap(), "app/main.bxs"]));
    fs::remove_dir_all(dir.path().join("mods")).unwrap();
    let empty = dir.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    assert_views(&run_app(&empty, &program));
}

#[test]
fn a_program_bxb_carries_the_templates_of_its_modules() {
    let dir = tempfile::tempdir().unwrap();
    let module = write_view_module(&dir.path().join("mods"));
    fs::create_dir_all(dir.path().join("app")).unwrap();
    fs::write(dir.path().join("app/main.bxs"), VIEW_APP).unwrap();
    success(&matchbox(dir.path(), &["--build", "--module", module.to_str().unwrap(), "--output", "main.bxb", "app/main.bxs"]));
    // the module and the app folders are gone: the program serves the templates itself
    fs::remove_dir_all(dir.path().join("mods")).unwrap();
    fs::remove_dir_all(dir.path().join("app")).unwrap();
    let empty = dir.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    assert_views(&matchbox(&empty, &[dir.path().join("main.bxb").to_str().unwrap()]));
}

#[test]
fn a_module_bundle_carries_its_templates_compiled() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let module = write_view_module(&dir.path().join("mods"));
    let built = build_module(dir.path(), &module, &home.join("greet.bxb"), &[]);
    success(&built);
    assert!(!text(&built.stderr).contains("not in the bundle"), "{}", text(&built.stderr));
    let bundle = ModuleBundle::from_bytes(&fs::read(home.join("greet.bxb")).unwrap()).unwrap();
    let keys: Vec<_> = bundle.modules[0].templates.chunks.keys().cloned().collect();
    assert_eq!(keys, ["/bxModules/greet/views/calc.bxs", "/bxModules/greet/views/hello.bxm"]);

    let app = build_app(dir.path(), VIEW_APP, &home, &[]);
    fs::remove_dir_all(dir.path().join("mods")).unwrap();
    let empty = dir.path().join("empty");
    fs::create_dir_all(&empty).unwrap();
    assert_views(&run_app(&empty, &app));
}

#[test]
fn a_module_template_that_does_not_compile_fails_the_bundle() {
    let dir = tempfile::tempdir().unwrap();
    let module = write_view_module(&dir.path().join("mods"));
    fs::write(module.join("views/broken.bxs"), "x = ;").unwrap();
    let built = build_module(dir.path(), &module, &dir.path().join("greet.bxb"), &[]);
    assert!(!built.status.success());
    assert!(text(&built.stderr).contains("Cannot compile module template"), "{}", text(&built.stderr));
}
