//! A class file used from many places is compiled once and stored once: every `new`, `extends`
//! and nested use shares one compiled class (types::shared), in `--build` bytecode and in a
//! native binary alike, and the program behaves as before.

use std::{fs, path::PathBuf, process::Command};

/// Writes a fresh scratch project with the given source files and returns its directory.
///
/// # Arguments
/// * `files` - Relative file names paired with their BoxLang source text.
///
/// # Returns
/// The directory containing the written files, unique for this process and test.
fn project(files: &[(&str, &str)]) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "matchbox-shared-classes-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    for (name, body) in files {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    dir
}

/// Runs the MatchBox binary in `dir`; returns success, stdout and stderr.
///
/// # Arguments
/// * `dir` - The scratch project directory to run in.
/// * `args` - Command-line arguments passed to MatchBox, before the program name.
///
/// # Returns
/// Whether MatchBox exited successfully, followed by its stdout and stderr as text.
fn matchbox(dir: &PathBuf, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_matchbox")).current_dir(dir).args(args).output().unwrap();
    (output.status.success(), String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
}

/// Counts occurrences of a class literal in compiled bytecode or a native binary.
///
/// # Arguments
/// * `haystack` - The compiled bytes to search.
/// * `needle` - The class literal whose copies are counted.
///
/// # Returns
/// The number of times `needle` occurs in `haystack`.
fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack.windows(needle.len()).filter(|w| *w == needle).count()
}

/// `lib.Shared` is used by A and B (twice each), by `lib.Child` through `extends`, and by main.
/// Before sharing, its literal landed in the bytecode once per use, nested uses included.
///
/// # Arguments
/// None.
///
/// # Returns
/// A scratch project directory containing that diamond of classes and its entry script.
fn diamond() -> PathBuf {
    project(&[
        ("lib/Shared.bx", r#"class {
            function init() { variables.mark = "SHARED-CLASS-LITERAL-7f3a"; return this; }
            function mark() { return variables.mark; }
        }"#),
        ("lib/Base.bx", r#"class {
            function base() { return "BASE-CLASS-LITERAL-91c2:" & new lib.Shared().mark(); }
        }"#),
        ("lib/Child.bx", r#"class extends="lib.Base" {
            function child() { return "child+" & base(); }
        }"#),
        ("lib/A.bx", r#"class {
            function one() { return "a1:" & new lib.Shared().mark(); }
            function two() { return "a2:" & new lib.Shared().mark(); }
            function child() { return new lib.Child().child(); }
        }"#),
        ("lib/B.bx", r#"class {
            function one() { return "b1:" & new lib.Shared().mark() & "/" & new lib.A().one(); }
            function two() { return "b2:" & new lib.Child().base(); }
        }"#),
        ("main.bxs", r#"
            println( new lib.A().one() );
            println( new lib.A().two() );
            println( new lib.A().child() );
            println( new lib.B().one() );
            println( new lib.B().two() );
            println( new lib.Shared().mark() );
        "#),
    ])
}

const EXPECTED: &str = "a1:SHARED-CLASS-LITERAL-7f3a\na2:SHARED-CLASS-LITERAL-7f3a\nchild+BASE-CLASS-LITERAL-91c2:SHARED-CLASS-LITERAL-7f3a\nb1:SHARED-CLASS-LITERAL-7f3a/a1:SHARED-CLASS-LITERAL-7f3a\nb2:BASE-CLASS-LITERAL-91c2:SHARED-CLASS-LITERAL-7f3a\nSHARED-CLASS-LITERAL-7f3a\n";

/// Sharing does not change what the program prints.
///
/// # Arguments
/// None.
///
/// # Returns
/// Nothing; asserts that the program runs and prints [`EXPECTED`].
#[test]
fn a_class_used_many_times_runs_the_same() {
    let dir = diamond();
    let (ok, out, err) = matchbox(&dir, &["main.bxs"]);
    assert!(ok, "{err}");
    assert_eq!(out, EXPECTED);
}

/// Bytecode keeps one copy of each class and still runs from the `.bxb` file.
///
/// # Arguments
/// None.
///
/// # Returns
/// Nothing; asserts one literal per class in the bytecode and that it still prints [`EXPECTED`].
#[test]
fn bytecode_holds_each_class_once_and_runs() {
    let dir = diamond();
    let (ok, _, err) = matchbox(&dir, &["--build", "main.bxs"]);
    assert!(ok, "{err}");
    let bxb = dir.join("main.bxb");
    let bytes = fs::read(&bxb).unwrap();
    assert_eq!(count(&bytes, b"SHARED-CLASS-LITERAL-7f3a"), 1, "lib.Shared is stored once");
    assert_eq!(count(&bytes, b"BASE-CLASS-LITERAL-91c2"), 1, "lib.Base (a parent and a class of its own) is stored once");
    let (ok, out, err) = matchbox(&dir, &["main.bxb"]);
    assert!(ok, "{err}");
    assert_eq!(out, EXPECTED);
}

/// A native binary keeps one copy of each class and still runs on its own.
///
/// # Arguments
/// None.
///
/// # Returns
/// Nothing; asserts one shared literal in the binary and that it prints [`EXPECTED`].
#[test]
fn a_native_binary_holds_each_class_once_and_runs() {
    let dir = diamond();
    let exe = dir.join("app");
    let (ok, _, err) = matchbox(&dir, &["--target", "native", "--output", exe.to_str().unwrap(), "main.bxs"]);
    assert!(ok, "{err}");
    let bytes = fs::read(&exe).unwrap();
    assert_eq!(count(&bytes, b"SHARED-CLASS-LITERAL-7f3a"), 1);
    let output = Command::new(&exe).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), EXPECTED);
}

