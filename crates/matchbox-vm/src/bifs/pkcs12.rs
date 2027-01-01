//! Reading a client identity from a PKCS12 keystore file. Socket TLS and `http()` client certificates share it.

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// A certificate chain, leaf first, and its private key.
pub(crate) type Identity = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

/// Reads the certificate chain and private key of the PKCS12 file at `path`.
///
/// # Errors
///
/// Fails with the reason, without the path, when the file cannot be read, the password is wrong, the format is
/// not PKCS12 or the file holds no private key.
pub(crate) fn read_identity(path: &str, password: &str) -> Result<Identity, String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let store = p12_keystore::KeyStore::from_pkcs12(&bytes, password).map_err(|error| error.to_string())?;
    let (_, entry) = store.private_key_chain().ok_or_else(|| "the file holds no private key".to_string())?;
    let chain = entry.chain().iter().map(|certificate| CertificateDer::from(certificate.as_der().to_vec())).collect();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(entry.key().to_vec()));
    Ok((chain, key))
}
