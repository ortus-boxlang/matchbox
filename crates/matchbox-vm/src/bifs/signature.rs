//! Asymmetric keys and digital signatures: `generateKeyPair()`, `signatureCreate()` and
//! `signatureVerify()`.
//!
//! These match the BoxLang JVM functions of the same names, so one script runs on both. Keys move
//! in the formats the JVM and OpenSSL use: Base64 PKCS8 DER and PEM for private keys, Base64 X.509
//! SPKI DER and PEM for public keys. Ed25519 signatures are deterministic and match
//! `openssl pkeyutl -sign -rawin` byte for byte.
//!
//! MatchBox supports Ed25519. The JVM also has Ed448 (and X25519, X448, RSA and EC key pairs);
//! those throw here until a maintained pure-Rust crate covers them.

use crate::types::{BxVM, BxValue};
use base64::Engine;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use ed25519_dalek::pkcs8::{
    DecodePrivateKey, DecodePublicKey, EncodePrivateKey, EncodePublicKey, KeypairBytes,
};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};

/// The algorithm both signature functions use when the caller names none.
const DEFAULT_ALGORITHM: &str = "Ed25519";

/// The signature encodings `signatureCreate()` accepts, in the order error messages list them.
const ENCODINGS: [&str; 3] = ["binary", "base64", "hex"];

/// The key pair algorithms the JVM accepts, in the order its error messages list them.
const JVM_KEY_PAIR_ALGORITHMS: [&str; 6] = ["Ed25519", "Ed448", "X25519", "X448", "RSA", "EC"];

/// The exception type for a key that cannot be read or does not fit the algorithm.
const INVALID_KEY: &str = "InvalidKey";

/// The exception type for a signature algorithm that is not supported.
const UNSUPPORTED_ALGORITHM: &str = "UnsupportedAlgorithm";

/// The exception type for an argument with a value that is not allowed, such as an encoding.
const INVALID_ARGUMENT: &str = "InvalidArgument";

/// The exception type of the JVM's key pair errors, which are plain runtime exceptions.
const RUNTIME_EXCEPTION: &str = "BoxRuntimeException";

/// A standard Base64 decoder that accepts input with or without `=` padding, like Java's.
const STANDARD_LENIENT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// A URL-safe Base64 decoder that accepts input with or without `=` padding, like Java's.
const URL_SAFE_LENIENT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::URL_SAFE,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// `generateKeyPair( algorithm, [keySize], [curve] )`: makes a new key pair.
///
/// Returns a struct with `algorithm`, `privateKey` (Base64 PKCS8 DER), `publicKey` (Base64 X.509
/// SPKI DER), `privatePem` and `publicPem`, in that order, as the JVM does.
///
/// # Errors
///
/// Throws a `BoxRuntimeException` when the algorithm is unknown or not supported by MatchBox, when
/// `keySize` is given for an algorithm other than RSA, when `curve` is given for one other than
/// EC, or when the system has no randomness to make the key from.
pub fn generate_key_pair_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let requested = args
        .first()
        .map(|value| vm.to_string(*value))
        .unwrap_or_default();
    let trimmed = requested.trim();
    let Some(canonical) = JVM_KEY_PAIR_ALGORITHMS
        .iter()
        .find(|name| name.eq_ignore_ascii_case(trimmed))
    else {
        let message = format!(
            "The key pair algorithm [{}] is not supported. Valid algorithms are: {}.",
            requested,
            JVM_KEY_PAIR_ALGORITHMS.join(", ")
        );
        return Err(raise(vm, RUNTIME_EXCEPTION, message));
    };
    if present(args.get(1)) && *canonical != "RSA" {
        return Err(raise(
            vm,
            RUNTIME_EXCEPTION,
            format!(
                "The keySize argument only applies to RSA, not [{}].",
                canonical
            ),
        ));
    }
    if present(args.get(2)) && *canonical != "EC" {
        return Err(raise(
            vm,
            RUNTIME_EXCEPTION,
            format!(
                "The curve argument only applies to EC, not [{}].",
                canonical
            ),
        ));
    }
    if *canonical != DEFAULT_ALGORITHM {
        let message = format!(
            "The key pair algorithm [{}] is not supported in MatchBox yet. Supported algorithms are: {}.",
            canonical, DEFAULT_ALGORITHM
        );
        return Err(raise(vm, RUNTIME_EXCEPTION, message));
    }

    let keys = match new_ed25519_keys() {
        Ok(keys) => keys,
        Err(message) => return Err(raise(vm, RUNTIME_EXCEPTION, message)),
    };
    let result = vm.struct_new_ordered();
    let fields = [
        ("algorithm", canonical.to_string()),
        ("privateKey", STANDARD.encode(&keys.private_der)),
        ("publicKey", STANDARD.encode(&keys.public_der)),
        ("privatePem", pem("PRIVATE KEY", &keys.private_der)),
        ("publicPem", pem("PUBLIC KEY", &keys.public_der)),
    ];
    for (name, text) in fields {
        let value = BxValue::new_ptr(vm.string_new(text));
        vm.struct_set(result, name, value);
    }
    Ok(BxValue::new_ptr(result))
}

