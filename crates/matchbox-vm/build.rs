use std::process::Command;

/// The first line printed by `program args`, trimmed, or an empty string when it cannot run.
fn first_line(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| text.lines().next().map(|line| line.trim().to_string()))
        .unwrap_or_default()
}

/// The version of the `matchbox` package at the root of the workspace, the one `matchbox --version` prints.
fn workspace_version() -> Option<String> {
    let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").ok()?).join("../../Cargo.toml");
    let text = std::fs::read_to_string(manifest).ok()?;
    let package = text.split("[package]").nth(1)?;
    let line = package.lines().find(|line| line.trim_start().starts_with("version"))?;
    Some(line.split('"').nth(1)?.to_string())
}

fn main() {
    println!("cargo:rustc-env=MATCHBOX_TARGET={}", std::env::var("TARGET").unwrap());
    // What `getBoxVersionInfo()` and the `server` scope report about this build. A release sets MATCHBOX_BUILD_VERSION.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=MATCHBOX_BUILD_VERSION");
    let version = std::env::var("MATCHBOX_BUILD_VERSION")
        .ok()
        .or_else(workspace_version)
        .unwrap_or_else(|| std::env::var("CARGO_PKG_VERSION").unwrap());
    println!("cargo:rustc-env=MATCHBOX_VERSION={version}");
    println!("cargo:rustc-env=MATCHBOX_COMMIT={}", first_line("git", &["rev-parse", "--short", "HEAD"]));
    println!("cargo:rustc-env=MATCHBOX_BUILD_DATE={}", first_line("date", &["+%Y-%m-%d %H:%M:%S"]));
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    // "rustc 1.91.0 (f8297e351 2025-10-28)" -> "1.91.0"
    let rustc_version = first_line(&rustc, &["--version"]).split_whitespace().nth(1).unwrap_or_default().to_string();
    println!("cargo:rustc-env=MATCHBOX_RUSTC_VERSION={rustc_version}");
}
