//! TLS settings of `socketNew()`: the `tls` option, and the rustls configurations built from it.
//!
//! The option follows the BoxLang JVM rules: `true` for the defaults, or a struct with `verify`, `trust`,
//! `clientCert`, `clientCertPassword`, `serverName` and `clientAuth`. A client checks the certificate chain and
//! the host name against the system roots (the bundled Mozilla roots when the system has none) plus the PEM file
//! named by `trust`. A server needs `clientCert`, a PKCS12 file with its certificate and private key.

use crate::types::{BxVM, BxValue};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, ring};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::{
    ClientConfig, DigitallySignedStruct, Error as TlsError, RootCertStore, ServerConfig, SignatureScheme,
};
use std::sync::{Arc, OnceLock};

/// The `tls` option keys, lower case, in the order the error message lists them.
const KNOWN_KEYS: [&str; 6] = ["verify", "trust", "clientcert", "clientcertpassword", "servername", "clientauth"];

/// The parsed `tls` option of a socket.
#[derive(Debug, Clone)]
pub(super) struct TlsOptions {
    /// Whether a client checks the server certificate.
    verify: bool,
    /// A PEM file with extra certificate authorities.
    trust: Option<String>,
    /// A PKCS12 file with the certificate and private key of this side.
    client_cert: Option<String>,
    /// The password of the PKCS12 file.
    client_cert_password: Option<String>,
    /// The name to check the certificate against and to send as SNI, instead of the host.
    server_name: Option<String>,
    /// Whether a server asks every client for a certificate signed by one of the `trust` authorities.
    client_auth_required: bool,
}

impl TlsOptions {
    /// Reads the `tls` option value.
    ///
    /// Returns `None` for null and `false`, the defaults for `true`.
    ///
    /// # Errors
    /// Returns an error when the value is not a boolean or struct, when a key is unknown, or when `clientAuth` is
    /// neither `false` nor `"required"`.
    pub(super) fn from_value(vm: &mut dyn BxVM, value: BxValue) -> Result<Option<Self>, String> {
        if value.is_null() || (value.is_bool() && !value.as_bool()) {
            return Ok(None);
        }
        if value.is_bool() {
            return Ok(Some(Self::defaults()));
        }
        let id = match value.as_gc_id() {
            Some(id) if vm.is_struct_value(value) => id,
            _ => return Err("The tls option must be true, false or a struct".to_string()),
        };
        let keys = vm.struct_key_array(id);
        for key in &keys {
            if !KNOWN_KEYS.contains(&key.to_ascii_lowercase().as_str()) {
                return Err(format!(
                    "Unknown tls option [{key}]. Valid options are: verify, trust, clientCert, clientCertPassword, serverName, clientAuth"
                ));
            }
        }
        let find = |vm: &mut dyn BxVM, name: &str| -> Option<BxValue> {
            keys.iter()
                .find(|key| key.eq_ignore_ascii_case(name))
                .map(|key| vm.struct_get(id, key))
                .filter(|value| !value.is_null())
        };
        let text = |vm: &mut dyn BxVM, name: &str| -> Option<String> {
            find(vm, name).map(|value| vm.to_string(value)).filter(|text| !text.is_empty())
        };
        let client_auth = find(vm, "clientAuth");
        let client_auth_required = match client_auth {
            None => false,
            Some(value) if value.is_bool() && !value.as_bool() => false,
            Some(value) if vm.to_string(value).eq_ignore_ascii_case("required") => true,
            Some(_) => return Err("The tls option clientAuth must be false or \"required\"".to_string()),
        };
        let verify = match find(vm, "verify") {
            Some(value) => boolean_of(vm, value, "verify")?,
            None => true,
        };
        Ok(Some(Self {
            verify,
            trust: text(vm, "trust"),
            client_cert: text(vm, "clientCert"),
            client_cert_password: text(vm, "clientCertPassword"),
            server_name: text(vm, "serverName"),
            client_auth_required,
        }))
    }

    /// The options of `tls: true`: verify, no extra roots, no certificate.
    pub(super) fn defaults() -> Self {
        Self {
            verify: true,
            trust: None,
            client_cert: None,
            client_cert_password: None,
            server_name: None,
            client_auth_required: false,
        }
    }

