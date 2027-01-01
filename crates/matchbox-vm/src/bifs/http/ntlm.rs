//! NTLM authentication messages, ported from BoxLang's `NTLMHelper`.
//!
//! [`negotiate`] builds the Type 1 message, [`challenge`] reads the server's Type 2 message and
//! [`authenticate`] answers it with an NTLMv2 Type 3 message. The exchange that sends them lives in the HTTP
//! worker; this module only builds and reads messages.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use md4::{Digest, Md4};
use md5::Md5;

/// The signature every NTLM message starts with.
const SIGNATURE: &[u8; 8] = b"NTLMSSP\0";

/// The negotiate flags BoxLang sends: Unicode, request target, NTLM, always sign, extended session security,
/// target info, 128 and 56 bit.
const FLAGS: u32 = 0x0000_0001 | 0x0000_0004 | 0x0000_0200 | 0x0000_8000 | 0x0008_0000 | 0x0080_0000 | 0x2000_0000 | 0x8000_0000;

/// The Type 1 (negotiate) message, base64 encoded. Neither the domain nor the workstation is advertised.
pub fn negotiate() -> String {
    let mut message = Vec::with_capacity(32);
    message.extend_from_slice(SIGNATURE);
    message.extend_from_slice(&1u32.to_le_bytes());
    message.extend_from_slice(&FLAGS.to_le_bytes());
    message.extend_from_slice(&[0u8; 16]);
    STANDARD.encode(message)
}

/// Decodes and checks a Type 2 (challenge) message from a `WWW-Authenticate: NTLM <challenge>` header.
///
/// # Errors
///
/// Fails when the text is not base64, is shorter than 48 bytes, lacks the signature or is not a Type 2 message.
pub fn challenge(encoded: &str) -> Result<Vec<u8>, String> {
    let message = STANDARD.decode(encoded.trim()).map_err(|_| "Invalid Base64 NTLM Type 2 message".to_string())?;
    if message.len() < 48 {
        return Err("NTLM Type 2 message is too short".to_string());
    }
    if &message[..8] != SIGNATURE {
        return Err("Invalid NTLM message signature".to_string());
    }
    if read_u32(&message, 8) != 2 {
        return Err("NTLM message is not a Type 2 challenge".to_string());
    }
    Ok(message)
}

/// The Type 3 (authenticate) message that answers `type2`, base64 encoded, with an NTLMv2 response.
///
/// # Errors
///
/// Fails when the server did not negotiate NTLM and Unicode, or its target information is missing or malformed.
pub fn authenticate(username: &str, password: &str, domain: &str, workstation: &str, type2: &[u8]) -> Result<String, String> {
    let mut client_challenge = [0u8; 8];
    client_challenge.copy_from_slice(&uuid::Uuid::new_v4().as_bytes()[..8]);
    authenticate_with(username, password, domain, workstation, type2, client_challenge, windows_file_time_now())
}

/// [`authenticate`] with the client challenge and timestamp given, so the message can be checked in tests.
///
/// # Errors
///
/// As [`authenticate`].
fn authenticate_with(
    username: &str,
    password: &str,
    domain: &str,
    workstation: &str,
    type2: &[u8],
    client_challenge: [u8; 8],
    timestamp: u64,
) -> Result<String, String> {
    if type2.len() < 48 || &type2[..8] != SIGNATURE || read_u32(type2, 8) != 2 {
        return Err("Invalid NTLM Type 2 message".to_string());
    }
    let server_challenge = &type2[24..32];
    let server_flags = read_u32(type2, 20);
    if server_flags & 0x0000_0001 == 0 || server_flags & 0x0000_0200 == 0 {
        return Err("Server must negotiate NTLM and Unicode".to_string());
    }
    let info_len = u16::from_le_bytes([type2[40], type2[41]]) as usize;
    let info_offset = read_u32(type2, 44) as usize;
    if info_len < 4 || info_offset > type2.len() || info_len > type2.len() - info_offset {
        return Err("Invalid or missing NTLMv2 target information".to_string());
    }
    let target_info = &type2[info_offset..info_offset + info_len];
    validate_target_info(target_info)?;

    let response_key = ntlm_v2_hash(username, password, domain);
    let blob = ntlm_v2_blob(client_challenge, timestamp, target_info);
    let nt_response = [hmac_md5(&response_key, &[server_challenge, &blob].concat()).as_slice(), &blob].concat();
    // A server-supplied timestamp means the LMv2 response is zeroed.
    let lm_response = if has_timestamp(target_info) {
        vec![0u8; 24]
    } else {
        [hmac_md5(&response_key, &[server_challenge, &client_challenge].concat()).as_slice(), &client_challenge].concat()
    };
    let fields: [Vec<u8>; 6] = [
        lm_response,
        nt_response,
        utf16le(domain),
        utf16le(username),
        utf16le(workstation),
        Vec::new(),
    ];
    let mut message = Vec::new();
    message.extend_from_slice(SIGNATURE);
    message.extend_from_slice(&3u32.to_le_bytes());
    // The header without Version or MIC is 64 bytes; the fields follow in order.
    let mut offset = 64usize;
    for field in &fields {
        let length = u16::try_from(field.len()).map_err(|_| "NTLM field is too large".to_string())?;
        message.extend_from_slice(&length.to_le_bytes());
        message.extend_from_slice(&length.to_le_bytes());
        message.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += field.len();
    }
    message.extend_from_slice(&(server_flags & FLAGS).to_le_bytes());
    for field in &fields {
        message.extend_from_slice(field);
    }
    Ok(STANDARD.encode(message))
}

