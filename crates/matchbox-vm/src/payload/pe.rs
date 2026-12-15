//! The payload of a Windows (PE32+) executable lives in an extra section named `.mbpay`.
//!
//! Authenticode signs the headers and every section, and appends its certificate table after them, so a payload
//! in a section is covered by the signature and is still found afterwards. The section is added to the runner
//! before it is signed: a runner that already has a certificate table is refused.

use super::{align_up, read_u16, read_u32};
use anyhow::{Result, bail};

/// The name of the payload section, padded with zeros to eight bytes.
const SECTION_NAME: [u8; 8] = *b".mbpay\0\0";
/// The size of one entry of the section table.
const SECTION_HEADER: usize = 40;
/// `IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ`: data that is mapped read-only.
const SECTION_FLAGS: u32 = 0x4000_0040;
/// The `Magic` of a PE32+ (64-bit) optional header.
const PE32_PLUS: u16 = 0x20b;

/// Where the parts of a PE executable's headers are in the file.
struct Layout {
    /// The offset of the optional header.
    optional: usize,
    /// The offset of the section table.
    sections: usize,
    /// The number of sections.
    count: usize,
}

impl Layout {
    /// Reads the layout from the DOS, COFF and optional headers.
    fn read(bytes: &[u8]) -> Result<Layout> {
        let pe = read_u32(bytes, 0x3c)? as usize;
        if bytes.get(pe..pe + 4) != Some(b"PE\0\0") {
            bail!("not a PE executable: the PE signature is missing");
        }
        let count = read_u16(bytes, pe + 6)? as usize;
        let optional_size = read_u16(bytes, pe + 20)? as usize;
        let optional = pe + 24;
        if read_u16(bytes, optional)? != PE32_PLUS {
            bail!("unsupported PE executable: only 64-bit (PE32+) runners are supported");
        }
        Ok(Layout { optional, sections: optional + optional_size, count })
    }

    /// The offset of section header `index`.
    fn section(&self, index: usize) -> usize {
        self.sections + index * SECTION_HEADER
    }
}