    /// The name a client checks the certificate against: `serverName` when set, else the host it connected to.
    ///
    /// # Errors
    /// Returns an error when the name is not a valid DNS name or IP address.
    pub(super) fn server_name_for(&self, host: &str) -> Result<ServerName<'static>, String> {
        let name = self.server_name.as_deref().unwrap_or(host);
        ServerName::try_from(name.to_string()).map_err(|error| format!("The TLS server name [{name}] is not valid: {error}"))
    }

    /// Builds the configuration for the client side of a connection.
    ///
    /// # Errors
    /// Returns an error when the `trust` or `clientCert` file cannot be read.
    pub(super) fn client_config(&self) -> Result<Arc<ClientConfig>, String> {
        let builder = ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(setup_error)?;
        let builder = if self.verify {
            builder.with_root_certificates(self.client_roots()?)
        } else {
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(AcceptAnyCertificate { provider: provider() }))
        };
        let config = match self.identity()? {
            Some((chain, key)) => builder.with_client_auth_cert(chain, key).map_err(setup_error)?,
            None => builder.with_no_client_auth(),
        };
        Ok(Arc::new(config))
    }

    /// Builds the configuration for the server side of a connection.
    ///
    /// # Errors
    /// Returns an error when `clientCert` is missing or unreadable, or `clientAuth` is `"required"` without `trust`.
    pub(super) fn server_config(&self) -> Result<Arc<ServerConfig>, String> {
        let (chain, key) = self.identity()?.ok_or_else(|| {
            "A TLS server needs the tls option clientCert, the PKCS12 file with its certificate and private key".to_string()
        })?;
        let builder = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(setup_error)?;
        let builder = if self.client_auth_required {
            let trust = self.trust.as_deref().ok_or_else(|| {
                "The tls option clientAuth \"required\" needs the tls option trust, the PEM file with the certificate authorities of the clients".to_string()
            })?;
            let mut roots = RootCertStore::empty();
            add_pem_file(&mut roots, trust)?;
            let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider())
                .build()
                .map_err(|error| format!("Could not set up TLS: {error}"))?;
            builder.with_client_cert_verifier(verifier)
        } else {
            builder.with_no_client_auth()
        };
        let config = builder.with_single_cert(chain, key).map_err(setup_error)?;
        Ok(Arc::new(config))
    }

    /// The roots a client trusts: the system roots, or the bundled ones when there are none, plus `trust`.
    fn client_roots(&self) -> Result<RootCertStore, String> {
        let mut roots = RootCertStore::empty();
        roots.roots.extend(default_roots().roots.iter().cloned());
        if let Some(path) = &self.trust {
            add_pem_file(&mut roots, path)?;
        }
        Ok(roots)
    }

    /// Reads the PKCS12 identity: the certificate chain, leaf first, and its private key.
    ///
    /// Returns `None` when no `clientCert` is set.
    fn identity(&self) -> Result<Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>, String> {
        let Some(path) = &self.client_cert else {
            return Ok(None);
        };
        let describe = |reason: String| format!("Could not read the tls clientCert file [{path}]: {reason}");
        let bytes = std::fs::read(path).map_err(|error| describe(error.to_string()))?;
        let password = self.client_cert_password.as_deref().unwrap_or("");
        let store = p12_keystore::KeyStore::from_pkcs12(&bytes, password).map_err(|error| describe(error.to_string()))?;
        let (_, entry) = store
            .private_key_chain()
            .ok_or_else(|| describe("the file holds no private key".to_string()))?;
        let chain = entry
            .chain()
            .iter()
            .map(|certificate| CertificateDer::from(certificate.as_der().to_vec()))
            .collect();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(entry.key().to_vec()));
        Ok(Some((chain, key)))
    }
}

/// Reads a boolean the way BoxLang does: `true`, `false`, a number (zero is false) or `yes`, `no`, `true`, `false` as text.
///
/// # Errors
/// Returns an error for any other value, so a misspelled `verify` can never switch verification off by accident.
fn boolean_of(vm: &dyn BxVM, value: BxValue, name: &str) -> Result<bool, String> {
    if value.is_bool() {
        return Ok(value.as_bool());
    }
    if value.is_number() {
        return Ok(if value.is_int() { value.as_int() != 0 } else { value.as_number() != 0.0 });
    }
    match vm.to_string(value).trim().to_ascii_lowercase().as_str() {
        "true" | "yes" => Ok(true),
        "false" | "no" => Ok(false),
        other => match other.parse::<f64>() {
            Ok(number) => Ok(number != 0.0),
            Err(_) => Err(format!("The tls option {name} must be true or false")),
        },
    }
}

/// The ring crypto provider every socket uses.
fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// Wraps a rustls setup failure as a message.
fn setup_error(error: TlsError) -> String {
    format!("Could not set up TLS: {error}")
}

/// Adds every certificate of a PEM file to `roots`.
///
/// # Errors
/// Returns an error when the file cannot be read or holds no certificate.
fn add_pem_file(roots: &mut RootCertStore, path: &str) -> Result<(), String> {
    let describe = |reason: String| format!("Could not read the tls trust file [{path}]: {reason}");
    let mut added = 0;
    for certificate in CertificateDer::pem_file_iter(path).map_err(|error| describe(error.to_string()))? {
        let certificate = certificate.map_err(|error| describe(error.to_string()))?;
        roots.add(certificate).map_err(|error| describe(error.to_string()))?;
        added += 1;
    }
    if added == 0 {
        return Err(describe("the file holds no certificate".to_string()));
    }
    Ok(())
}

/// The roots every client trusts, loaded once: the system store, or the bundled Mozilla roots when it is empty.
fn default_roots() -> &'static RootCertStore {
    static ROOTS: OnceLock<RootCertStore> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        let (added, _) = roots.add_parsable_certificates(native.certs);
        if added == 0 {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
        roots
    })
}

/// A certificate verifier that accepts every certificate, for `verify: false`.
///
/// Signatures are still checked, so the peer must own the key of the certificate it presents.
#[derive(Debug)]
struct AcceptAnyCertificate {
    /// The provider whose algorithms check the handshake signatures.
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for AcceptAnyCertificate {
    /// Accepts the certificate without looking at it.
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        Ok(ServerCertVerified::assertion())
    }

    /// Checks a TLS 1.2 handshake signature.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    /// Checks a TLS 1.3 handshake signature.
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    /// The signature schemes the provider can check.
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}
