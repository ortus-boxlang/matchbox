//! The payload of a macOS (64-bit Mach-O) executable lives in its own segment `__MATCHBOX`, section `__payload`.
//!
//! `codesign` hashes every segment and rewrites only the end of `__LINKEDIT`, so a payload in a segment of its own
//! is covered by the signature and is still found afterwards. The segment is inserted in front of `__LINKEDIT`,
//! which keeps the segment indexes of every other segment (the fixup chains refer to them) and moves `__LINKEDIT`
//! and everything in it further into the file. Every load command that points into `__LINKEDIT` moves with it.
//!
//! The runner's own signature (the linker signs arm64 executables) cannot survive the change, so it is removed:
//! the result is unsigned and is signed afterwards, ad hoc with `codesign --force --sign -` or with a certificate.

use super::{align_up, read_u32, read_u64};
use anyhow::{Result, bail};

/// `LC_SEGMENT_64`.
const LC_SEGMENT_64: u32 = 0x19;
/// `LC_SYMTAB`.
const LC_SYMTAB: u32 = 0x2;
/// `LC_DYSYMTAB`.
const LC_DYSYMTAB: u32 = 0xb;
/// `LC_CODE_SIGNATURE`.
const LC_CODE_SIGNATURE: u32 = 0x1d;
/// `LC_NOTE`.
const LC_NOTE: u32 = 0x31;
/// `LC_DYLD_INFO` and `LC_DYLD_INFO_ONLY`.
const LC_DYLD_INFO: [u32; 2] = [0x22, 0x8000_0022];
/// The commands that are one `linkedit_data_command`: split info, function starts, data in code, code signing
/// DRs, linker optimization hints, the export trie and the chained fixups.
const LC_LINKEDIT_DATA: [u32; 7] = [0x1e, 0x26, 0x29, 0x2b, 0x2e, 0x8000_0033, 0x8000_0034];
/// The size of the Mach-O 64-bit header.
const HEADER: usize = 32;
/// The size of an `LC_SEGMENT_64` command without sections, and of one section.
const SEGMENT: usize = 72;
const SECTION: usize = 80;
/// The size of the command this module adds: a segment with one section.
const PAYLOAD_COMMAND: usize = SEGMENT + SECTION;
/// The segment and section names of the payload, padded with zeros to 16 bytes.
const SEGMENT_NAME: [u8; 16] = *b"__MATCHBOX\0\0\0\0\0\0";
const SECTION_NAME: [u8; 16] = *b"__payload\0\0\0\0\0\0\0";
/// The name of the segment that holds the symbol tables and the signature.
const LINKEDIT_NAME: [u8; 16] = *b"__LINKEDIT\0\0\0\0\0\0";

/// One load command: where it starts in the file and how long it is.
#[derive(Clone, Copy)]
struct Command {
    /// The offset of the command.
    at: usize,
    /// The `cmd` field.
    kind: u32,
    /// The `cmdsize` field.
    size: usize,
}

/// Reads the load commands of a 64-bit Mach-O file.
fn commands(bytes: &[u8]) -> Result<Vec<Command>> {
    if bytes.len() < HEADER {
        bail!("the Mach-O file is truncated");
    }
    let count = read_u32(bytes, 16)? as usize;
    let total = read_u32(bytes, 20)? as usize;
    let mut found = Vec::with_capacity(count);
    let mut at = HEADER;
    for _ in 0..count {
        let kind = read_u32(bytes, at)?;
        let size = read_u32(bytes, at + 4)? as usize;
        if size < 8 || size % 8 != 0 || at + size > HEADER + total || at + size > bytes.len() {
            bail!("the Mach-O file has an invalid load command at offset {at}");
        }
        found.push(Command { at, kind, size });
        at += size;
    }
    Ok(found)
}

