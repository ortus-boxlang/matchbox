//! The operating systems and processors a native MatchBox program can be built for.
//!
//! A [`Platform`] names one runner: `linux-x86_64`, `linux-aarch64`, `macos-x86_64`, `macos-aarch64` or
//! `windows-x86_64`. The same names are used by `--platform`, `--list-platforms`, the published runner files and
//! the output of `--verify-payload`. [`Platform::of_executable`] reads the platform out of an executable's own
//! header, so a runner file given to `--runner` never has to be trusted by its file name.

use anyhow::{Result, bail};
use std::{fmt, str::FromStr};

/// An operating system a runner exists for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    /// Linux with glibc (ELF executables).
    Linux,
    /// macOS (Mach-O executables).
    Macos,
    /// Windows (PE executables).
    Windows,
}

/// A processor architecture a runner exists for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    /// 64-bit x86.
    X86_64,
    /// 64-bit ARM.
    Aarch64,
}

/// One operating system and processor pair, such as `linux-aarch64`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    /// The operating system.
    pub os: Os,
    /// The processor architecture.
    pub arch: Arch,
}

impl Platform {
    /// Every platform MatchBox publishes a runner for, in the order `--list-platforms` shows them.
    pub const ALL: [Platform; 5] = [
        Platform { os: Os::Linux, arch: Arch::X86_64 },
        Platform { os: Os::Linux, arch: Arch::Aarch64 },
        Platform { os: Os::Macos, arch: Arch::X86_64 },
        Platform { os: Os::Macos, arch: Arch::Aarch64 },
        Platform { os: Os::Windows, arch: Arch::X86_64 },
    ];

    /// The platform this MatchBox runs on, or `None` when it runs on something that has no native runner
    /// (WebAssembly, ESP32, 32-bit or other processors).
    pub fn host() -> Option<Platform> {
        let os = if cfg!(target_os = "linux") {
            Os::Linux
        } else if cfg!(target_os = "macos") {
            Os::Macos
        } else if cfg!(target_os = "windows") {
            Os::Windows
        } else {
            return None;
        };
        let arch = if cfg!(target_arch = "x86_64") {
            Arch::X86_64
        } else if cfg!(target_arch = "aarch64") {
            Arch::Aarch64
        } else {
            return None;
        };
        Some(Platform { os, arch }).filter(|p| Platform::ALL.contains(p))
    }