/// `signatureCreate( data, privateKey, [algorithm], [encoding] )`: signs data with a private key.
///
/// A string is signed as its UTF-8 bytes and binary as it is. The signature comes back as binary
/// (64 bytes for Ed25519) or as a Base64 or lowercase hex string.
///
/// # Errors
///
/// Throws `UnsupportedAlgorithm` for an algorithm other than Ed25519, `InvalidArgument` for an
/// encoding other than `binary`, `base64` or `hex`, and `InvalidKey` when the key cannot be read,
/// is a public key, or is not an Ed25519 key.
pub fn signature_create_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err(
            "signatureCreate() expects at least 2 arguments: data and privateKey".to_string(),
        );
    }
    let algorithm = match algorithm_argument(vm, args.get(2)) {
        Ok(name) => name,
        Err(message) => return Err(raise(vm, UNSUPPORTED_ALGORITHM, message)),
    };
    let encoding = optional_text(vm, args.get(3)).unwrap_or_else(|| "binary".to_string());
    let encoding = encoding.trim().to_ascii_lowercase();
    if !ENCODINGS.contains(&encoding.as_str()) {
        let message = format!(
            "The signature encoding [{}] is not supported. Valid encodings are: {}.",
            encoding,
            ENCODINGS.join(", ")
        );
        return Err(raise(vm, INVALID_ARGUMENT, message));
    }
    let data = data_bytes(vm, args[0]);
    let key_text = vm.to_string(args[1]);
    let signing_key = match read_signing_key(&key_text) {
        Some(key) => key,
        None => return Err(raise(vm, INVALID_KEY, key_error("private", algorithm))),
    };

    let signature = signing_key.sign(&data).to_bytes();
    Ok(match encoding.as_str() {
        "base64" => BxValue::new_ptr(vm.string_new(STANDARD.encode(signature))),
        "hex" => BxValue::new_ptr(vm.string_new(hex(&signature))),
        _ => BxValue::new_ptr(vm.bytes_new(signature.to_vec())),
    })
}

/// `signatureVerify( data, signature, publicKey, [algorithm] )`: checks a signature.
///
/// Returns true when the signature was made over the data by the private key that matches the
/// public key. A wrong, changed or malformed signature returns false.
///
/// # Errors
///
/// Throws `UnsupportedAlgorithm` for an algorithm other than Ed25519, and `InvalidKey` when the
/// key cannot be read, is a private key, or is not an Ed25519 key.
pub fn signature_verify_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err(
            "signatureVerify() expects at least 3 arguments: data, signature and publicKey"
                .to_string(),
        );
    }
    let algorithm = match algorithm_argument(vm, args.get(3)) {
        Ok(name) => name,
        Err(message) => return Err(raise(vm, UNSUPPORTED_ALGORITHM, message)),
    };
    let key_text = vm.to_string(args[2]);
    let verifying_key = match read_verifying_key(&key_text) {
        Some(key) => key,
        None => return Err(raise(vm, INVALID_KEY, key_error("public", algorithm))),
    };
    let data = data_bytes(vm, args[0]);
    let valid = signature_bytes(vm, args[1])
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .is_some_and(|signature| verifying_key.verify(&data, &signature).is_ok());
    Ok(BxValue::new_bool(valid))
}

/// A new Ed25519 key pair in the DER forms the JVM returns.
struct KeyPairDer {
    /// The private key as PKCS8 v1 DER (48 bytes), the form Java's `getEncoded()` gives.
    private_der: Vec<u8>,
    /// The public key as X.509 SubjectPublicKeyInfo DER (44 bytes).
    public_der: Vec<u8>,
}

/// Makes an Ed25519 key pair from 32 bytes of system randomness.
///
/// # Errors
///
/// Fails when the system has no randomness to give or a key cannot be encoded.
fn new_ed25519_keys() -> Result<KeyPairDer, String> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed)
        .map_err(|error| format!("Could not generate a [Ed25519] key pair: {}", error))?;
    let signing_key = SigningKey::from_bytes(&seed);
    seed.fill(0);
    let private_der = KeypairBytes {
        secret_key: signing_key.to_bytes(),
        public_key: None,
    }
    .to_pkcs8_der()
    .map_err(|error| format!("Could not generate a [Ed25519] key pair: {}", error))?
    .as_bytes()
    .to_vec();
    let public_der = signing_key
        .verifying_key()
        .to_public_key_der()
        .map_err(|error| format!("Could not generate a [Ed25519] key pair: {}", error))?
        .into_vec();
    Ok(KeyPairDer {
        private_der,
        public_der,
    })
}

