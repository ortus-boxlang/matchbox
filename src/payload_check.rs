//! `matchbox --verify-payload <file>`: checks that a native program still carries its payload, without running it.
//!
//! Code signing rewrites an executable. This finds the payload where its format keeps it (see
//! [`matchbox_vm::payload`]) and decodes it, so a tool that signs a MatchBox program can check afterwards that
//! the payload survived. It does not check the signature itself: `signtool` and `codesign` do that.

use anyhow::{Context, Result};
use matchbox_vm::{bundle::Application, payload, platform::Platform};
use std::path::Path;

/// What was found in a program that carries a valid payload.
pub struct Verified {
    /// The platform the program was built for, or `None` for a file that is not an executable (a `.bxb`).
    pub platform: Option<Platform>,
    /// Where the payload is kept.
    pub location: &'static str,
    /// The size of the payload in bytes.
    pub size: usize,
}

impl std::fmt::Display for Verified {
    /// Writes the three lines `--verify-payload` prints.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let platform = self.platform.map_or("none (not an executable)".to_string(), |p| p.to_string());
        let size = if self.size < 1024 * 1024 {
            format!("{} KB", self.size.div_ceil(1024))
        } else {
            format!("{:.1} MB", self.size as f64 / (1024.0 * 1024.0))
        };
        writeln!(f, "platform: {platform}")?;
        writeln!(f, "payload:  {size} in {}", self.location)?;
        write!(f, "status:   ok")
    }
}

/// Checks the payload of the program in `bytes`.
///
/// # Errors
///
/// Fails when the file carries no payload, the container around it is damaged, or the payload does not decode.
pub fn verify(bytes: &[u8]) -> Result<Verified> {
    let size = payload::locate(bytes)?.len();
    Application::from_executable(bytes).context("the payload does not decode: it was changed or is from another MatchBox version")?;
    Ok(Verified { platform: Platform::of_executable(bytes).ok(), location: payload::location(bytes), size })
}

/// Reads `path` and checks its payload.
///
/// # Errors
///
/// Fails when the file cannot be read, or as [`verify`] does.
pub fn verify_file(path: &Path) -> Result<Verified> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    verify(&bytes).with_context(|| format!("{} has no usable payload", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use matchbox_vm::{Chunk, bundle::Application};

    /// An application with an empty program, attached to `runner`.
    fn program(runner: &[u8]) -> Vec<u8> {
        let application = Application {
            chunk: Chunk::default(),
            modules: Vec::new(),
            resources: Default::default(),
            mappings: Vec::new(),
            modules_home: None,
            scheduler: None,
            templates: Default::default(),
        };
        application.append_to(runner).unwrap()
    }

    #[test]
    fn a_program_with_its_payload_verifies_and_a_damaged_one_does_not() {
        let mut elf = vec![0u8; 64];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[18..20].copy_from_slice(&0x3eu16.to_le_bytes());
        let exe = program(&elf);
        let verified = verify(&exe).unwrap();
        assert_eq!(verified.platform.unwrap().to_string(), "linux-x86_64");
        assert_eq!(verified.location, "trailer");
        assert!(verified.to_string().ends_with("status:   ok"));
        // bytes after the marker, as a signature appended to an ELF file would leave
        let mut signed = exe.clone();
        signed.extend_from_slice(b"signature");
        assert!(verify(&signed).is_err());
        assert!(verify(&elf).is_err());
    }
}
