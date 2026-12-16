//! Runs every case in `tests/application_oracle/cases` on MatchBox, from source and as a native binary,
//! and compares it with the output BoxLang printed (`tests/application_oracle/expected`).
//!
//! A case is a small application: an `Application.bx`, the files it maps, and an entry script
//! (`t.bxs`, or `Launcher.bx` when the case has one). It runs with the case folder as working folder.

use std::{fs, path::{Path, PathBuf}, process::Command};

/// Root of the oracle files.
fn oracle_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("application_oracle")
}

/// The names of the cases, sorted.
fn cases() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(oracle_dir().join("cases"))
        .expect("cases folder")
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The entry file of a case.
fn entry(case: &Path) -> &'static str {
    if case.join("Launcher.bx").exists() { "Launcher.bx" } else { "t.bxs" }
}

/// What a command prints on stdout and its exit code.
fn run_command(command: &mut Command) -> Result<(String, i32), String> {
    let out = command.output().map_err(|e| e.to_string())?;
    Ok((String::from_utf8_lossy(&out.stdout).into_owned(), out.status.code().unwrap_or(-1)))
}

/// What a command prints on stdout, or why it failed.
fn stdout_of(command: &mut Command) -> Result<String, String> {
    let (stdout, code) = run_command(command)?;
    if code != 0 {
        return Err(format!("exited with {code}"));
    }
    Ok(stdout)
}

/// The first line where `got` differs from `expected`.
fn first_difference(got: &str, expected: &str) -> String {
    let (mut got_lines, mut expected_lines) = (got.lines(), expected.lines());
    for line in 1.. {
        match (got_lines.next(), expected_lines.next()) {
            (Some(g), Some(e)) if g == e => continue,
            (g, e) => return format!("line {line}: got {g:?}, expected {e:?}"),
        }
    }
    unreachable!()
}

/// Cases that do not pass yet. Empty: every case passes. A case that fails and is not listed fails the test.
const PENDING: &[&str] = &[];

/// The exit code BoxLang ended a case with: the number in `expected/<case>.exit`, else 0.
fn expected_code(name: &str) -> i32 {
    fs::read_to_string(oracle_dir().join("expected").join(format!("{name}.exit"))).map_or(0, |text| text.trim().parse().expect("exit code"))
}

/// Runs each case with `run` and reports every one that prints something else than BoxLang did, or ends with
/// another exit code.
fn check(run: impl Fn(&Path, &str) -> Result<(String, i32), String>) {
    let mut failures = Vec::new();
    for name in cases() {
        let case = oracle_dir().join("cases").join(&name);
        let expected = fs::read_to_string(oracle_dir().join("expected").join(format!("{name}.txt"))).expect("expected output");
        let outcome = run(&case, entry(&case));
        let failure = match outcome {
            Ok((got, code)) if got == expected && code == expected_code(&name) => None,
            Ok((got, _)) if got != expected => Some(first_difference(&got, &expected)),
            Ok((_, code)) => Some(format!("exit code {code}, expected {}", expected_code(&name))),
            Err(error) => Some(error),
        };
        match (failure, PENDING.contains(&name.as_str())) {
            (Some(why), false) => failures.push(format!("{name}: {why}")),
            (None, true) => failures.push(format!("{name}: passes now, remove it from PENDING")),
            _ => {}
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_cases_print_what_boxlang_prints() {
    check(|case, entry| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_matchbox"));
        command.arg(entry).current_dir(case);
        run_command(&mut command)
    });
}

#[test]
fn a_native_binary_prints_what_boxlang_prints() {
    let out = std::env::temp_dir().join(format!("matchbox_application_oracle_{}", std::process::id()));
    fs::create_dir_all(&out).unwrap();
    check(|case, entry| {
        let exe = out.join(case.file_name().unwrap());
        let mut build = Command::new(env!("CARGO_BIN_EXE_matchbox"));
        build.args(["--target", "native", "--output"]).arg(&exe).arg(entry).current_dir(case);
        stdout_of(&mut build)?;
        run_command(Command::new(&exe).current_dir(case))
    });
    fs::remove_dir_all(&out).ok();
}
