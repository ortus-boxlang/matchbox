//! What this MatchBox build is: the one place `getBoxVersionInfo()`, the `server` scope and the module records
//! read it from. The build script of this crate fills it in.

/// The MatchBox version, as `matchbox --version` prints it.
pub const VERSION: &str = env!("MATCHBOX_VERSION");

/// When this build was made, `yyyy-mm-dd hh:mm:ss`, or empty when the build machine could not tell.
pub const BUILD_DATE: &str = env!("MATCHBOX_BUILD_DATE");

/// The short git commit of this build, or empty when it was not built from a git checkout.
pub const COMMIT: &str = env!("MATCHBOX_COMMIT");

/// The Rust target triple this build runs on, such as `x86_64-unknown-linux-gnu`.
pub const TARGET: &str = env!("MATCHBOX_TARGET");

/// The version of the Rust compiler that made this build, such as `1.91.0`.
pub const RUSTC_VERSION: &str = env!("MATCHBOX_RUSTC_VERSION");