/// Adds the section `.mbpay` holding `payload` to the PE executable `runner`.
///
/// # Errors
///
/// Fails when the runner is not a 64-bit PE file, already carries a certificate table or a `.mbpay` section, or
/// has no room for another entry in its section table.
pub(super) fn insert(runner: &[u8], payload: &[u8]) -> Result<Vec<u8>> {
    let layout = Layout::read(runner)?;
    let optional = layout.optional;
    let directories = read_u32(runner, optional + 108)? as usize;
    if directories > 4 && read_u32(runner, optional + 112 + 4 * 8 + 4)? != 0 {
        bail!("the runner is already signed: add the payload first, then sign the result");
    }
    let section_alignment = u64::from(read_u32(runner, optional + 32)?);
    let file_alignment = u64::from(read_u32(runner, optional + 36)?);
    if !section_alignment.is_power_of_two() || !file_alignment.is_power_of_two() {
        bail!("the runner has an invalid section or file alignment");
    }
    let headers_size = read_u32(runner, optional + 60)? as usize;
    let mut next_address = 0u64;
    let mut first_data = u64::MAX;
    for index in 0..layout.count {
        let at = layout.section(index);
        if runner.get(at..at + 8) == Some(&SECTION_NAME[..]) {
            bail!("the runner already has a .mbpay section");
        }
        let size = u64::from(read_u32(runner, at + 8)?.max(read_u32(runner, at + 16)?));
        next_address = next_address.max(u64::from(read_u32(runner, at + 12)?) + size);
        match read_u32(runner, at + 20)? {
            0 => {}
            data => first_data = first_data.min(u64::from(data)),
        }
    }
    let new_header = layout.section(layout.count);
    let room_end = (headers_size as u64).min(first_data) as usize;
    if new_header + SECTION_HEADER > room_end || runner[new_header..new_header + SECTION_HEADER].iter().any(|b| *b != 0) {
        bail!("the runner's headers have no room for another section");
    }
    let virtual_address = align_up(next_address, section_alignment);
    let raw_size = align_up(payload.len() as u64, file_alignment);
    let raw_offset = align_up(runner.len() as u64, file_alignment);
    let image_size = align_up(virtual_address + payload.len() as u64, section_alignment);

    let mut bytes = runner.to_vec();
    bytes.resize(raw_offset as usize, 0);
    bytes.extend_from_slice(payload);
    bytes.resize((raw_offset + raw_size) as usize, 0);
    let header = &mut bytes[new_header..new_header + SECTION_HEADER];
    header[..8].copy_from_slice(&SECTION_NAME);
    header[8..12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    header[12..16].copy_from_slice(&(virtual_address as u32).to_le_bytes());
    header[16..20].copy_from_slice(&(raw_size as u32).to_le_bytes());
    header[20..24].copy_from_slice(&(raw_offset as u32).to_le_bytes());
    header[36..40].copy_from_slice(&SECTION_FLAGS.to_le_bytes());
    let pe = layout.optional - 24;
    bytes[pe + 6..pe + 8].copy_from_slice(&((layout.count + 1) as u16).to_le_bytes());
    let initialized = read_u32(runner, optional + 8)?.wrapping_add(raw_size as u32);
    bytes[optional + 8..optional + 12].copy_from_slice(&initialized.to_le_bytes());
    bytes[optional + 56..optional + 60].copy_from_slice(&(image_size as u32).to_le_bytes());
    // the checksum is optional for executables and is recomputed by signing tools
    bytes[optional + 64..optional + 68].copy_from_slice(&0u32.to_le_bytes());
    Ok(bytes)
}

/// Finds the contents of the section `.mbpay`.
///
/// # Errors
///
/// Fails when the file is not a 64-bit PE executable, has no `.mbpay` section, or the section lies outside the
/// file.
pub(super) fn locate(exe: &[u8]) -> Result<&[u8]> {
    let layout = Layout::read(exe)?;
    for index in 0..layout.count {
        let at = layout.section(index);
        if exe.get(at..at + 8) == Some(&SECTION_NAME[..]) {
            let size = read_u32(exe, at + 8)? as usize;
            let offset = read_u32(exe, at + 20)? as usize;
            return match exe.get(offset..offset.saturating_add(size)) {
                Some(payload) => Ok(payload),
                None => bail!("the .mbpay section lies outside the file"),
            };
        }
    }
    bail!("no payload: the executable has no .mbpay section")
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A minimal PE32+ file: one `.text` section, `headers` bytes of headers and `data` bytes of section data.
    pub fn sample(headers: usize, certificate: u32) -> Vec<u8> {
        let mut pe = vec![0u8; headers + 0x200];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        pe[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
        pe[0x94..0x96].copy_from_slice(&240u16.to_le_bytes());
        let optional = 0x98;
        pe[optional..optional + 2].copy_from_slice(&PE32_PLUS.to_le_bytes());
        pe[optional + 32..optional + 36].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[optional + 36..optional + 40].copy_from_slice(&0x200u32.to_le_bytes());
        pe[optional + 56..optional + 60].copy_from_slice(&0x2000u32.to_le_bytes());
        pe[optional + 60..optional + 64].copy_from_slice(&(headers as u32).to_le_bytes());
        pe[optional + 108..optional + 112].copy_from_slice(&16u32.to_le_bytes());
        pe[optional + 112 + 36..optional + 112 + 40].copy_from_slice(&certificate.to_le_bytes());
        let text = optional + 240;
        pe[text..text + 8].copy_from_slice(b".text\0\0\0");
        pe[text + 8..text + 12].copy_from_slice(&0x200u32.to_le_bytes());
        pe[text + 12..text + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[text + 16..text + 20].copy_from_slice(&0x200u32.to_le_bytes());
        pe[text + 20..text + 24].copy_from_slice(&(headers as u32).to_le_bytes());
        pe
    }

    #[test]
    fn the_payload_moves_into_a_new_section_and_is_found_again() {
        let runner = sample(0x400, 0);
        let exe = insert(&runner, b"hello payload").unwrap();
        assert_eq!(locate(&exe).unwrap(), b"hello payload");
        assert_eq!(read_u16(&exe, 0x86).unwrap(), 2, "section count");
        assert_eq!(read_u32(&exe, 0x98 + 56).unwrap(), 0x3000, "image size covers the new section");
        // the original bytes are untouched and nothing follows the section's padding
        assert_eq!(&exe[0x400..0x600], &runner[0x400..0x600]);
        assert_eq!(exe.len() % 0x200, 0);
        assert!(!exe.ends_with(crate::bundle::MAGIC));
    }

    #[test]
    fn a_certificate_table_added_after_the_payload_leaves_it_in_place() {
        let mut exe = insert(&sample(0x400, 0), b"hello payload").unwrap();
        // what Authenticode does: append a certificate table and point the data directory at it
        let at = exe.len() as u32;
        exe.extend_from_slice(&[7u8; 0x40]);
        exe[0x98 + 112 + 32..0x98 + 112 + 36].copy_from_slice(&at.to_le_bytes());
        exe[0x98 + 112 + 36..0x98 + 112 + 40].copy_from_slice(&0x40u32.to_le_bytes());
        assert_eq!(locate(&exe).unwrap(), b"hello payload");
    }

    #[test]
    fn refuses_a_signed_runner_and_a_runner_without_header_room() {
        assert!(insert(&sample(0x400, 0x40), b"x").unwrap_err().to_string().contains("already signed"));
        // the section table starts at 0x188: 0x188 + 2 * 40 does not fit in 0x200 bytes of headers
        assert!(insert(&sample(0x1a0, 0), b"x").unwrap_err().to_string().contains("no room"));
    }

    #[test]
    fn a_second_payload_is_refused_and_a_plain_runner_has_none() {
        let exe = insert(&sample(0x400, 0), b"x").unwrap();
        assert!(insert(&exe, b"y").is_err());
        assert!(locate(&sample(0x400, 0)).is_err());
    }
}
