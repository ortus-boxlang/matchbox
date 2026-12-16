//! Leaves room in a macOS runner's Mach-O header for the load command that carries a native program's payload.
//!
//! `matchbox --target native` adds a segment (`__MATCHBOX`) to the runner, which needs 152 bytes of header
//! padding that the linker does not leave by default.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg-bins=-Wl,-headerpad,0x400");
    }
}
