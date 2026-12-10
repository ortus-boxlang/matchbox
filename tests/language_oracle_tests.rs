//! Runs every script in `tests/language_oracle/cases` on MatchBox and compares it with the output recorded from
//! BoxLang in `tests/language_oracle/expected`. Record with
//! `ORACLE_ROOT=tests/language_oracle python3 tests/cache_oracle/oracle.py record`.

use std::{fs, path::PathBuf, process::Command};

/// Root of the oracle files.
fn oracle_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("language_oracle")
}

#[test]
fn language_oracle_cases_match_boxlang() {
    let mut cases: Vec<PathBuf> = fs::read_dir(oracle_dir().join("cases"))
        .expect("cases dir")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|extension| extension == "bxs"))
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no oracle cases found");
    let mut failures = Vec::new();
    for script in cases {
        let name = script.file_stem().unwrap().to_string_lossy().into_owned();
        let expected = fs::read_to_string(oracle_dir().join("expected").join(format!("{name}.out"))).expect("expected output");
        let output = Command::new(env!("CARGO_BIN_EXE_matchbox")).arg(&script).output().expect("run matchbox");
        if !output.status.success() || String::from_utf8_lossy(&output.stdout) != expected {
            failures.push(name);
        }
    }
    assert!(failures.is_empty(), "cases that differ from BoxLang: {failures:?}");
}