    /// The Rust target triple of this platform, which native module artifacts are keyed by.
    pub fn triple(self) -> &'static str {
        match (self.os, self.arch) {
            (Os::Linux, Arch::X86_64) => "x86_64-unknown-linux-gnu",
            (Os::Linux, Arch::Aarch64) => "aarch64-unknown-linux-gnu",
            (Os::Macos, Arch::X86_64) => "x86_64-apple-darwin",
            (Os::Macos, Arch::Aarch64) => "aarch64-apple-darwin",
            (Os::Windows, Arch::X86_64) => "x86_64-pc-windows-msvc",
            (Os::Windows, Arch::Aarch64) => "aarch64-pc-windows-msvc",
        }
    }

    /// The suffix of an executable for this platform: `.exe` on Windows, nothing elsewhere.
    pub fn exe_suffix(self) -> &'static str {
        if self.os == Os::Windows { ".exe" } else { "" }
    }

    /// The file name a runner for this platform is published under, such as `runner-windows-x86_64.exe`.
    pub fn runner_file(self) -> String {
        format!("runner-{self}{}", self.exe_suffix())
    }

    /// Reads the platform an executable was built for from its header (ELF, PE or Mach-O).
    ///
    /// # Errors
    ///
    /// Fails when the bytes are not an ELF, PE or thin Mach-O executable, or when it is one for a processor
    /// MatchBox has no runner for.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::platform::Platform;
    /// // an ELF header: 64-bit, little endian, machine 0xb7 (aarch64)
    /// let mut elf = vec![0u8; 64];
    /// elf[..4].copy_from_slice(b"\x7fELF");
    /// elf[4] = 2;
    /// elf[5] = 1;
    /// elf[18..20].copy_from_slice(&0xb7u16.to_le_bytes());
    /// assert_eq!(Platform::of_executable(&elf).unwrap().to_string(), "linux-aarch64");
    /// ```
    pub fn of_executable(bytes: &[u8]) -> Result<Platform> {
        let u16_at = |at: usize| bytes.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        let u32_at = |at: usize| bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        if bytes.starts_with(b"\x7fELF") {
            let arch = match (bytes.get(4), u16_at(18)) {
                (Some(2), Some(0x3e)) => Arch::X86_64,
                (Some(2), Some(0xb7)) => Arch::Aarch64,
                _ => bail!("unsupported ELF executable: MatchBox runners are 64-bit x86_64 or aarch64"),
            };
            return Ok(Platform { os: Os::Linux, arch });
        }
        if bytes.starts_with(b"MZ") {
            let pe = u32_at(0x3c).map(|at| at as usize);
            let machine = pe.filter(|&at| bytes.get(at..at + 4) == Some(b"PE\0\0")).and_then(|at| u16_at(at + 4));
            return match machine {
                Some(0x8664) => Ok(Platform { os: Os::Windows, arch: Arch::X86_64 }),
                _ => bail!("unsupported PE executable: MatchBox runners for Windows are x86_64"),
            };
        }
        if bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe]) {
            return match u32_at(4) {
                Some(0x0100_0007) => Ok(Platform { os: Os::Macos, arch: Arch::X86_64 }),
                Some(0x0100_000c) => Ok(Platform { os: Os::Macos, arch: Arch::Aarch64 }),
                _ => bail!("unsupported Mach-O executable: MatchBox runners for macOS are x86_64 or aarch64"),
            };
        }
        bail!("not an ELF, PE or Mach-O executable")
    }
}

impl fmt::Display for Platform {
    /// Writes the platform as `<os>-<arch>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let os = match self.os {
            Os::Linux => "linux",
            Os::Macos => "macos",
            Os::Windows => "windows",
        };
        let arch = match self.arch {
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "aarch64",
        };
        write!(f, "{os}-{arch}")
    }
}

impl FromStr for Platform {
    type Err = anyhow::Error;

    /// Reads a platform name such as `linux-aarch64`. The error lists the valid names.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::platform::Platform;
    /// assert_eq!("macos-aarch64".parse::<Platform>().unwrap().to_string(), "macos-aarch64");
    /// assert!("linux-riscv".parse::<Platform>().is_err());
    /// ```
    fn from_str(name: &str) -> Result<Self> {
        Platform::ALL.into_iter().find(|p| p.to_string() == name).ok_or_else(|| {
            let valid: Vec<String> = Platform::ALL.iter().map(Platform::to_string).collect();
            anyhow::anyhow!("unknown platform '{name}'; valid platforms: {}", valid.join(", "))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_platform_round_trips_through_its_name() {
        for platform in Platform::ALL {
            assert_eq!(platform.to_string().parse::<Platform>().unwrap(), platform);
        }
    }

    #[test]
    fn runner_files_carry_the_exe_suffix_only_on_windows() {
        assert_eq!("windows-x86_64".parse::<Platform>().unwrap().runner_file(), "runner-windows-x86_64.exe");
        assert_eq!("linux-x86_64".parse::<Platform>().unwrap().runner_file(), "runner-linux-x86_64");
    }

    #[test]
    fn reads_the_platform_from_pe_and_mach_o_headers() {
        let mut pe = vec![0u8; 0x100];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        assert_eq!(Platform::of_executable(&pe).unwrap().to_string(), "windows-x86_64");
        let mut macho = vec![0u8; 32];
        macho[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
        macho[4..8].copy_from_slice(&0x0100_000cu32.to_le_bytes());
        assert_eq!(Platform::of_executable(&macho).unwrap().to_string(), "macos-aarch64");
        assert!(Platform::of_executable(b"#!/bin/sh").is_err());
    }
}
