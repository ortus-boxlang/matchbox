//! Parses every source file of a pinned TestBox download, and of our own specs, with the parser.
//!
//! TestBox is the harness for the CFML front end: its files are real CFML and BoxLang written by other
//! people. `testbox/known-failing.txt` lists the files that do not parse yet. The test fails when the set
//! of failing files differs from the list in either direction, so the list can only shrink: a file that
//! starts to parse must be removed from it, and a file that stops parsing is a regression.
//!
//! The download is not part of the repository. Run `tests/testbox/fetch.sh` once, or point `TESTBOX_DIR`
//! at a checkout. Without a download the test prints a note and passes. Set `TESTBOX_REGENERATE=1` to
//! rewrite the list, for example after moving `testbox/VERSION` to another commit.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use matchbox_parser::parser;

/// The extensions of the files that are parsed.
const EXTENSIONS: [&str; 6] = ["cfc", "cfm", "cfs", "bx", "bxs", "bxm"];

/// The folder of this test's fixtures.
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("testbox")
}

/// The TestBox download: `TESTBOX_DIR`, else the folder `fetch.sh` fills. `None` when it is not there.
fn testbox_dir() -> Option<PathBuf> {
    let dir = match std::env::var_os("TESTBOX_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let sha = fs::read_to_string(fixtures().join("VERSION")).expect("VERSION").trim().to_string();
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/testbox").join(sha)
        }
    };
    dir.is_dir().then_some(dir)
}

/// Every file under `dir` with one of the [`EXTENSIONS`], as paths relative to `dir`, sorted.
fn source_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(&folder).expect("readable folder").flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str())) {
                found.push(path.strip_prefix(dir).expect("inside dir").to_path_buf());
            }
        }
    }
    found.sort();
    found
}

/// Whether the parser accepts the file. A panic counts as a failure, like a parse error.
///
/// A `.cfm` file never counts: there is no CFML template parser yet, and the BoxLang template parser would
/// accept `<cfoutput>` and the other tags as plain text, which is not parsing them. Accepting a file is also
/// necessary and not sufficient: whether its AST is the JVM's is checked by hand against `boxAST`.
fn parses(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if extension == "cfm" {
        return false;
    }
    let Ok(bytes) = fs::read(path) else { return false };
    let source = String::from_utf8_lossy(&bytes).into_owned();
    let name = path.to_string_lossy().into_owned();
    std::panic::catch_unwind(|| {
        if extension == "bxm" { parser::parse_bxm(&source, Some(&name)).is_ok() } else { parser::parse(&source, Some(&name)).is_ok() }
    })
    .unwrap_or(false)
}

/// The files that fail now, named `testbox/<path in the download>` or `specs/<path in our specs>`.
fn failing_now(testbox: &Path) -> BTreeSet<String> {
    let specs = fixtures().join("specs");
    let mut failing = BTreeSet::new();
    for (prefix, root) in [("testbox", testbox), ("specs", specs.as_path())] {
        for file in source_files(root) {
            if !parses(&root.join(&file)) {
                failing.insert(format!("{prefix}/{}", file.to_string_lossy().replace('\\', "/")));
            }
        }
    }
    failing
}

/// The files `known-failing.txt` lists.
fn known_failing() -> BTreeSet<String> {
    let text = fs::read_to_string(fixtures().join("known-failing.txt")).unwrap_or_default();
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect()
}

#[test]
fn testbox_files_parse_as_listed() {
    let Some(testbox) = testbox_dir() else {
        eprintln!("TestBox is not downloaded: run crates/matchbox-parser/tests/testbox/fetch.sh. Skipping.");
        return;
    };
    let failing = failing_now(&testbox);
    if std::env::var_os("TESTBOX_REGENERATE").is_some() {
        let text: String = failing.iter().map(|f| format!("{f}\n")).collect();
        fs::write(fixtures().join("known-failing.txt"), text).expect("writable list");
        return;
    }
    let known = known_failing();
    let now_parse: Vec<_> = known.difference(&failing).collect();
    let newly_failing: Vec<_> = failing.difference(&known).collect();
    assert!(
        now_parse.is_empty() && newly_failing.is_empty(),
        "{} file(s) parse now, remove them from known-failing.txt:\n{}\n{} file(s) fail and are not listed:\n{}",
        now_parse.len(),
        now_parse.iter().map(|f| format!("  {f}")).collect::<Vec<_>>().join("\n"),
        newly_failing.len(),
        newly_failing.iter().map(|f| format!("  {f}")).collect::<Vec<_>>().join("\n"),
    );
}
