//! `--platform`, `--runner`, `--list-platforms` and `--verify-payload`: building a native program for another
//! operating system and processor, and checking that its payload is where its format keeps it.
//!
//! The runners used here are the empty programs `lld` linked for the payload module's own tests (a PE file for
//! Windows x86_64 and a Mach-O file for macOS arm64). They are not runnable runners, but they have the layout of
//! one, which is all packaging looks at.

use std::{fs, path::{Path, PathBuf}, process::Command};

const PE_RUNNER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/crates/matchbox-vm/tests/fixtures/minimal.exe");
const MACHO_RUNNER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/crates/matchbox-vm/tests/fixtures/minimal-arm64.macho");

/// A folder holding `app.bxs` and an empty MatchBox home, so no test reads or writes the user's.
fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("app.bxs"), "println( \"hi\" );\n").unwrap();
    dir
}

/// Runs matchbox in `dir`; returns whether it succeeded, its output and its error output.
fn matchbox(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_matchbox"))
        .current_dir(dir)
        .env("MATCHBOX_HOME", dir.join("home"))
        .args(args)
        .output()
        .unwrap();
    (output.status.success(), String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
}

#[test]
fn list_platforms_names_the_five_platforms() {
    let dir = project();
    let (ok, out, _) = matchbox(dir.path(), &["--list-platforms"]);
    assert!(ok);
    for name in ["linux-x86_64", "linux-aarch64", "macos-x86_64", "macos-aarch64", "windows-x86_64"] {
        assert!(out.contains(name), "{out}");
    }
    assert!(out.contains("downloads on first use"), "{out}");
}

#[test]
fn a_pe_runner_gets_the_payload_in_a_section_and_verifies() {
    let dir = project();
    let (ok, _, err) = matchbox(dir.path(), &["--target", "native", "--runner", PE_RUNNER, "--output", "app.exe", "app.bxs"]);
    assert!(ok, "{err}");
    let (ok, out, err) = matchbox(dir.path(), &["--verify-payload", "app.exe"]);
    assert!(ok, "{err}");
    assert!(out.contains("platform: windows-x86_64") && out.contains("PE section .mbpay") && out.contains("status:   ok"), "{out}");
}

#[test]
fn a_mach_o_runner_gets_the_payload_in_a_segment_and_verifies() {
    let dir = project();
    let (ok, _, err) = matchbox(dir.path(), &["--target", "native", "--platform", "macos-aarch64", "--runner", MACHO_RUNNER, "--output", "app-mac", "app.bxs"]);
    assert!(ok, "{err}");
    let (ok, out, err) = matchbox(dir.path(), &["--verify-payload", "app-mac"]);
    assert!(ok, "{err}");
    assert!(out.contains("platform: macos-aarch64") && out.contains("Mach-O segment __MATCHBOX"), "{out}");
}

#[test]
fn the_default_output_name_follows_the_target_platform() {
    let dir = project();
    let (ok, _, err) = matchbox(dir.path(), &["--target", "native", "--runner", PE_RUNNER, "app.bxs"]);
    assert!(ok, "{err}");
    assert!(dir.path().join("app.exe").is_file());
}

#[test]
fn a_native_program_for_this_machine_runs_and_verifies() {
    let dir = project();
    let (ok, _, err) = matchbox(dir.path(), &["--target", "native", "--output", "app-host", "app.bxs"]);
    assert!(ok, "{err}");
    let run = Command::new(dir.path().join("app-host")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "hi");
    let (ok, out, err) = matchbox(dir.path(), &["--verify-payload", "app-host"]);
    assert!(ok, "{err}");
    assert!(out.contains("status:   ok"), "{out}");
}

#[test]
fn verify_payload_fails_for_a_file_without_one_and_for_one_changed_after_the_build() {
    let dir = project();
    let (ok, _, err) = matchbox(dir.path(), &["--verify-payload", "app.bxs"]);
    assert!(!ok && err.contains("no usable payload"), "{err}");
    let (ok, _, err) = matchbox(dir.path(), &["--target", "native", "--runner", PE_RUNNER, "--output", "app.exe", "app.bxs"]);
    assert!(ok, "{err}");
    // a section that no longer fits the file, as a truncated copy leaves
    let path: PathBuf = dir.path().join("app.exe");
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, &bytes[..bytes.len() - 4096]).unwrap();
    let (ok, _, err) = matchbox(dir.path(), &["--verify-payload", "app.exe"]);
    assert!(!ok, "{err}");
}

#[test]
fn the_options_are_checked_against_each_other() {
    let dir = project();
    let cases: [(&[&str], &str); 5] = [
        (&["--platform", "linux-aarch64", "app.bxs"], "apply to native builds"),
        (&["--target", "native", "--platform", "linux-riscv", "app.bxs"], "valid platforms"),
        (&["--target", "native", "--platform", "linux-aarch64", "--runner", PE_RUNNER, "app.bxs"], "does not match"),
        (&["--target", "x86_64-apple-darwin", "app.bxs"], "--target native --platform"),
        (&["--list-platforms", "app.bxs"], "report only"),
    ];
    for (args, message) in cases {
        let (ok, _, err) = matchbox(dir.path(), args);
        assert!(!ok && err.contains(message), "{args:?}: {err}");
    }
}

/// `--build-module` takes a Rust target triple (module artifacts are keyed by it), not one of the `--target` names
/// of a program build.
#[test]
fn build_module_still_takes_a_rust_target_triple() {
    let dir = project();
    let module = dir.path().join("fixture");
    fs::create_dir_all(&module).unwrap();
    fs::write(module.join("ModuleConfig.bx"), "class { function configure() {} }").unwrap();
    fs::write(module.join("box.json"), r#"{"name":"fixture","version":"1.0.0","slug":"fixture"}"#).unwrap();
    for triple in ["x86_64-unknown-linux-gnu", "aarch64-apple-darwin"] {
        let (ok, _, err) = matchbox(dir.path(), &["--build-module", "fixture", "--target", triple, "--output", "fixture.bxb"]);
        assert!(ok, "{triple}: {err}");
    }
    let (ok, _, err) = matchbox(dir.path(), &["--build-module", "fixture", "--platform", "linux-aarch64", "--target", "native"]);
    assert!(!ok && err.contains("apply to native builds"), "{err}");
}

/// Every target a program build accepts passes the `--target` check (a later step may still fail without its
/// toolchain, but never with `unknown --target`).
#[test]
fn every_program_target_passes_the_target_check() {
    let dir = project();
    for target in ["native", "wasi", "wasi-http", "wasm", "js", "esp32"] {
        let (_, _, err) = matchbox(dir.path(), &["--target", target, "--output", "out", "app.bxs"]);
        assert!(!err.contains("unknown --target"), "{target}: {err}");
    }
}
