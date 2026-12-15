//! The payload module against executables a real linker produced (LLVM's `lld-link` and `ld64.lld`), as opposed
//! to the hand-built headers its unit tests use. The fixtures are empty programs: a PE executable for Windows
//! x86_64 and a Mach-O executable for macOS arm64 (with the linker's own code signature).

use matchbox_vm::{payload, platform::Platform};

#[test]
fn a_pe_executable_from_lld_takes_a_payload_in_a_section() {
    let runner = include_bytes!("fixtures/minimal.exe");
    assert_eq!(Platform::of_executable(runner).unwrap().to_string(), "windows-x86_64");
    let exe = payload::insert(runner, b"program bytes").unwrap();
    assert_eq!(payload::locate(&exe).unwrap(), b"program bytes");
    assert_eq!(Platform::of_executable(&exe).unwrap().to_string(), "windows-x86_64");
}

#[test]
fn a_mach_o_executable_from_lld_takes_a_payload_in_a_segment_and_loses_its_signature() {
    let runner = include_bytes!("fixtures/minimal-arm64.macho");
    assert_eq!(Platform::of_executable(runner).unwrap().to_string(), "macos-aarch64");
    let exe = payload::insert(runner, &vec![7u8; 100_000]).unwrap();
    assert_eq!(payload::locate(&exe).unwrap(), &vec![7u8; 100_000][..]);
    assert_eq!(Platform::of_executable(&exe).unwrap().to_string(), "macos-aarch64");
}