/// The little-endian `u32` at `offset`.
fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
}

/// `text` as UTF-16LE bytes.
fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// HMAC-MD5 of `data` under `key`.
fn hmac_md5(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<Md5> as Mac>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// The NTLMv2 response key: HMAC-MD5 of the upper-case user name and the domain under the MD4 password hash.
fn ntlm_v2_hash(username: &str, password: &str, domain: &str) -> Vec<u8> {
    let password_hash = Md4::digest(utf16le(password));
    hmac_md5(&password_hash, &utf16le(&format!("{}{domain}", username.to_uppercase())))
}

/// The NTLMv2 client blob: response type, timestamp, client challenge and the server's target information.
fn ntlm_v2_blob(client_challenge: [u8; 8], timestamp: u64, target_info: &[u8]) -> Vec<u8> {
    let mut blob = vec![0x01, 0x01, 0, 0, 0, 0, 0, 0];
    blob.extend_from_slice(&timestamp.to_le_bytes());
    blob.extend_from_slice(&client_challenge);
    blob.extend_from_slice(&[0u8; 4]);
    blob.extend_from_slice(target_info);
    blob.extend_from_slice(&[0u8; 4]);
    blob
}

/// Now as a Windows file time: 100 nanosecond ticks since 1601.
fn windows_file_time_now() -> u64 {
    let millis = chrono::Utc::now().timestamp_millis() as u64;
    (millis + 11_644_473_600_000) * 10_000
}

/// Checks that the target information is a list of AV pairs ending with the terminator.
///
/// # Errors
///
/// Fails when a pair runs past the end or the terminator is missing or not last.
fn validate_target_info(info: &[u8]) -> Result<(), String> {
    let mut position = 0;
    while position + 4 <= info.len() {
        let id = u16::from_le_bytes([info[position], info[position + 1]]);
        let length = u16::from_le_bytes([info[position + 2], info[position + 3]]) as usize;
        position += 4;
        if id == 0 {
            if length != 0 || position != info.len() {
                return Err("Invalid NTLM target information terminator".to_string());
            }
            return Ok(());
        }
        if length > info.len() - position {
            return Err("Invalid NTLM target information AV pair".to_string());
        }
        position += length;
    }
    Err("NTLM target information has no AV_EOL terminator".to_string())
}

/// Whether the target information has a timestamp pair (id 7).
fn has_timestamp(info: &[u8]) -> bool {
    let mut position = 0;
    while position + 4 <= info.len() {
        let id = u16::from_le_bytes([info[position], info[position + 1]]);
        let length = u16::from_le_bytes([info[position + 2], info[position + 3]]) as usize;
        if id == 7 {
            return true;
        }
        if id == 0 {
            return false;
        }
        position += 4 + length;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Type 2 message with the given flags and target information.
    fn type2(flags: u32, info: &[u8]) -> Vec<u8> {
        let mut message = SIGNATURE.to_vec();
        message.extend_from_slice(&2u32.to_le_bytes());
        message.extend_from_slice(&[0u8; 8]);
        message.extend_from_slice(&flags.to_le_bytes());
        message.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        message.extend_from_slice(&[0u8; 8]);
        message.extend_from_slice(&(info.len() as u16).to_le_bytes());
        message.extend_from_slice(&(info.len() as u16).to_le_bytes());
        message.extend_from_slice(&48u32.to_le_bytes());
        message.extend_from_slice(info);
        message
    }

    /// The MD4 digest matches the RFC 1320 test vector.
    #[test]
    fn md4_matches_the_rfc() {
        assert_eq!(format!("{:x}", Md4::digest(b"abc")), "a448017aaf21d8525fc10ae87aa6729d");
    }

    /// The NTLMv2 hash matches the value in the MS-NLMP specification (section 4.2.4.1.1).
    #[test]
    fn ntlm_v2_hash_matches_the_specification() {
        let hash = ntlm_v2_hash("User", "Password", "Domain");
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "0c868a403bfd7a93a3001ef22ef02e3f");
    }

    /// The Type 1 message starts with the signature and type 1.
    #[test]
    fn type1_has_the_signature() {
        assert!(negotiate().starts_with("TlRMTVNTUAAB"));
    }

    /// A Type 3 message has the signature, type 3 and the user name in UTF-16LE.
    #[test]
    fn type3_carries_the_user() {
        let info = [2u8, 0, 2, 0, b'D', 0, 0, 0, 0, 0];
        let message = type2(0x0000_0201, &info);
        let parsed = challenge(&STANDARD.encode(&message)).unwrap();
        let encoded = authenticate_with("bob", "pw", "D", "W", &parsed, [9; 8], 1).unwrap();
        let bytes = STANDARD.decode(encoded).unwrap();
        assert_eq!(&bytes[..8], SIGNATURE);
        assert_eq!(read_u32(&bytes, 8), 3);
        let user = utf16le("bob");
        assert!(bytes.windows(user.len()).any(|window| window == user.as_slice()));
    }

    /// A server that does not negotiate Unicode is refused, as are malformed challenges.
    #[test]
    fn bad_challenges_are_refused() {
        let info = [0u8, 0, 0, 0];
        assert!(authenticate_with("u", "p", "", "", &type2(0x0000_0200, &info), [0; 8], 0).is_err());
        assert!(challenge("not base64!").is_err());
        assert!(challenge(&STANDARD.encode(b"short")).is_err());
    }
}
