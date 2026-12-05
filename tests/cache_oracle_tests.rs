//! Runs every script in `tests/cache_oracle/cases` on MatchBox and compares it with the output
//! recorded from BoxLang in `tests/cache_oracle/expected`.
//!
//! Cases listed in `tests/cache_oracle/pending.txt` are known not to pass yet. The test is a
//! ratchet: a pending case that starts passing, or any other case that fails, fails the test.

use std::{collections::BTreeSet, fs, path::PathBuf, process::Command};

/// Root of the oracle files.
fn oracle_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("cache_oracle")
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

/// True when MatchBox exits 0 and prints exactly what BoxLang printed.
fn passes(case: &str) -> bool {
    let dir = oracle_dir();
    let expected = fs::read_to_string(dir.join("expected").join(format!("{case}.out"))).expect("expected output");
    let out = Command::new(env!("CARGO_BIN_EXE_matchbox"))
        .arg(dir.join("cases").join(format!("{case}.bxs")))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run matchbox");
    out.status.success() && String::from_utf8_lossy(&out.stdout) == expected
}

#[test]
fn cache_oracle_cases_match_boxlang() {
    let pending = pending();
    let mut cases: Vec<String> = fs::read_dir(oracle_dir().join("cases"))
        .expect("cases dir")
        .filter_map(|e| e.ok()?.path().file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    cases.sort();
    let mut problems = Vec::new();
    for name in &pending {
        if !cases.contains(name) {
            problems.push(format!("{name}: listed in pending.txt but no such case"));
        }
    }
    for case in &cases {
        match (passes(case), pending.contains(case)) {
            (false, false) => problems.push(format!("{case}: fails, fix it or add it to pending.txt")),
            (true, true) => problems.push(format!("{case}: passes now, remove it from pending.txt")),
            _ => {}
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}
