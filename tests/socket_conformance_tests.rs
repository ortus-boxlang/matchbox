//! Runs the socket conformance scripts in `tests/socket_conformance`.
//!
//! The same scripts run against the BoxLang JVM (`SocketConformanceTest`), so both runtimes agree on `socketNew()`.
//! Each script throws when an expectation fails, so a script passes when MatchBox exits with status 0.
//!
//! The TLS script needs certificates. They are generated here, into a temporary folder, for every run, so the
//! repository holds no key material. The folder is passed to the scripts in `SOCKET_TEST_CERT_DIR`: `ca.pem` is
//! the test certificate authority, `identity.p12` (password `changeit`) a certificate for `localhost` and
//! `127.0.0.1` signed by it.

#![cfg(all(feature = "bif-socket", not(target_arch = "wasm32"), not(target_os = "espidf")))]

use p12_keystore::{Certificate, KeyStore, KeyStoreEntry, PrivateKeyChain};
use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
use std::{fs, path::Path, process::Command};

/// The password of the generated `identity.p12`.
const PASSWORD: &str = "changeit";

/// Writes `ca.pem` and `identity.p12` into `dir`.
fn write_test_certificates(dir: &Path) {
    let ca_key = KeyPair::generate().expect("ca key");
    let mut ca_params = CertificateParams::new(Vec::new()).expect("ca params");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).expect("ca certificate");
    fs::write(dir.join("ca.pem"), ca.pem()).expect("write ca.pem");

    let leaf_key = KeyPair::generate().expect("leaf key");
    let leaf_params =
        CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()]).expect("leaf params");
    let leaf = leaf_params.signed_by(&leaf_key, &ca, &ca_key).expect("leaf certificate");

    let chain = PrivateKeyChain::new(
        leaf_key.serialize_der(),
        b"identity",
        [
            Certificate::from_der(leaf.der()).expect("leaf der"),
            Certificate::from_der(ca.der()).expect("ca der"),
        ],
    );
    let mut store = KeyStore::new();
    store.add_entry("identity", KeyStoreEntry::PrivateKeyChain(chain));
    let bytes = store.writer(PASSWORD).write().expect("write identity.p12");
    fs::write(dir.join("identity.p12"), bytes).expect("write identity.p12");
}

/// Runs one conformance script and panics with its output when it fails.
fn run(script: &str) {
    let certificates = tempfile::tempdir().expect("temp dir");
    write_test_certificates(certificates.path());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/socket_conformance").join(script);
    let output = Command::new(env!("CARGO_BIN_EXE_matchbox"))
        .arg(&path)
        .env("SOCKET_TEST_CERT_DIR", certificates.path())
        .output()
        .expect("run matchbox");
    assert!(
        output.status.success(),
        "{script} failed with {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn tcp() {
    run("01_tcp.bxs");
}

#[cfg(unix)]
#[test]
fn unix() {
    run("02_unix.bxs");
}

#[test]
fn timeouts_and_close() {
    run("03_timeouts_and_close.bxs");
}

#[test]
fn udp() {
    run("04_udp.bxs");
}

#[test]
fn tls() {
    run("05_tls.bxs");
}

#[test]
fn options_and_errors() {
    run("06_options_and_errors.bxs");
}

#[test]
fn handlers() {
    run("07_handlers.bxs");
}

#[test]
fn device_protocol() {
    run("08_device_protocol.bxs");
}
