//! One request on the wire. [`Prepared`] is what the VM side built, [`Event`] is what comes back.
//!
//! Natively an [`Exchange`] runs the request on its own thread with `reqwest` and sends events over a bounded
//! channel, so `send()` can wait without blocking other fibers and stop a stream by dropping the exchange. In the
//! browser the exchange is driven by `fetch` (see the `browser` module). Either way the body arrives decoded from
//! its `Content-Encoding`, in chunks of at most [`CHUNK_SIZE`] bytes.

/// The most bytes one [`Event::Chunk`] carries, as BoxLang's binary stream buffer.
pub(super) const CHUNK_SIZE: usize = 8192;

/// The settings that need their own `reqwest` client, beyond the pooled connection settings.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub(super) struct Transport {
    /// Only HTTP/1.1.
    pub(super) http1: bool,
    /// Bypass system proxies.
    pub(super) no_proxy: bool,
    /// Connect over IPv4 only.
    pub(super) ipv4_only: bool,
    /// Accept any server certificate and report its fingerprint.
    pub(super) cert_info: bool,
    /// Accept only the server certificate with this SHA-256.
    pub(super) trust: Option<[u8; 32]>,
}

/// The credentials of an NTLM handshake.
#[derive(Debug, Clone)]
pub(super) struct Ntlm {
    /// The user.
    pub(super) username: String,
    /// The password.
    pub(super) password: String,
    /// The domain, possibly empty.
    pub(super) domain: String,
    /// The workstation, possibly empty.
    pub(super) workstation: String,
}

/// A request ready to go out.
#[derive(Debug, Clone)]
pub(super) struct Prepared {
    /// The final URL.
    pub(super) url: String,
    /// The method.
    pub(super) method: String,
    /// The headers, in order; a name may repeat.
    pub(super) headers: Vec<(String, String)>,
    /// The body; empty for none.
    pub(super) body: Vec<u8>,
    /// The NTLM handshake to run first, if any.
    pub(super) ntlm: Option<Ntlm>,
    /// The client options.
    pub(super) transport: Transport,
}

/// The status line and headers of a response.
#[derive(Debug, Clone)]
pub(super) struct Head {
    /// The status code.
    pub(super) status: u16,
    /// `HTTP/1.1` or `HTTP/2`, as BoxLang reports the version.
    pub(super) version: String,
    /// The headers in the order received, names lowercase.
    pub(super) headers: Vec<(String, String)>,
    /// The URL of the response, after redirects.
    pub(super) url: String,
    /// The SHA-256 of the server certificate, when `certInfo()` asked for it.
    pub(super) certificate: Option<String>,
}

/// Why a request failed before or while its body arrived.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum FailureKind {
    /// It timed out while connecting.
    Timeout,
    /// It could not connect: an unknown host or a refused connection.
    Connect,
    /// The TLS handshake failed.
    Tls,
    /// Any other I/O or protocol failure.
    Io,
    /// A failure BoxLang raises as an exception instead of putting it in the result.
    Raise,
    /// A malformed NTLM challenge, which BoxLang reports as an `IllegalArgumentException`.
    Argument,
}

/// A failure with its message.
#[derive(Debug, Clone)]
pub(super) struct Failure {
    /// What kind of failure.
    pub(super) kind: FailureKind,
    /// The message.
    pub(super) message: String,
}

/// What an exchange reports, in order: a head, chunks, then the end; or a failure at any point.
#[derive(Debug)]
pub(super) enum Event {
    /// The status line and headers arrived.
    Head(Head),
    /// Decoded body bytes.
    Chunk(Vec<u8>),
    /// The body ended; `received` is the raw byte count before decoding.
    End {
        /// Raw bytes received.
        received: u64,
    },
    /// The request failed.
    Fail(Failure),
}

#[cfg(all(target_arch = "wasm32", feature = "js"))]
pub(super) use super::browser::Exchange;
#[cfg(all(target_arch = "wasm32", not(feature = "js")))]
pub(super) use unsupported::Exchange;