/// Adds the segment `__MATCHBOX` holding `payload` in front of `__LINKEDIT`.
///
/// # Errors
///
/// Fails when the file is not a thin 64-bit Mach-O executable, already has the segment, has `__LINKEDIT` anywhere
/// but at the end of the file, or has no room in its header for another load command (link the runner with
/// `-headerpad`).
pub(super) fn insert(runner: &[u8], payload: &[u8]) -> Result<Vec<u8>> {
    let page: u64 = if read_u32(runner, 4)? == 0x0100_000c { 0x4000 } else { 0x1000 };
    let commands = commands(runner)?;
    let mut linkedit = None;
    let mut signature = None;
    let mut first_data = u64::MAX;
    for command in &commands {
        if command.kind == LC_SEGMENT_64 {
            let name = &runner[command.at + 8..command.at + 24];
            if name == SEGMENT_NAME {
                bail!("the runner already has a __MATCHBOX segment");
            }
            if name == LINKEDIT_NAME {
                linkedit = Some(*command);
            }
            for section in 0..read_u32(runner, command.at + 64)? as usize {
                let at = command.at + SEGMENT + section * SECTION;
                let (size, offset) = (read_u64(runner, at + 40)?, u64::from(read_u32(runner, at + 48)?));
                if size > 0 && offset > 0 {
                    first_data = first_data.min(offset);
                }
            }
        } else if command.kind == LC_CODE_SIGNATURE {
            signature = Some(*command);
        }
    }
    let Some(linkedit) = linkedit else {
        bail!("the runner has no __LINKEDIT segment");
    };
    let old_size = read_u64(runner, linkedit.at + 48)?;
    let (vm_address, file_offset) = (read_u64(runner, linkedit.at + 24)?, read_u64(runner, linkedit.at + 40)?);
    if file_offset + old_size != runner.len() as u64 {
        bail!("the runner has data after __LINKEDIT");
    }
    // the runner's signature sits at the end of __LINKEDIT; it is invalid once the file changes, so it goes
    let mut new_size = old_size;
    let mut removed = 0usize;
    if let Some(signature) = signature {
        let (offset, size) = (u64::from(read_u32(runner, signature.at + 8)?), u64::from(read_u32(runner, signature.at + 12)?));
        if offset < file_offset || offset + size != file_offset + old_size {
            bail!("the runner's code signature is not at the end of __LINKEDIT");
        }
        new_size = offset - file_offset;
        removed = signature.size;
    }
    let used = read_u32(runner, 20)? as usize - removed + PAYLOAD_COMMAND;
    if (HEADER + used) as u64 > first_data {
        bail!("the runner's Mach-O header has no room for another load command: link it with -headerpad 0x400");
    }

    let padded = align_up(payload.len() as u64, page);
    let linkedit_end = file_offset + new_size;
    let mut out = Vec::with_capacity(runner.len() + padded as usize);
    out.extend_from_slice(&runner[..file_offset as usize]);
    out[HEADER..HEADER + read_u32(runner, 20)? as usize].fill(0);
    out.extend_from_slice(payload);
    out.resize((file_offset + padded) as usize, 0);
    out.extend_from_slice(&runner[file_offset as usize..linkedit_end as usize]);

    let mut at = HEADER;
    let mut count = 0u32;
    for command in &commands {
        if command.kind == LC_CODE_SIGNATURE {
            continue;
        }
        let mut bytes = runner[command.at..command.at + command.size].to_vec();
        if command.at == linkedit.at {
            write_command(&mut out, at, &payload_command(vm_address, file_offset, padded, payload.len() as u64));
            at += PAYLOAD_COMMAND;
            count += 1;
            put_u64(&mut bytes, 24, vm_address + padded);
            put_u64(&mut bytes, 32, align_up(new_size, page));
            put_u64(&mut bytes, 40, file_offset + padded);
            put_u64(&mut bytes, 48, new_size);
        } else {
            shift_offsets(&mut bytes, command.kind, file_offset, padded);
        }
        write_command(&mut out, at, &bytes);
        at += bytes.len();
        count += 1;
    }
    out[16..20].copy_from_slice(&count.to_le_bytes());
    out[20..24].copy_from_slice(&((at - HEADER) as u32).to_le_bytes());
    Ok(out)
}

/// Finds the contents of the section `__payload` of the segment `__MATCHBOX`.
///
/// # Errors
///
/// Fails when the file is not a 64-bit Mach-O executable, has no such segment, or the section lies outside the
/// file.
pub(super) fn locate(exe: &[u8]) -> Result<&[u8]> {
    for command in commands(exe)? {
        if command.kind == LC_SEGMENT_64 && exe[command.at + 8..command.at + 24] == SEGMENT_NAME {
            for section in 0..read_u32(exe, command.at + 64)? as usize {
                let at = command.at + SEGMENT + section * SECTION;
                if exe[at..at + 16] == SECTION_NAME {
                    let size = usize::try_from(read_u64(exe, at + 40)?)?;
                    let offset = read_u32(exe, at + 48)? as usize;
                    return match exe.get(offset..offset.saturating_add(size)) {
                        Some(payload) => Ok(payload),
                        None => bail!("the __payload section lies outside the file"),
                    };
                }
            }
        }
    }
    bail!("no payload: the executable has no __MATCHBOX segment")
}