/// Reads an Ed25519 private key from PEM or Base64 PKCS8 DER, or `None` when it is not one.
fn read_signing_key(text: &str) -> Option<SigningKey> {
    SigningKey::from_pkcs8_der(&key_der(text)?).ok()
}

/// Reads an Ed25519 public key from PEM or Base64 SPKI DER, or `None` when it is not one.
fn read_verifying_key(text: &str) -> Option<VerifyingKey> {
    VerifyingKey::from_public_key_der(&key_der(text)?).ok()
}

/// Strips PEM armor and all whitespace from a key and decodes the Base64 DER that is left.
///
/// Returns `None` when nothing is left or it is not Base64.
///
/// # Examples
///
/// ```ignore
/// assert_eq!(key_der("-----BEGIN PUBLIC KEY-----\nAQID\n-----END PUBLIC KEY-----\n"), Some(vec![1, 2, 3]));
/// ```
fn key_der(text: &str) -> Option<Vec<u8>> {
    let body: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("-----"))
        .flat_map(|line| line.chars())
        .filter(|ch| !ch.is_whitespace())
        .collect();
    if body.is_empty() {
        return None;
    }
    STANDARD_LENIENT.decode(body).ok()
}

/// The bytes of a signature argument, or `None` when it cannot be decoded.
///
/// Binary is used as it is. Text of an even number of hex digits is hex. Other text is Base64,
/// URL-safe when it contains `-` or `_`, with or without padding.
fn signature_bytes(vm: &mut dyn BxVM, value: BxValue) -> Option<Vec<u8>> {
    if value.is_null() {
        return None;
    }
    if let Ok(bytes) = vm.to_bytes(value) {
        return Some(bytes);
    }
    let text = vm.to_string(value);
    decode_signature_text(text.trim())
}

/// Decodes a signature written as hex or Base64 text, or `None` when it is neither.
///
/// # Examples
///
/// ```ignore
/// assert_eq!(decode_signature_text("0aff"), Some(vec![0x0a, 0xff]));
/// assert_eq!(decode_signature_text("Cv8="), Some(vec![0x0a, 0xff]));
/// ```
fn decode_signature_text(text: &str) -> Option<Vec<u8>> {
    if !text.is_empty() && text.len() % 2 == 0 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return (0..text.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&text[index..index + 2], 16).ok())
            .collect();
    }
    if text.contains('-') || text.contains('_') {
        return URL_SAFE_LENIENT.decode(text).ok();
    }
    STANDARD_LENIENT.decode(text).ok()
}

/// The bytes to sign or check: binary as it is, anything else as the UTF-8 bytes of its text.
fn data_bytes(vm: &mut dyn BxVM, value: BxValue) -> Vec<u8> {
    vm.to_bytes(value)
        .unwrap_or_else(|_| vm.to_string(value).into_bytes())
}

/// The canonical name of a signature algorithm argument; Ed25519 when it is absent or blank.
///
/// # Errors
///
/// Fails with the JVM's message when the algorithm is not Ed25519.
fn algorithm_argument(vm: &mut dyn BxVM, value: Option<&BxValue>) -> Result<&'static str, String> {
    let requested = optional_text(vm, value).unwrap_or_default();
    let name = requested.trim();
    if name.is_empty() || name.eq_ignore_ascii_case(DEFAULT_ALGORITHM) {
        return Ok(DEFAULT_ALGORITHM);
    }
    if name.eq_ignore_ascii_case("Ed448") {
        return Err("The signature algorithm [Ed448] is not supported in MatchBox yet. Valid algorithms are: Ed25519.".to_string());
    }
    Err(format!(
        "The signature algorithm [{}] is not supported. Valid algorithms are: {}.",
        requested, DEFAULT_ALGORITHM
    ))
}

/// The text of an optional argument, or `None` when it is absent or null.
fn optional_text(vm: &mut dyn BxVM, value: Option<&BxValue>) -> Option<String> {
    value
        .filter(|value| !value.is_null())
        .map(|value| vm.to_string(*value))
}

/// Whether an optional argument was given a value other than null.
fn present(value: Option<&BxValue>) -> bool {
    value.is_some_and(|value| !value.is_null())
}

