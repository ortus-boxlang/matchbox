//! Runs every script in `tests/interceptor_oracle/cases` on MatchBox and compares it with the output
//! recorded from BoxLang in `tests/interceptor_oracle/expected`.
//!
//! Cases listed in `tests/interceptor_oracle/pending.txt` are known not to pass yet. The test is a
//! ratchet: a pending case that starts passing, or any other case that fails, fails the test.

use std::{collections::BTreeSet, fs, path::PathBuf, process::Command};

/// Root of the oracle files.
fn oracle_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("interceptor_oracle")
}

/// Case names listed in `pending.txt`.
fn pending() -> BTreeSet<String> {
    fs::read_to_string(oracle_dir().join("pending.txt"))
        .expect("pending.txt")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect()
}

/// True when MatchBox exits 0 and prints exactly the expected file. A failure prints the differing
/// lines, so a case that misses is diagnosable from the log.
fn passes(script: &std::path::Path, expected: &std::path::Path) -> bool {
    let expected = fs::read_to_string(expected).expect("expected output");
    let out = Command::new(env!("CARGO_BIN_EXE_matchbox"))
        .arg(script)
        .current_dir(oracle_dir())
        .output()
        .expect("run matchbox");
    let actual = String::from_utf8_lossy(&out.stdout);
    let ok = out.status.success() && actual == expected;
    if !ok {
        eprintln!("--- {} (status {:?})", script.display(), out.status.code());
        for (n, (e, a)) in expected.lines().zip(actual.lines()).enumerate() {
            if e != a {
                eprintln!("line {}: expected `{e}` but got `{a}`", n + 1);
            }
        }
        if expected.lines().count() != actual.lines().count() {
            eprintln!("expected {} lines, got {}", expected.lines().count(), actual.lines().count());
        }
        eprintln!("stderr: {}", String::from_utf8_lossy(&out.stderr));
    }
    ok
}

/// The oracle cases, sorted.
fn case_names() -> Vec<String> {
    let mut cases: Vec<String> = fs::read_dir(oracle_dir().join("cases"))
        .expect("cases dir")
        .filter_map(|e| {
            let path = e.ok()?.path();
            (path.extension()? == "bxs" || path.extension()? == "bx").then(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))?
        })
        .collect();
    cases.sort();
    cases
}

#[test]
fn interceptor_oracle_cases_match_boxlang() {
    let pending = pending();
    let cases = case_names();
    let mut problems = Vec::new();
    for name in &pending {
        if !cases.contains(name) {
            problems.push(format!("{name}: listed in pending.txt but no such case"));
        }
    }
    for case in &cases {
        let extension = if oracle_dir().join("cases").join(format!("{case}.bx")).exists() { "bx" } else { "bxs" };
        let script = oracle_dir().join("cases").join(format!("{case}.{extension}"));
        let expected = oracle_dir().join("expected").join(format!("{case}.out"));
        match (passes(&script, &expected), pending.contains(case)) {
            (false, false) => problems.push(format!("{case}: fails, fix it or add it to pending.txt")),
            (true, true) => problems.push(format!("{case}: passes now, remove it from pending.txt")),
            _ => {}
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}
