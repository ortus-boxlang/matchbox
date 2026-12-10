//! Runs every script in `tests/query_oracle/cases` on MatchBox and compares it with the output
//! recorded from BoxLang in `tests/query_oracle/expected`.
//!
//! The cases run `queryExecute` as a query of queries (`dbtype: "query"`), which BoxLang runs without a
//! JDBC driver module, so they need the `qoq` feature: `cargo test --features qoq --test query_oracle_tests`.

#![cfg(all(feature = "qoq", feature = "bif-datasource"))]

use std::{fs, path::PathBuf, process::Command};

/// Root of the query oracle files.
fn oracle_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("query_oracle")
}

#[test]
fn query_oracle_cases_match_boxlang() {
    // Cases in `app/` run inside the application (the `Application.bx`) next to them.
    let mut cases: Vec<PathBuf> = ["cases", "app"]
        .iter()
        .flat_map(|dir| fs::read_dir(oracle_dir().join(dir)).expect("cases dir"))
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|extension| extension == "bxs" || extension == "bxm"))
        .collect();
    cases.sort_by_key(|case| case.file_stem().map(|stem| stem.to_os_string()));
    assert!(!cases.is_empty(), "no oracle cases found");
    let mut failures = Vec::new();
    for script in cases {
        let name = script.file_stem().unwrap().to_string_lossy().into_owned();
        let expected = fs::read_to_string(oracle_dir().join("expected").join(format!("{name}.out"))).expect("expected output");
        let output = Command::new(env!("CARGO_BIN_EXE_matchbox"))
            .arg(&script)
            .current_dir(oracle_dir().join("config"))
            .output()
            .expect("run matchbox");
        if !output.status.success() || String::from_utf8_lossy(&output.stdout) != expected {
            failures.push(name);
        }
    }
    assert!(failures.is_empty(), "cases that differ from BoxLang: {failures:?}");
}
