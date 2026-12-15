//! Where a native program keeps its payload inside the executable it was built into.
//!
//! A native build is a runner (the VM without a compiler) with the compiled program attached. The attachment must
//! survive code signing, which rewrites the end of a file: Authenticode appends a certificate table to a PE
//! executable and `codesign` rewrites the end of a Mach-O one. So each format keeps the payload in a structure the
//! signers cover and leave in place:
//!
//! | Executable | Payload lives in |
//! |---|---|
//! | PE (Windows) | the section `.mbpay` (see [`pe`]) |
//! | Mach-O (macOS) | the segment `__MATCHBOX`, section `__payload` (see [`macho`]) |
//! | ELF (Linux) and a bare `.bxb` file | a trailer: the payload, its length, then [`crate::bundle::MAGIC`] |
//!
//! [`insert`] builds the executable and [`locate`] finds the payload again. Both the CLI and every runner use
//! them, so the format is decided in this one place.

mod macho;
mod pe;

use crate::bundle::MAGIC;
use anyhow::{Result, bail};

/// The kind of container a payload is stored in, decided by the executable's magic bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Container {
    /// A PE executable.
    Pe,
    /// A 64-bit Mach-O executable.
    MachO,
    /// Anything else: an ELF executable or a bare payload file.
    Trailer,
}

impl Container {
    /// Tells the container of `bytes` from its first bytes.
    fn of(bytes: &[u8]) -> Container {
        if bytes.starts_with(b"MZ") {
            Container::Pe
        } else if bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe]) {
            Container::MachO
        } else {
            Container::Trailer
        }
    }
}

/// Builds an executable from `runner` with `payload` attached in the place its format keeps it.
///
/// An empty `runner` gives a bare payload file (a `.bxb`).
///
/// # Errors
///
/// Fails when the runner is a PE or Mach-O file that cannot take the payload: it is already signed, it has no
/// room in its headers, or it is not laid out the way the linker lays out a MatchBox runner.
pub fn insert(runner: &[u8], payload: &[u8]) -> Result<Vec<u8>> {
    if payload.is_empty() {
        bail!("the payload is empty");
    }
    match Container::of(runner) {
        Container::Pe => pe::insert(runner, payload),
        Container::MachO => macho::insert(runner, payload),
        Container::Trailer => Ok(insert_trailer(runner, payload)),
    }
}

/// Finds the payload of an executable built by [`insert`].
///
/// # Errors
///
/// Fails when the executable carries no payload, or its container is damaged: the section or segment is
/// missing, or the trailer's length does not fit the file.
pub fn locate(exe: &[u8]) -> Result<&[u8]> {
    match Container::of(exe) {
        Container::Pe => pe::locate(exe),
        Container::MachO => macho::locate(exe),
        Container::Trailer => locate_trailer(exe),
    }
}

/// Names the place [`locate`] finds the payload in, for `--verify-payload`.
pub fn location(exe: &[u8]) -> &'static str {
    match Container::of(exe) {
        Container::Pe => "PE section .mbpay",
        Container::MachO => "Mach-O segment __MATCHBOX",
        Container::Trailer => "trailer",
    }
}

/// Appends `payload`, its length and [`MAGIC`] to `runner`.
fn insert_trailer(runner: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(runner.len() + payload.len() + 16);
    bytes.extend_from_slice(runner);
    bytes.extend_from_slice(payload);
    bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    bytes.extend_from_slice(MAGIC);
    bytes
}

/// Reads the payload from the end of `exe`.
fn locate_trailer(exe: &[u8]) -> Result<&[u8]> {
    if exe.len() < 16 || !exe.ends_with(MAGIC) {
        bail!("no payload: the file does not end with the MatchBox marker");
    }
    let length = u64::from_le_bytes(exe[exe.len() - 16..exe.len() - 8].try_into()?);
    let end = exe.len() - 16;
    let start = usize::try_from(length).ok().and_then(|length| end.checked_sub(length));
    match start {
        Some(start) => Ok(&exe[start..end]),
        None => bail!("invalid payload length {length} in the trailer"),
    }
}

/// Reads a little-endian `u16` at `at`.
fn read_u16(bytes: &[u8], at: usize) -> Result<u16> {
    match bytes.get(at..at.saturating_add(2)) {
        Some(b) => Ok(u16::from_le_bytes([b[0], b[1]])),
        None => bail!("the executable is truncated at offset {at}"),
    }
}

/// Reads a little-endian `u32` at `at`.
fn read_u32(bytes: &[u8], at: usize) -> Result<u32> {
    match bytes.get(at..at.saturating_add(4)) {
        Some(b) => Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        None => bail!("the executable is truncated at offset {at}"),
    }
}

/// Reads a little-endian `u64` at `at`.
fn read_u64(bytes: &[u8], at: usize) -> Result<u64> {
    match bytes.get(at..at.saturating_add(8)) {
        Some(b) => Ok(u64::from_le_bytes(b.try_into()?)),
        None => bail!("the executable is truncated at offset {at}"),
    }
}

/// Rounds `value` up to a multiple of `alignment` (a power of two).
fn align_up(value: u64, alignment: u64) -> u64 {
    (value + alignment - 1) & !(alignment - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailer_round_trips_and_rejects_a_bad_length() {
        let exe = insert(b"\x7fELF-runner", b"payload").unwrap();
        assert_eq!(locate(&exe).unwrap(), b"payload");
        assert_eq!(location(&exe), "trailer");
        let mut bad = exe.clone();
        let at = bad.len() - 16;
        bad[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(locate(&bad).is_err());
        assert!(locate(b"\x7fELF-runner").is_err());
    }

    #[test]
    fn an_empty_runner_gives_a_bare_payload_file() {
        let bare = insert(&[], b"payload").unwrap();
        assert_eq!(locate(&bare).unwrap(), b"payload");
    }

    #[test]
    fn an_empty_payload_is_refused() {
        assert!(insert(b"\x7fELF", &[]).is_err());
    }
}