/// A WebAssembly build without the `js` feature has no way to reach the network.
#[cfg(all(target_arch = "wasm32", not(feature = "js")))]
mod unsupported {
    use super::super::client::ClientCore;
    use super::{Event, Prepared};
    use crate::types::{BxVM, Tracer};

    /// An exchange that cannot start.
    pub(in super::super) struct Exchange;

    impl Exchange {
        /// Always fails: there is no transport.
        ///
        /// # Errors
        ///
        /// Always, with a message that names the missing feature.
        pub(in super::super) fn start(
            _vm: &mut dyn BxVM,
            _core: &ClientCore,
            _prepared: Prepared,
        ) -> Result<Self, String> {
            Err("http() is not available in this WebAssembly build: only a browser build (--target js) can send requests, with fetch".into())
        }

        /// Never reached, because [`Exchange::start`] fails.
        pub(in super::super) fn poll(&mut self, _vm: &mut dyn BxVM) -> Option<Event> {
            None
        }

        /// Holds no values.
        pub(in super::super) fn trace(&self, _tracer: &mut dyn Tracer) {}
    }
}
#[cfg(not(target_arch = "wasm32"))]
pub(super) use native::{Exchange, build_client};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::io::Read;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
    use std::time::Duration;

    use super::super::client::{ClientCore, ClientSettings};
    use super::super::ntlm;
    use super::{CHUNK_SIZE, Event, Failure, FailureKind, Head, Prepared, Transport};

    /// A request running on its own thread. Dropping it stops the request at its next read.
    pub(in super::super) struct Exchange {
        /// The events of the worker thread.
        events: Receiver<Event>,
        /// Whether the end or a failure was received.
        finished: bool,
    }

    impl Exchange {
        /// Starts `prepared` on the client of `core`.
        ///
        /// # Errors
        ///
        /// Fails when the client cannot be built, such as for an unreadable client certificate.
        pub(in super::super) fn start(
            _vm: &mut dyn crate::types::BxVM,
            core: &ClientCore,
            prepared: Prepared,
        ) -> Result<Self, String> {
            // NTLM authenticates a connection, so the handshake gets a client of its own: its pool holds only the
            // connection the challenge came on, and the answer goes out on it.
            let client = if prepared.ntlm.is_some() {
                build_client(&core.settings, &prepared.transport)?
            } else {
                core.transport(&prepared.transport)?
            };
            let (sender, events) = sync_channel(16);
            std::thread::Builder::new()
                .name("matchbox-http".into())
                .spawn(move || run(&client, prepared, &sender))
                .map_err(|error| format!("Could not start the HTTP request: {error}"))?;
            Ok(Self { events, finished: false })
        }

        /// The next event, or `None` when none is ready yet.
        pub(in super::super) fn poll(&mut self, _vm: &mut dyn crate::types::BxVM) -> Option<Event> {
            if self.finished {
                return None;
            }
            match self.events.try_recv() {
                Ok(event) => {
                    self.finished = matches!(event, Event::End { .. } | Event::Fail(_));
                    Some(event)
                }
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    self.finished = true;
                    Some(Event::Fail(Failure {
                        kind: FailureKind::Io,
                        message: "The connection closed unexpectedly".into(),
                    }))
                }
            }
        }

        /// The worker holds no VM values, so there is nothing to keep alive.
        pub(in super::super) fn trace(&self, _tracer: &mut dyn crate::types::Tracer) {}
    }

    /// Runs the request and sends its events. Stops as soon as the receiver is gone.
    fn run(client: &reqwest::blocking::Client, prepared: Prepared, sender: &SyncSender<Event>) {
        let response = match &prepared.ntlm {
            Some(credentials) => ntlm_handshake(client, &prepared, credentials),
            None => request(client, &prepared, None).send().map_err(|error| failure(&error)),
        };
        let response = match response {
            Ok(response) => response,
            Err(failure) => {
                let _ = sender.send(Event::Fail(failure));
                return;
            }
        };
        let head = head(&response, prepared.transport.cert_info);
        let encoding = head
            .headers
            .iter()
            .find(|(name, _)| name == "content-encoding")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        if sender.send(Event::Head(head)).is_err() {
            return;
        }
        let received = Arc::new(AtomicU64::new(0));
        let mut reader = decoder(Counting { inner: response, count: Arc::clone(&received) }, &encoding);
        let mut buffer = vec![0u8; CHUNK_SIZE];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    if sender.send(Event::Chunk(buffer[..read].to_vec())).is_err() {
                        return;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => {
                    let _ = sender.send(Event::Fail(Failure { kind: FailureKind::Io, message: error.to_string() }));
                    return;
                }
            }
        }
        let _ = sender.send(Event::End { received: received.load(Ordering::Relaxed) });
    }

    /// The `reqwest` request for `prepared`, with `authorization` replacing any `Authorization` header.
    fn request(
        client: &reqwest::blocking::Client,
        prepared: &Prepared,
        authorization: Option<&str>,
    ) -> reqwest::blocking::RequestBuilder {
        let method = reqwest::Method::from_bytes(prepared.method.as_bytes()).unwrap_or(reqwest::Method::GET);
        let mut builder = client.request(method, &prepared.url);
        for (name, value) in &prepared.headers {
            if authorization.is_some() && name.eq_ignore_ascii_case("authorization") {
                continue;
            }
            builder = builder.header(name.as_str(), value.as_str());
        }
        if let Some(value) = authorization {
            builder = builder.header("Authorization", value);
        }
        builder.body(prepared.body.clone())
    }

    /// Runs the NTLM handshake: a Type 1 message without a body, the server's challenge, then the request with the
    /// Type 3 answer.
    ///
    /// # Errors
    ///
    /// Fails like any request, raises when the server sends no challenge, and reports a malformed challenge as an
    /// argument failure.
    fn ntlm_handshake(
        client: &reqwest::blocking::Client,
        prepared: &Prepared,
        credentials: &super::Ntlm,
    ) -> Result<reqwest::blocking::Response, Failure> {
        let negotiate = format!("NTLM {}", ntlm::negotiate());
        let mut first = request(client, prepared, Some(&negotiate));
        first = first.body(Vec::new());
        let mut response = first.send().map_err(|error| failure(&error))?;
        let challenge = response
            .headers()
            .get_all("www-authenticate")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find_map(|value| value.strip_prefix("NTLM ").map(str::to_string));
        // Read the challenge body to its end, so the connection goes back to the pool for the answer.
        let _ = std::io::copy(&mut response, &mut std::io::sink());
        drop(response);
        let Some(challenge) = challenge else {
            return Err(Failure {
                kind: FailureKind::Raise,
                message: "NTLM login failed: No challenge received from server.".into(),
            });
        };
        let argument = |message: String| Failure { kind: FailureKind::Argument, message };
        let type2 = ntlm::challenge(&challenge).map_err(argument)?;
        let answer = ntlm::authenticate(
            &credentials.username,
            &credentials.password,
            &credentials.domain,
            &credentials.workstation,
            &type2,
        )
        .map_err(argument)?;
        request(client, prepared, Some(&format!("NTLM {answer}"))).send().map_err(|error| failure(&error))
    }

    /// The head of `response`.
    fn head(response: &reqwest::blocking::Response, cert_info: bool) -> Head {
        let version = if response.version() == reqwest::Version::HTTP_2 { "HTTP/2" } else { "HTTP/1.1" };
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str().to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
            .collect();
        let certificate = cert_info.then(|| {
            use sha2::{Digest, Sha256};
            response
                .extensions()
                .get::<reqwest::tls::TlsInfo>()
                .and_then(|info| info.peer_certificate())
                .map(|der| Sha256::digest(der).iter().map(|byte| format!("{byte:02x}")).collect::<String>())
        });
        Head {
            status: response.status().as_u16(),
            version: version.into(),
            headers,
            url: response.url().to_string(),
            certificate: certificate.flatten(),
        }
    }

    /// Classifies a `reqwest` error, with the innermost message as Java reports it.
    fn failure(error: &reqwest::Error) -> Failure {
        let mut message = error.without_url_ref();
        let mut tls = false;
        let mut pending: Vec<&(dyn std::error::Error + 'static)> =
            std::error::Error::source(error).into_iter().collect();
        while let Some(inner) = pending.pop() {
            tls |= inner.is::<rustls::Error>();
            message = inner.to_string();
            // An `io::Error` does not list the error it wraps as its source, so look inside it too.
            if let Some(wrapped) = inner.downcast_ref::<std::io::Error>().and_then(std::io::Error::get_ref) {
                pending.push(wrapped);
            } else if let Some(source) = inner.source() {
                pending.push(source);
            }
        }
        let kind = if error.is_timeout() {
            FailureKind::Timeout
        } else if tls {
            FailureKind::Tls
        } else if error.is_connect() {
            FailureKind::Connect
        } else {
            FailureKind::Io
        };
        Failure { kind, message }
    }

    /// The text of an error without its URL.
    trait WithoutUrl {
        /// The message, without the URL `reqwest` appends.
        fn without_url_ref(&self) -> String;
    }

    impl WithoutUrl for reqwest::Error {
        fn without_url_ref(&self) -> String {
            let mut copy = self.to_string();
            if let Some(url) = self.url() {
                copy = copy.replace(&format!(" for url ({url})"), "");
            }
            copy
        }
    }

    /// A reader that counts the raw bytes it passes on.
    struct Counting<R> {
        /// The reader counted.
        inner: R,
        /// The running count, shared with the worker.
        count: Arc<AtomicU64>,
    }

    impl<R: Read> Read for Counting<R> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let read = self.inner.read(buffer)?;
            self.count.fetch_add(read as u64, Ordering::Relaxed);
            Ok(read)
        }
    }

    /// Wraps `reader` in the decoders for `encoding`, last applied first; unknown encodings are passed through.
    fn decoder<'a, R: Read + 'a>(reader: R, encoding: &str) -> Box<dyn Read + 'a> {
        let mut reader: Box<dyn Read + 'a> = Box::new(reader);
        for coding in encoding.split(',').rev().map(|coding| coding.trim().to_ascii_lowercase()) {
            reader = match coding.as_str() {
                "gzip" => Box::new(flate2::read::MultiGzDecoder::new(reader)),
                "deflate" => Box::new(flate2::read::ZlibDecoder::new(reader)),
                _ => reader,
            };
        }
        reader
    }

    /// Builds the `reqwest` client for `settings` and `transport`. Deadlines are kept by the VM side, so the client
    /// has none besides the connection timeout.
    ///
    /// # Errors
    ///
    /// Fails with BoxLang's messages for a missing or unreadable client certificate, and when TLS cannot be set up.
    pub(in super::super) fn build_client(
        settings: &ClientSettings,
        transport: &Transport,
    ) -> Result<reqwest::blocking::Client, String> {
        let policy = if settings.redirect {
            // Java's NORMAL policy: follow, except from HTTPS to HTTP, at most five times.
            reqwest::redirect::Policy::custom(|attempt| {
                let downgrade = attempt.previous().last().is_some_and(|previous| previous.scheme() == "https")
                    && attempt.url().scheme() == "http";
                if downgrade {
                    attempt.stop()
                } else if attempt.previous().len() > 5 {
                    attempt.error("Too many redirects")
                } else {
                    attempt.follow()
                }
            })
        } else {
            reqwest::redirect::Policy::none()
        };
        let mut builder = reqwest::blocking::Client::builder().redirect(policy).timeout(None::<Duration>);
        if settings.connect_timeout > 0 {
            builder = builder.connect_timeout(Duration::from_secs(settings.connect_timeout));
        }
        if transport.http1 {
            builder = builder.http1_only();
        }
        if transport.no_proxy {
            builder = builder.no_proxy();
        }
        if let (Some(server), Some(port)) = (&settings.proxy_server, settings.proxy_port) {
            let mut proxy = reqwest::Proxy::all(format!("http://{server}:{port}"))
                .map_err(|error| format!("Invalid proxy: {error}"))?;
            if let (Some(user), Some(password)) = (&settings.proxy_user, &settings.proxy_password) {
                proxy = proxy.basic_auth(user, password);
            }
            builder = builder.proxy(proxy);
        }
        if transport.ipv4_only {
            builder = builder.local_address(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
        }
        if transport.cert_info {
            builder = builder.danger_accept_invalid_certs(true).tls_info(true);
        } else if transport.trust.is_some() || settings.client_cert.is_some() {
            builder = builder.use_preconfigured_tls(tls_config(settings, transport)?);
        }
        builder.build().map_err(|error| format!("HTTP client configuration failed: {error}"))
    }

    /// The TLS setup for a pinned server certificate or a client certificate.
    ///
    /// # Errors
    ///
    /// Fails with BoxLang's messages when the client certificate is missing or cannot be read.
    fn tls_config(settings: &ClientSettings, transport: &Transport) -> Result<rustls::ClientConfig, String> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .map_err(|error| format!("HTTP client configuration failed: {error}"))?;
        let builder = match transport.trust {
            Some(fingerprint) => builder.dangerous().with_custom_certificate_verifier(Arc::new(PinnedCertificate {
                fingerprint,
                algorithms: provider.signature_verification_algorithms,
            })),
            None => {
                let mut roots = rustls::RootCertStore::empty();
                roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                builder.with_root_certificates(roots)
            }
        };
        let mut config = match &settings.client_cert {
            Some(path) => {
                let file = std::path::Path::new(path);
                if !file.exists() {
                    return Err(format!("Client certificate file not found: {path}"));
                }
                if std::fs::File::open(file).is_err() {
                    return Err(format!("Client certificate file is not readable: {path}"));
                }
                let password = settings.client_cert_password.as_deref().unwrap_or("");
                let (chain, key) = crate::bifs::pkcs12::read_identity(path, password).map_err(|_| {
                    format!("Failed to load client certificate keystore (check password or file format): {path}")
                })?;
                builder
                    .with_client_auth_cert(chain, key)
                    .map_err(|error| format!("Failed to initialize SSL context with client certificate: {error}"))?
            }
            None => builder.with_no_client_auth(),
        };
        config.alpn_protocols =
            if transport.http1 { vec![b"http/1.1".to_vec()] } else { vec![b"h2".to_vec(), b"http/1.1".to_vec()] };
        Ok(config)
    }

    /// Accepts exactly one server certificate, identified by its SHA-256. The handshake signature is still checked,
    /// so only a server that holds the matching private key is accepted; the chain and host name are not, because
    /// the fingerprint is the identity.
    #[derive(Debug)]
    struct PinnedCertificate {
        /// The SHA-256 of the accepted certificate.
        fingerprint: [u8; 32],
        /// The signature algorithms of the crypto provider.
        algorithms: rustls::crypto::WebPkiSupportedAlgorithms,
    }

    impl rustls::client::danger::ServerCertVerifier for PinnedCertificate {
        fn verify_server_cert(
            &self,
            end_entity: &rustls::pki_types::CertificateDer<'_>,
            _intermediates: &[rustls::pki_types::CertificateDer<'_>],
            _server_name: &rustls::pki_types::ServerName<'_>,
            _ocsp_response: &[u8],
            _now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            use sha2::{Digest, Sha256};
            if Sha256::digest(end_entity.as_ref()).as_slice() == self.fingerprint {
                Ok(rustls::client::danger::ServerCertVerified::assertion())
            } else {
                Err(rustls::Error::General("the server certificate does not match the trusted fingerprint".into()))
            }
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &rustls::pki_types::CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &rustls::pki_types::CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
        }

        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.algorithms.supported_schemes()
        }
    }
}