/// The load command for the payload segment: read-only, one section, placed where `__LINKEDIT` was.
fn payload_command(vm_address: u64, file_offset: u64, padded: u64, size: u64) -> Vec<u8> {
    let mut bytes = vec![0u8; PAYLOAD_COMMAND];
    bytes[..4].copy_from_slice(&LC_SEGMENT_64.to_le_bytes());
    bytes[4..8].copy_from_slice(&(PAYLOAD_COMMAND as u32).to_le_bytes());
    bytes[8..24].copy_from_slice(&SEGMENT_NAME);
    put_u64(&mut bytes, 24, vm_address);
    put_u64(&mut bytes, 32, padded);
    put_u64(&mut bytes, 40, file_offset);
    put_u64(&mut bytes, 48, padded);
    bytes[56..60].copy_from_slice(&1u32.to_le_bytes()); // maxprot: read
    bytes[60..64].copy_from_slice(&1u32.to_le_bytes()); // initprot: read
    bytes[64..68].copy_from_slice(&1u32.to_le_bytes()); // one section
    let section = &mut bytes[SEGMENT..];
    section[..16].copy_from_slice(&SECTION_NAME);
    section[16..32].copy_from_slice(&SEGMENT_NAME);
    section[32..40].copy_from_slice(&vm_address.to_le_bytes());
    section[40..48].copy_from_slice(&size.to_le_bytes());
    section[48..52].copy_from_slice(&(file_offset as u32).to_le_bytes());
    bytes
}

/// Moves every file offset in a load command that points at or past `from` by `delta` bytes.
fn shift_offsets(command: &mut [u8], kind: u32, from: u64, delta: u64) {
    let fields: &[usize] = match kind {
        LC_SYMTAB => &[8, 16],
        LC_DYSYMTAB => &[32, 40, 48, 56, 64, 72],
        kind if LC_DYLD_INFO.contains(&kind) => &[8, 16, 24, 32, 40],
        kind if LC_LINKEDIT_DATA.contains(&kind) => &[8],
        _ => &[],
    };
    for &field in fields {
        let value = u64::from(u32::from_le_bytes(command[field..field + 4].try_into().unwrap()));
        if value >= from {
            command[field..field + 4].copy_from_slice(&((value + delta) as u32).to_le_bytes());
        }
    }
    if kind == LC_NOTE {
        let value = u64::from_le_bytes(command[24..32].try_into().unwrap());
        if value >= from {
            put_u64(command, 24, value + delta);
        }
    }
}

/// Writes `bytes` at `at`.
fn write_command(out: &mut [u8], at: usize, bytes: &[u8]) {
    out[at..at + bytes.len()].copy_from_slice(bytes);
}

