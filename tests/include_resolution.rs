//! `include` resolves its path through the one resolver (`matchbox_vm::paths`), whether the path is a literal the
//! compiler inlines at build time or an expression the include BIF resolves at run time. Each scenario runs both
//! ways and must give the same output, in the order BoxLang's `includeTemplate` uses.

use std::{fs, path::PathBuf, process::Command};

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("matchbox-include-{}-{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    for (file, body) in files {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    fs::canonicalize(&dir).unwrap()
}

/// Runs `main.bxs` of `dir`, whose `include` is `statement`; returns stdout and stderr when it succeeded or not.
fn run(dir: &PathBuf, script: &str) -> (bool, String) {
    fs::write(dir.join("main.bxs"), script).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_matchbox")).current_dir(dir).arg("main.bxs").output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    (output.status.success(), text.replace('\\', "/"))
}

/// Includes `path` as a literal (inlined by the compiler) and as an expression (resolved by the include BIF),
/// asserts both agree and returns the output.
fn include_both_ways(dir: &PathBuf, path: &str) -> (bool, String) {
    let literal = run(dir, &format!("include \"{path}\";\n"));
    let dynamic = run(dir, &format!("p = \"{path}\";\ninclude p;\n"));
    assert_eq!(literal.0, dynamic.0, "literal and dynamic include disagree on success for {path}: {literal:?} / {dynamic:?}");
    if literal.0 {
        assert_eq!(literal.1, dynamic.1, "literal and dynamic include disagree for {path}");
    }
    literal
}

/// A path as the resolver reports it: `/` separators and no Windows verbatim prefix (`//?/C:/x` is `C:/x`).
fn plain(path: &std::path::Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if let Some(rest) = text.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else {
        text.strip_prefix("//?/").unwrap_or(&text).to_string()
    }
}

fn mapped_project(name: &str) -> PathBuf {
    project(
        name,
        &[
            ("boxlang.json", r#"{ "mappings": { "/lib": "${user-dir}/libdir", "/lib/deep": "${user-dir}/deepdir" } }"#),
            ("libdir/a.bxs", "print( 'lib-a' );"),
            ("libdir/sub/inner.bxs", "include 'sibling.bxs';"),
            ("libdir/sub/sibling.bxs", "print( 'lib-sibling' );"),
            ("deepdir/b.bxs", "print( 'deep-b' );"),
            ("lib/a.bxs", "print( 'WRONG-root-lib' );"),
            ("views/part.bxs", "print( 'part' );"),
            ("views/page.bxs", "include 'part.bxs'; include '../top.bxs';"),
            ("top.bxs", "print( '-top' );"),
            ("notes.txt", "plain <b>text</b>"),
        ],
    )
}

#[test]
fn a_mapping_is_looked_up_first_and_the_longest_wins() {
    let dir = mapped_project("mapping");
    assert_eq!(include_both_ways(&dir, "/lib/a.bxs"), (true, "lib-a".into()));
    assert_eq!(include_both_ways(&dir, "/lib/deep/b.bxs"), (true, "deep-b".into()));
}

#[test]
fn mapping_names_match_case_insensitively() {
    let dir = mapped_project("case");
    assert_eq!(include_both_ways(&dir, "/LIB/a.bxs"), (true, "lib-a".into()));
}

#[test]
fn a_relative_path_starts_in_the_including_template_folder() {
    let dir = mapped_project("relative");
    assert_eq!(include_both_ways(&dir, "views/page.bxs"), (true, "part-top".into()));
}

#[test]
fn a_relative_include_inside_a_mapped_template_starts_in_its_folder() {
    let dir = mapped_project("mapped-relative");
    assert_eq!(include_both_ways(&dir, "/lib/sub/inner.bxs"), (true, "lib-sibling".into()));
}

#[test]
fn an_absolute_looking_path_is_looked_up_from_the_root_never_as_a_disk_path() {
    let dir = mapped_project("force-relative");
    // `/views/part.bxs` exists under the root mapping (the working folder)...
    assert_eq!(include_both_ways(&dir, "/views/part.bxs"), (true, "part".into()));
    // ...and a real absolute path is not used as one: it is looked up under the root.
    // Rooted but with no drive, so it is absolute-looking on every platform (a drive path is absolute on Windows).
    let full = plain(&dir.join("top.bxs"));
    let absolute = full.find(':').map_or(full.clone(), |i| full[i + 1..].to_string());
    let (ok, text) = include_both_ways(&dir, &absolute);
    assert!(!ok);
    assert!(text.contains(&format!("Include file not found: {}{}", plain(&dir), absolute)), "{text}");
}

#[test]
fn a_double_leading_slash_loses_one_slash() {
    let dir = mapped_project("double-slash");
    assert_eq!(include_both_ways(&dir, "//lib/a.bxs"), (true, "lib-a".into()));
}

#[test]
fn backslashes_are_separators() {
    let dir = mapped_project("backslash");
    assert_eq!(include_both_ways(&dir, "\\lib\\a.bxs"), (true, "lib-a".into()));
    assert_eq!(include_both_ways(&dir, "views\\part.bxs"), (true, "part".into()));
}

#[test]
fn the_root_mapping_replaces_the_working_folder() {
    let dir = project(
        "root-mapping",
        &[
            ("boxlang.json", r#"{ "mappings": { "/": "${user-dir}/webroot" } }"#),
            ("webroot/home.bxs", "print( 'from-root-mapping' );"),
            ("home.bxs", "print( 'WRONG-cwd' );"),
        ],
    );
    assert_eq!(include_both_ways(&dir, "/home.bxs"), (true, "from-root-mapping".into()));
}

#[test]
fn a_file_that_is_not_a_template_is_written_to_the_output() {
    let dir = mapped_project("text");
    assert_eq!(include_both_ways(&dir, "notes.txt"), (true, "plain <b>text</b>".into()));
}

#[test]
fn a_missing_include_names_the_resolved_path() {
    let dir = mapped_project("missing");
    let (ok, text) = include_both_ways(&dir, "/lib/nope.bxs");
    assert!(!ok);
    assert!(text.contains(&format!("Include file not found: {}/libdir/nope.bxs", plain(&dir))), "{text}");
}

#[test]
fn on_missing_mapping_may_answer_for_an_include() {
    let dir = mapped_project("on-missing");
    let target = plain(&dir.join("libdir/a.bxs"));
    let script = format!(
        "boxRegisterInterceptor( ( data ) => {{ data.resolvedFilePath = '{target}'; }}, 'onMissingMapping' );\ninclude '/unmapped/whatever.bxs';\n"
    );
    let (ok, text) = run(&dir, &script);
    assert!(ok && text == "lib-a", "{text}");
}
