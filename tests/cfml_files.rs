//! CFML files run by their extension: `.cfc` classes (script or tags), `.cfm` templates and `.cfs` scripts. The
//! parser picks the dialect from the file name and, for a `.cfc`, from its first line of code.

use std::{fs, path::PathBuf, process::Command};

/// Writes `files` into a fresh temp directory and returns it.
fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("matchbox-cfml-{}-{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for (file, body) in files {
        fs::write(dir.join(file), body).unwrap();
    }
    fs::canonicalize(&dir).unwrap()
}

/// Runs `file` in `dir` and returns whether it succeeded with its stdout and stderr.
fn run(dir: &PathBuf, file: &str) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_matchbox")).current_dir(dir).arg(file).output().unwrap();
    (output.status.success(), format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)))
}

#[test]
fn a_script_cfc_and_a_tag_cfc_load_as_classes() {
    let dir = project("classes", &[
        ("Foo.cfc", "component {\n\tfunction hello( required string who ) { return \"hi \" & who; }\n}\n"),
        ("Tag.cfc", "<cfcomponent><cffunction name=\"hello\" returntype=\"string\"><cfargument name=\"who\" required=\"true\"><cfreturn \"tag \" & arguments.who></cffunction></cfcomponent>"),
        ("main.bxs", "println( new Foo().hello( \"a\" ) );\nprintln( new Tag().hello( \"b\" ) );\n"),
    ]);
    let (ok, text) = run(&dir, "main.bxs");
    assert!(ok, "{text}");
    assert!(text.contains("hi a") && text.contains("tag b"), "{text}");
}

#[test]
fn a_cfm_template_and_a_cfs_script_run_by_extension() {
    let dir = project("files", &[
        ("page.cfm", "<cfset x = 3>\n<cfoutput>x is #x#</cfoutput>"),
        ("run.cfs", "x = 5;\nwriteOutput( x * 2 );\n"),
    ]);
    let (ok, text) = run(&dir, "page.cfm");
    assert!(ok && text.contains("x is 3"), "{text}");
    let (ok, text) = run(&dir, "run.cfs");
    assert!(ok && text.contains("10"), "{text}");
}
