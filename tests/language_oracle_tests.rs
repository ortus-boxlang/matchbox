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

/// Copies a folder case into a fresh directory under the target dir, so a run cannot touch the checked-in files.
fn copy_case(case: &std::path::Path, name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("matchbox-oracle-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("case dir");
    for entry in fs::read_dir(case).expect("case folder").flatten() {
        fs::copy(entry.path(), dir.join(entry.file_name())).expect("copy case file");
    }
    dir
}

/// The folder cases hold an `Application.bx` (or none) beside `main.bxs`; the expected output was recorded from
/// BoxLang running `main.bxs` in that folder. They run from source, and as a native binary built in the folder and
/// started from another one.
#[test]
fn folder_cases_match_boxlang_from_source_and_as_a_native_binary() {
    let mut cases: Vec<PathBuf> = fs::read_dir(oracle_dir().join("folders"))
        .expect("folders dir")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_dir())
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no folder cases found");
    let mut failures = Vec::new();
    for case in cases {
        let name = case.file_name().unwrap().to_string_lossy().into_owned();
        let expected = fs::read_to_string(case.join("expected.out")).expect("expected output");
        let dir = copy_case(&case, &name);
        let source = Command::new(env!("CARGO_BIN_EXE_matchbox")).arg("main.bxs").current_dir(&dir).output().expect("run matchbox");
        if !source.status.success() || String::from_utf8_lossy(&source.stdout) != expected {
            failures.push(format!("{name} (source): {}", String::from_utf8_lossy(&source.stdout)));
        }
        let binary = dir.join("case-bin");
        let built = Command::new(env!("CARGO_BIN_EXE_matchbox"))
            .args(["--target", "native", "--keep-documentation", "--output"])
            .arg(&binary)
            .arg("main.bxs")
            .current_dir(&dir)
            .output()
            .expect("build native");
        if !built.status.success() {
            failures.push(format!("{name} (native build): {}", String::from_utf8_lossy(&built.stderr)));
        } else {
            let elsewhere = std::env::temp_dir();
            let native = Command::new(&binary).current_dir(&elsewhere).output().expect("run native");
            if !native.status.success() || String::from_utf8_lossy(&native.stdout) != expected {
                failures.push(format!("{name} (native): {}", String::from_utf8_lossy(&native.stdout)));
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
    assert!(failures.is_empty(), "folder cases that differ from BoxLang: {failures:#?}");
}