/// The JVM's message for a key that cannot be used: `kind` is `private` or `public`.
fn key_error(kind: &str, algorithm: &str) -> String {
    format!(
        "The {} key is not a valid [{}] key. Use the PEM or Base64 DER value from generateKeyPair().",
        kind, algorithm
    )
}

/// Wraps DER in PEM armor with 64-character lines, exactly as the JVM writes it.
///
/// # Examples
///
/// ```ignore
/// assert_eq!(pem("PUBLIC KEY", &[1, 2, 3]), "-----BEGIN PUBLIC KEY-----\nAQID\n-----END PUBLIC KEY-----\n");
/// ```
fn pem(label: &str, der: &[u8]) -> String {
    let body = STANDARD.encode(der);
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(64)
        .map(|chunk| std::str::from_utf8(chunk).unwrap_or_default())
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}

/// Lowercase hex of some bytes.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{:02x}", byte)).collect()
}

/// Throws a typed BoxLang exception and returns the message for the VM to propagate.
fn raise(vm: &mut dyn BxVM, exception_type: &str, message: String) -> String {
    let _ = vm.raise_typed_exception(exception_type, &message, "");
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An Ed25519 private key made by `openssl genpkey -algorithm ed25519`, for tests only.
    const OPENSSL_PRIVATE_PEM: &str = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIC0qjDhLTJ5XOXIzMdRVYVLy/S35zzB68h6Vz09jEz/C\n-----END PRIVATE KEY-----\n";

    /// The hex signature OpenSSL made over "BoxLang signs this" with [`OPENSSL_PRIVATE_PEM`].
    const OPENSSL_SIGNATURE_HEX: &str = "fa62f02f36f10ff80ede95048aad30a478e7beb733f1bae3cdd3aace2284e247a4db6afbba020d645b5aa196cd396ce642973d94e355a8d6e06e62c56ac20c0a";

    /// Checks that hex and both Base64 alphabets decode, and that junk does not.
    #[test]
    fn decodes_signature_text() {
        assert_eq!(decode_signature_text("0aff"), Some(vec![0x0a, 0xff]));
        assert_eq!(decode_signature_text("Cv8="), Some(vec![0x0a, 0xff]));
        assert_eq!(decode_signature_text("Cv8"), Some(vec![0x0a, 0xff]));
        assert_eq!(decode_signature_text("-_8"), Some(vec![0xfb, 0xff]));
        assert_eq!(decode_signature_text("not a signature!"), None);
    }

    /// Checks that PEM armor and line breaks are stripped before the Base64 is decoded.
    #[test]
    fn reads_key_der_from_pem_and_base64() {
        assert_eq!(
            key_der("-----BEGIN PUBLIC KEY-----\nAQID\n-----END PUBLIC KEY-----\n"),
            Some(vec![1, 2, 3])
        );
        assert_eq!(key_der("AQID"), Some(vec![1, 2, 3]));
        assert_eq!(key_der("  \n"), None);
    }

    /// Checks the PEM layout matches the JVM's: 64-character lines and a final newline.
    #[test]
    fn writes_pem_like_the_jvm() {
        let text = pem("PRIVATE KEY", &[0u8; 60]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "-----BEGIN PRIVATE KEY-----");
        assert_eq!(lines[1].len(), 64);
        assert_eq!(lines[3], "-----END PRIVATE KEY-----");
        assert!(text.ends_with("-----\n"));
    }

    /// Checks a new key pair has the JVM's DER sizes and that its keys sign and verify.
    #[test]
    fn new_keys_round_trip() {
        let keys = new_ed25519_keys().expect("keys");
        assert_eq!(keys.private_der.len(), 48);
        assert_eq!(keys.public_der.len(), 44);
        let signing =
            read_signing_key(&pem("PRIVATE KEY", &keys.private_der)).expect("private key");
        let verifying = read_verifying_key(&STANDARD.encode(&keys.public_der)).expect("public key");
        let signature = signing.sign(b"hello");
        assert!(verifying.verify(b"hello", &signature).is_ok());
        assert!(verifying.verify(b"hellO", &signature).is_err());
    }

    /// Checks a signature matches OpenSSL's byte for byte and that keys do not swap roles.
    #[test]
    fn matches_openssl() {
        let signing = read_signing_key(OPENSSL_PRIVATE_PEM).expect("private key");
        assert_eq!(
            hex(&signing.sign(b"BoxLang signs this").to_bytes()),
            OPENSSL_SIGNATURE_HEX
        );
        let public_der = signing
            .verifying_key()
            .to_public_key_der()
            .expect("der")
            .into_vec();
        let public_pem = pem("PUBLIC KEY", &public_der);
        assert!(read_signing_key(&public_pem).is_none());
        assert!(read_verifying_key(OPENSSL_PRIVATE_PEM).is_none());
    }
}