/// Writes a little-endian `u64` at `at`.
fn put_u64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a command with `size` bytes, `kind` and the given little-endian `u32` fields.
    fn command(kind: u32, size: usize, fields: &[(usize, u32)]) -> Vec<u8> {
        let mut bytes = vec![0u8; size];
        bytes[..4].copy_from_slice(&kind.to_le_bytes());
        bytes[4..8].copy_from_slice(&(size as u32).to_le_bytes());
        for &(at, value) in fields {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    /// A segment command named `name` with no sections.
    fn segment(name: &[u8], vm: u64, vm_size: u64, offset: u64, size: u64) -> Vec<u8> {
        let mut bytes = command(LC_SEGMENT_64, SEGMENT, &[]);
        bytes[8..8 + name.len()].copy_from_slice(name);
        for (at, value) in [(24, vm), (32, vm_size), (40, offset), (48, size)] {
            put_u64(&mut bytes, at, value);
        }
        bytes
    }

    /// An arm64 runner: header padding, a 16 KiB `__TEXT`, and `__LINKEDIT` with a symbol table and a signature.
    fn sample(signed: bool) -> Vec<u8> {
        let mut text = segment(b"__TEXT", 0x1_0000_0000, 0x4000, 0, 0x4000);
        text[64..68].copy_from_slice(&1u32.to_le_bytes());
        let mut section = vec![0u8; SECTION];
        section[..6].copy_from_slice(b"__text");
        section[40..48].copy_from_slice(&0x100u64.to_le_bytes());
        section[48..52].copy_from_slice(&0x1000u32.to_le_bytes());
        text.extend_from_slice(&section);
        text[4..8].copy_from_slice(&((SEGMENT + SECTION) as u32).to_le_bytes());
        let linkedit_size = if signed { 0x300 } else { 0x200 };
        let mut commands = vec![
            text,
            segment(b"__LINKEDIT", 0x1_0000_4000, 0x4000, 0x4000, linkedit_size),
            command(LC_SYMTAB, 24, &[(8, 0x4000), (16, 0x4100)]),
            command(0x8000_0034, 16, &[(8, 0x4180), (12, 0x40)]),
        ];
        if signed {
            commands.push(command(LC_CODE_SIGNATURE, 16, &[(8, 0x4200), (12, 0x100)]));
        }
        let size: usize = commands.iter().map(Vec::len).sum();
        let mut bytes = vec![0u8; 0x4000 + linkedit_size as usize];
        bytes[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
        bytes[4..8].copy_from_slice(&0x0100_000cu32.to_le_bytes());
        bytes[16..20].copy_from_slice(&(commands.len() as u32).to_le_bytes());
        bytes[20..24].copy_from_slice(&(size as u32).to_le_bytes());
        let mut at = HEADER;
        for command in commands {
            bytes[at..at + command.len()].copy_from_slice(&command);
            at += command.len();
        }
        bytes[0x1000..0x1004].copy_from_slice(b"CODE");
        bytes[0x4100..0x4104].copy_from_slice(b"SYMS");
        bytes
    }

    #[test]
    fn the_payload_gets_a_segment_and_linkedit_moves_after_it() {
        let exe = insert(&sample(false), b"hello payload").unwrap();
        assert_eq!(locate(&exe).unwrap(), b"hello payload");
        assert_eq!(&exe[0x1000..0x1004], b"CODE", "code stays where it was");
        // __MATCHBOX takes __LINKEDIT's place (16 KiB on arm64) and __LINKEDIT follows it
        assert_eq!(exe.len(), 0x4000 + 0x4000 + 0x200);
        assert_eq!(&exe[0x8100..0x8104], b"SYMS");
        let commands = commands(&exe).unwrap();
        assert_eq!(commands.len(), 5);
        let linkedit = commands.iter().find(|c| exe[c.at + 8..c.at + 18] == *b"__LINKEDIT").unwrap();
        assert_eq!(read_u64(&exe, linkedit.at + 40).unwrap(), 0x8000);
        assert_eq!(read_u64(&exe, linkedit.at + 24).unwrap(), 0x1_0000_8000);
        let symtab = commands.iter().find(|c| c.kind == LC_SYMTAB).unwrap();
        assert_eq!((read_u32(&exe, symtab.at + 8).unwrap(), read_u32(&exe, symtab.at + 16).unwrap()), (0x8000, 0x8100));
        let fixups = commands.iter().find(|c| c.kind == 0x8000_0034).unwrap();
        assert_eq!(read_u32(&exe, fixups.at + 8).unwrap(), 0x8180);
    }

    #[test]
    fn the_runners_signature_is_removed() {
        let exe = insert(&sample(true), b"hello payload").unwrap();
        assert_eq!(locate(&exe).unwrap(), b"hello payload");
        let commands = commands(&exe).unwrap();
        assert!(commands.iter().all(|c| c.kind != LC_CODE_SIGNATURE));
        assert_eq!(commands.len(), 5);
        assert_eq!(exe.len(), 0x4000 + 0x4000 + 0x200, "the signature's bytes are cut off");
        assert!(!exe.ends_with(crate::bundle::MAGIC));
    }

    #[test]
    fn refuses_a_runner_with_no_header_room_or_data_after_linkedit() {
        let mut full = sample(false);
        // the section's data begins right after the commands: no room for 152 more bytes
        let end = HEADER + read_u32(&full, 20).unwrap() as usize;
        let text = HEADER;
        full[text + SEGMENT + 48..text + SEGMENT + 52].copy_from_slice(&(end as u32 + 8).to_le_bytes());
        assert!(insert(&full, b"x").unwrap_err().to_string().contains("no room"));
        let mut trailing = sample(false);
        trailing.extend_from_slice(b"extra");
        assert!(insert(&trailing, b"x").unwrap_err().to_string().contains("after __LINKEDIT"));
        assert!(locate(&sample(false)).is_err());
    }
}