/// Leaving the documentation out must not undo the sharing of class constants, and keeping it must not either.
///
/// # Returns
/// Nothing; asserts one shared literal in both kinds of bytecode and that both print [`EXPECTED`].
#[test]
fn compiled_classes_stay_shared_with_and_without_documentation() {
    let dir = diamond();
    for flags in [&["--build", "main.bxs"][..], &["--build", "--keep-documentation", "main.bxs"][..]] {
        let (ok, _, err) = matchbox(&dir, flags);
        assert!(ok, "{err}");
        let bytes = fs::read(dir.join("main.bxb")).unwrap();
        assert_eq!(count(&bytes, b"SHARED-CLASS-LITERAL-7f3a"), 1);
        let (ok, out, err) = matchbox(&dir, &["main.bxb"]);
        assert!(ok, "{err}");
        assert_eq!(out, EXPECTED);
    }
}

/// Classes that create themselves and each other, the way BoxLang allows it: `Message` itself (by full name,
/// bare name and from a static function), `A` and `B`, a ring of three, and a parent that creates its child.
///
/// # Returns
/// A scratch project directory containing those classes and its entry script, which creates each class first
/// from outside its cycle in an order the compiler did not load it in.
fn cycles() -> PathBuf {
    project(&[
        ("lib/Message.bx", r#"class {
            function init( text = "a" ) { variables.text = arguments.text; return this; }
            function text() { return variables.text; }
            function copy() { return new lib.Message( variables.text & "!" ); }
            function bare() { return new Message( text = "bare" ); }
            static { tag = "MESSAGE-CLASS-LITERAL-5b1e"; }
            static function make() { return new Message( static.tag ); }
            function viaStatic() { return lib.Message::make().text() & " " & Message::make().text(); }
        }"#),
        ("lib/A.bx", r#"class {
            function b() { return new lib.B(); }
            function name() { return "A-CLASS-LITERAL-0d42"; }
            static function me() { return "static A"; }
        }"#),
        ("lib/B.bx", r#"class {
            function a() { return new A(); }
            function name() { return "B-CLASS-LITERAL-6c19"; }
            static function other() { return lib.A::me(); }
        }"#),
        ("lib/K1.bx", r#"class { function next() { return new K2(); } function name() { return "K1"; } }"#),
        ("lib/K2.bx", r#"class { function next() { return new K3(); } function name() { return "K2"; } }"#),
        ("lib/K3.bx", r#"class { function next() { return new K1(); } function name() { return "K3"; } }"#),
        ("lib/Animal.bx", r#"class {
            function init( name = "animal" ) { variables.name = arguments.name; return this; }
            function name() { return variables.name; }
            function puppy() { return new Dog( "puppy" ); }
        }"#),
        ("lib/Dog.bx", r#"class extends="Animal" { function mother() { return new Animal( "mother" ); } }"#),
        ("main.bxs", r#"
            if ( false ) { new lib.A(); new lib.K1(); new lib.Animal(); }
            m = new lib.Message( "x" );
            println( m.copy().text() & " " & m.bare().text() );
            println( m.viaStatic() );
            println( new lib.B().a().b().name() );
            println( new lib.A().b().a().name() );
            println( lib.B::other() );
            println( new lib.K3().next().next().next().next().name() );
            println( new lib.Dog( "rex" ).mother().puppy().name() );
            println( new lib.Animal().puppy().mother().name() );
            function late() { return new lib.K2().next().next().name(); }
            println( late() );
        "#),
    ])
}

/// What [`cycles`] prints in BoxLang.
const CYCLES_EXPECTED: &str = "x! bare\nMESSAGE-CLASS-LITERAL-5b1e MESSAGE-CLASS-LITERAL-5b1e\nB-CLASS-LITERAL-6c19\nA-CLASS-LITERAL-0d42\nstatic A\nK1\npuppy\nmother\nK1\n";

/// A class can create itself, and classes can create each other.
#[test]
fn classes_that_create_themselves_and_each_other_run() {
    let dir = cycles();
    let (ok, out, err) = matchbox(&dir, &["main.bxs"]);
    assert!(ok, "{err}");
    assert_eq!(out, CYCLES_EXPECTED);
}

/// A native binary carries the classes of a cycle, each once, and needs no source file.
#[test]
fn a_native_binary_carries_classes_that_create_each_other() {
    let dir = cycles();
    let exe = dir.join("app");
    let (ok, _, err) = matchbox(&dir, &["--target", "native", "--output", exe.to_str().unwrap(), "main.bxs"]);
    assert!(ok, "{err}");
    assert!(!err.contains("did not compile"), "{err}");
    fs::remove_dir_all(dir.join("lib")).unwrap();
    let bytes = fs::read(&exe).unwrap();
    for literal in ["MESSAGE-CLASS-LITERAL-5b1e", "A-CLASS-LITERAL-0d42", "B-CLASS-LITERAL-6c19"] {
        assert_eq!(count(&bytes, literal.as_bytes()), 1, "{literal} is stored once");
    }
    let output = Command::new(&exe).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), CYCLES_EXPECTED);
}

/// A class cannot be its own parent, directly or through another class.
#[test]
fn a_class_that_extends_itself_is_a_clear_error() {
    for (files, entry) in [
        (vec![("lib/Loop.bx", r#"class extends="Loop" {}"#)], "println( new lib.Loop() );"),
        (vec![("lib/Loop.bx", r#"class extends="lib.Other" {}"#), ("lib/Other.bx", r#"class extends="lib.Loop" {}"#)], "println( new lib.Loop() );"),
    ] {
        let mut files = files;
        files.push(("main.bxs", entry));
        let (ok, _, err) = matchbox(&project(&files), &["main.bxs"]);
        assert!(!ok);
        assert!(err.contains("Circular inheritance") && err.contains("Loop.bx"), "{err}");
    }
}

/// A compiled program never holds its source, and the documentation of its classes only with
/// `--keep-documentation`. Annotations always stay. Running from source has the documentation.
///
/// # Returns
/// Nothing; asserts what is stored in bytecode, and in a native binary, and what `getMetadata()`
/// reports.
#[test]
fn compiled_programs_hold_no_source_and_documentation_only_when_asked() {
    let dir = project(&[
        ("Noted.bx", "// SOURCE-MARKER-41aa\n/** NOTE-LITERAL-9d1b */\nclass singleton { /** About it. */ function go() { return 1; } }"),
        ("main.bxs", r#"// SOURCE-MARKER-41aa
meta = getMetadata( new Noted() ); println( ( meta.documentation.hint ?: "none" ) & " " & meta.annotations.keyExists( "singleton" ) & " " & meta.functions[ 1 ].name );"#),
    ]);
    let (ok, out, err) = matchbox(&dir, &["main.bxs"]);
    assert!(ok, "{err}");
    assert_eq!(out, "NOTE-LITERAL-9d1b true go\n");
    for (keep, stored, expected) in [(false, 0, "none true go\n"), (true, 1, "NOTE-LITERAL-9d1b true go\n")] {
        for (flags, file) in [(&["--build"][..], "main.bxb"), (&["--target", "native"][..], "main")] {
            let mut arguments = flags.to_vec();
            if keep { arguments.push("--keep-documentation"); }
            arguments.push("main.bxs");
            let (ok, _, err) = matchbox(&dir, &arguments);
            assert!(ok, "{err}");
            let bytes = fs::read(dir.join(file)).unwrap();
            assert_eq!(count(&bytes, b"SOURCE-MARKER-41aa"), 0, "{arguments:?}");
            assert_eq!(count(&bytes, b"NOTE-LITERAL-9d1b"), stored, "{arguments:?}");
        }
        let (ok, out, err) = matchbox(&dir, &["main.bxb"]);
        assert!(ok, "{err}");
        assert_eq!(out, expected);
    }
}

/// Two classes that create each other are stored once each, and bytecode that holds them runs on its own.
///
/// # Arguments
/// None.
///
/// # Returns
/// Nothing; asserts one shared literal per class and that source and bytecode print the same.
#[test]
fn classes_that_create_each_other_are_compiled_once() {
    let dir = project(&[
        ("lib/Ping.bx", r#"class { function go( n ) { if ( n == 0 ) return "PING-LITERAL-51c2"; return new lib.Pong().go( n - 1 ); } }"#),
        ("lib/Pong.bx", r#"class { function go( n ) { if ( n == 0 ) return "PONG-LITERAL-51c2"; return new lib.Ping().go( n - 1 ); } }"#),
        ("main.bxs", "println( new lib.Ping().go( 5 ) ); println( new lib.Pong().go( 5 ) ); println( variables.keyArray().len() );"),
    ]);
    let expected = "PONG-LITERAL-51c2\nPING-LITERAL-51c2\n0\n";
    let (ok, out, err) = matchbox(&dir, &["main.bxs"]);
    assert!(ok, "{err}");
    assert_eq!(out, expected);
    let (ok, _, err) = matchbox(&dir, &["--build", "main.bxs"]);
    assert!(ok, "{err}");
    let bytes = fs::read(dir.join("main.bxb")).unwrap();
    assert_eq!(count(&bytes, b"PING-LITERAL-51c2"), 1);
    assert_eq!(count(&bytes, b"PONG-LITERAL-51c2"), 1);
    fs::remove_dir_all(dir.join("lib")).unwrap();
    let (ok, out, err) = matchbox(&dir, &["main.bxb"]);
    assert!(ok, "{err}");
    assert_eq!(out, expected);
}

/// Caching is per compile: a new MatchBox process sees an edited class file.
///
/// # Arguments
/// None.
///
/// # Returns
/// Nothing; asserts the first and second runs print the old and new values respectively.
#[test]
fn an_edited_class_file_is_read_again_by_the_next_compile() {
    let dir = project(&[
        ("lib/V.bx", r#"class { function v() { return "one"; } }"#),
        ("main.bxs", "println( new lib.V().v() );"),
    ]);
    let (_, out, _) = matchbox(&dir, &["main.bxs"]);
    assert_eq!(out.trim(), "one");
    fs::write(dir.join("lib/V.bx"), r#"class { function v() { return "two"; } }"#).unwrap();
    let (_, out, _) = matchbox(&dir, &["main.bxs"]);
    assert_eq!(out.trim(), "two");
}
