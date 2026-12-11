//! Runs every script in `tests/cache_oracle/cases` on MatchBox and compares it with the output
//! recorded from BoxLang in `tests/cache_oracle/expected`.
//!
//! Cases listed in `tests/cache_oracle/pending.txt` are known not to pass yet. The test is a
//! ratchet: a pending case that starts passing, or any other case that fails, fails the test.

use std::{collections::BTreeSet, fs, path::PathBuf, process::Command};

/// Root of the oracle files.
fn oracle_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("cache_oracle")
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

/// Why `script` does not print `expected`: the exit status and stderr when MatchBox fails, else the
/// first line that differs. `None` when MatchBox exits 0 and prints exactly the expected file.
/// `shared` runs the case with the caches shared between VMs, as the server does.
fn mismatch(script: &std::path::Path, expected: &std::path::Path, shared: bool) -> Option<String> {
    // The tests run side by side and the cases that use the `jdbcoracle` datasource share its database file.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let expected = fs::read_to_string(expected).expect("expected output");
    let mut command = Command::new(env!("CARGO_BIN_EXE_matchbox"));
    command.arg(script).current_dir(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cache_oracle/config"),
    );
    if shared {
        command.env("MATCHBOX_CACHE_SHARED", "1");
    }
    let out = command.output().expect("run matchbox");
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Some(format!(
            "exited with {}: {}",
            out.status,
            stderr.lines().take(3).collect::<Vec<_>>().join(" | ")
        ));
    }
    if stdout == expected {
        return None;
    }
    let (mut got, mut want) = (stdout.lines(), expected.lines());
    for line in 1.. {
        match (got.next(), want.next()) {
            (Some(g), Some(w)) if g == w => continue,
            (g, w) => return Some(format!("line {line}: got {g:?}, expected {w:?}")),
        }
    }
    unreachable!()
}

/// The oracle cases, sorted. Those in `app/` run inside the application next to them.
fn case_names() -> Vec<String> {
    let mut cases: Vec<String> = ["cases", "app"]
        .iter()
        .flat_map(|dir| fs::read_dir(oracle_dir().join(dir)).expect("cases dir"))
        .filter_map(|e| {
            let path = e.ok()?.path();
            (path.extension()? == "bxs")
                .then(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))?
        })
        .collect();
    cases.sort();
    cases
}

/// The script of a case, in `cases/` or in `app/`.
fn script_of(case: &str) -> std::path::PathBuf {
    let plain = oracle_dir().join("cases").join(format!("{case}.bxs"));
    if plain.exists() {
        plain
    } else {
        oracle_dir().join("app").join(format!("{case}.bxs"))
    }
}

#[test]
fn cache_oracle_cases_match_boxlang() {
    let pending = pending();
    let cases = case_names();
    let mut problems = Vec::new();
    for name in &pending {
        if !cases.contains(name) {
            problems.push(format!("{name}: listed in pending.txt but no such case"));
        }
    }
    for case in &cases {
        let script = script_of(case);
        let expected = oracle_dir().join("expected").join(format!("{case}.out"));
        let why = mismatch(&script, &expected, false);
        match (why.is_none(), pending.contains(case)) {
            (false, false) => problems.push(format!(
                "{case}: fails, fix it or add it to pending.txt ({})",
                why.unwrap_or_default()
            )),
            (true, true) => {
                problems.push(format!("{case}: passes now, remove it from pending.txt"))
            }
            _ => {}
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// Cases whose BoxLang output depends on sharing objects by reference, so a shared cache differs on purpose.
/// `shared/` holds what the shared cache prints for the same ideas.
const NOT_SHARED: [&str; 2] = ["14_reference_and_async", "15_odd_keys_and_values"];

#[test]
fn shared_cache_matches_boxlang_except_where_copies_differ() {
    let pending = pending();
    let mut problems = Vec::new();
    for case in case_names()
        .iter()
        .filter(|c| !pending.contains(*c) && !NOT_SHARED.contains(&c.as_str()))
    {
        let script = script_of(case);
        let expected = oracle_dir().join("expected").join(format!("{case}.out"));
        if let Some(why) = mismatch(&script, &expected, true) {
            problems.push(format!(
                "{case}: differs from BoxLang when the cache is shared ({why})"
            ));
        }
    }
    let mut shared: Vec<String> = fs::read_dir(oracle_dir().join("shared"))
        .expect("shared dir")
        .filter_map(|e| {
            e.ok()?
                .path()
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
        })
        .filter(|n| n != "expected")
        .collect();
    shared.sort();
    for case in shared {
        let script = oracle_dir().join("shared").join(format!("{case}.bxs"));
        let expected = oracle_dir()
            .join("shared")
            .join("expected")
            .join(format!("{case}.out"));
        if let Some(why) = mismatch(&script, &expected, true) {
            problems.push(format!(
                "shared/{case}: does not print what shared/expected says ({why})"
            ));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}
