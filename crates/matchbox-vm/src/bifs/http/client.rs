//! The pooled HTTP client: MatchBox's equivalent of BoxLang's `BoxHttpClient` and `HttpService` pool.
//!
//! `http()` looks up one [`ClientCore`] per set of connection settings, so requests with the same settings share
//! connections and statistics. [`HttpClientObject`] is how scripts see a client: callbacks get it as
//! `httpClient`, and it answers `getStatistics()` and the other statistics getters of `BoxHttpClient`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{DateTime, Utc};

use crate::types::{BxNativeObject, BxVM, BxValue, NativeCallback};

/// The connection settings `http()` takes. Requests with equal settings share a [`ClientCore`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub(super) struct ClientSettings {
    /// `HTTP/1.1` or `HTTP/2`, as given.
    pub(super) http_version: String,
    /// Whether redirects are followed.
    pub(super) redirect: bool,
    /// The connection timeout in seconds.
    pub(super) connect_timeout: u64,
    /// The proxy host, with [`ClientSettings::proxy_port`].
    pub(super) proxy_server: Option<String>,
    /// The proxy port.
    pub(super) proxy_port: Option<u16>,
    /// The proxy user, with [`ClientSettings::proxy_password`].
    pub(super) proxy_user: Option<String>,
    /// The proxy password.
    pub(super) proxy_password: Option<String>,
    /// The path of a PKCS12 client certificate.
    pub(super) client_cert: Option<String>,
    /// The password of the client certificate.
    pub(super) client_cert_password: Option<String>,
}

impl ClientSettings {
    /// The key BoxLang gives a client with these settings: `bxHttp-` and the SHA-256 of the settings text.
    /// Passwords are not part of the text, only whether one is set.
    fn key(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut text = format!("v={};redir={};timeout={};", self.http_version, self.redirect, self.connect_timeout);
        if let (Some(server), Some(port)) = (&self.proxy_server, self.proxy_port) {
            text.push_str(&format!("proxy={server}:{port};"));
            if let Some(user) = &self.proxy_user {
                text.push_str(&format!(
                    "proxyAuth={user};proxyPass={};",
                    if self.proxy_password.is_some() { "yes" } else { "no" }
                ));
            }
        }
        if let Some(cert) = &self.client_cert {
            text.push_str(&format!(
                "cert={cert};certPass={};",
                if self.client_cert_password.is_some() { "yes" } else { "no" }
            ));
        }
        let hash: String = Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect();
        format!("bxHttp-{hash}")
    }
}

/// The counters of a client, as `BoxHttpClient` keeps them.
#[derive(Default)]
pub(super) struct Statistics {
    /// Requests started.
    pub(super) total: AtomicU64,
    /// Requests that ended without an error.
    pub(super) successful: AtomicU64,
    /// Requests that ended with an error.
    pub(super) failed: AtomicU64,
    /// Requests that timed out.
    pub(super) timeouts: AtomicU64,
    /// Requests that could not connect.
    pub(super) connection_failures: AtomicU64,
    /// Requests whose TLS handshake failed.
    pub(super) tls_failures: AtomicU64,
    /// Requests that failed in the HTTP protocol.
    pub(super) protocol_failures: AtomicU64,
    /// Response body bytes received, before decompression.
    pub(super) bytes_received: AtomicU64,
    /// Request body bytes sent.
    pub(super) bytes_sent: AtomicU64,
    /// The sum of every request's execution time in milliseconds.
    pub(super) total_time: AtomicU64,
    /// The shortest execution time, `u64::MAX` before the first request.
    pub(super) min_time: AtomicU64,
    /// The longest execution time.
    pub(super) max_time: AtomicU64,
}

/// One pooled client: its settings, statistics and, natively, the `reqwest` clients built from them.
pub(super) struct ClientCore {
    /// The settings this client was built from.
    pub(super) settings: ClientSettings,
    /// BoxLang's key for the settings.
    key: String,
    /// The request counters.
    pub(super) stats: Statistics,
    /// When the client was created.
    created_at: DateTime<Utc>,
    /// When a request last started on it.
    last_used: Mutex<Option<DateTime<Utc>>>,
    /// The hosts requests went to, in first-seen order.
    observed_hosts: Mutex<Vec<String>>,
    /// The `reqwest` clients built for each combination of MatchBox-only options.
    #[cfg(not(target_arch = "wasm32"))]
    transports: Mutex<HashMap<super::exchange::Transport, reqwest::blocking::Client>>,
}

impl ClientCore {
    /// A new client with zeroed statistics.
    fn new(settings: ClientSettings) -> Self {
        let stats = Statistics::default();
        stats.min_time.store(u64::MAX, Ordering::Relaxed);
        Self {
            key: settings.key(),
            settings,
            stats,
            created_at: Utc::now(),
            last_used: Mutex::new(None),
            observed_hosts: Mutex::new(Vec::new()),
            #[cfg(not(target_arch = "wasm32"))]
            transports: Mutex::new(HashMap::new()),
        }
    }

    /// Records that a request to `host` starts.
    pub(super) fn request_started(&self, host: Option<&str>) {
        *self.last_used.lock().unwrap_or_else(|e| e.into_inner()) = Some(Utc::now());
        self.stats.total.fetch_add(1, Ordering::Relaxed);
        if let Some(host) = host.filter(|host| !host.is_empty()) {
            let mut hosts = self.observed_hosts.lock().unwrap_or_else(|e| e.into_inner());
            if !hosts.iter().any(|known| known == host) {
                hosts.push(host.to_string());
            }
        }
    }

    /// Records how a request ended: failed or not, its execution time and the bytes it moved.
    pub(super) fn request_finished(&self, failed: bool, millis: u64, received: u64, sent: u64) {
        let stats = &self.stats;
        if failed { &stats.failed } else { &stats.successful }.fetch_add(1, Ordering::Relaxed);
        stats.total_time.fetch_add(millis, Ordering::Relaxed);
        stats.min_time.fetch_min(millis, Ordering::Relaxed);
        stats.max_time.fetch_max(millis, Ordering::Relaxed);
        stats.bytes_received.fetch_add(received, Ordering::Relaxed);
        stats.bytes_sent.fetch_add(sent, Ordering::Relaxed);
    }

    /// The `reqwest` client for `transport`, built on first use.
    ///
    /// # Errors
    ///
    /// Fails when the settings cannot be turned into a client, such as an unreadable client certificate.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn transport(
        &self,
        transport: &super::exchange::Transport,
    ) -> Result<reqwest::blocking::Client, String> {
        let mut clients = self.transports.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(client) = clients.get(transport) {
            return Ok(client.clone());
        }
        let client = super::exchange::build_client(&self.settings, transport)?;
        clients.insert(transport.clone(), client.clone());
        Ok(client)
    }

    /// The value of the statistics getter `name` (lowercase, without `get`), `None` for an unknown name.
    fn statistic(&self, name: &str) -> Option<u64> {
        let stats = &self.stats;
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        Some(match name {
            "totalrequests" => load(&stats.total),
            "successfulrequests" => load(&stats.successful),
            "failedrequests" => load(&stats.failed),
            "timeoutfailures" => load(&stats.timeouts),
            "connectionfailures" => load(&stats.connection_failures),
            "tlsfailures" => load(&stats.tls_failures),
            "httpprotocolfailures" => load(&stats.protocol_failures),
            "bytesreceived" => load(&stats.bytes_received),
            "bytessent" => load(&stats.bytes_sent),
            "totalexecutiontimems" => load(&stats.total_time),
            "averageexecutiontimems" => load(&stats.total_time).checked_div(load(&stats.total)).unwrap_or(0),
            "minexecutiontimems" => Some(load(&stats.min_time)).filter(|min| *min != u64::MAX).unwrap_or(0),
            "maxexecutiontimems" => load(&stats.max_time),
            _ => return None,
        })
    }

    /// Zeroes every counter, as `resetStatistics()`.
    fn reset(&self) {
        let stats = &self.stats;
        for counter in [
            &stats.total,
            &stats.successful,
            &stats.failed,
            &stats.timeouts,
            &stats.connection_failures,
            &stats.tls_failures,
            &stats.protocol_failures,
            &stats.bytes_received,
            &stats.bytes_sent,
            &stats.total_time,
            &stats.max_time,
        ] {
            counter.store(0, Ordering::Relaxed);
        }
        stats.min_time.store(u64::MAX, Ordering::Relaxed);
    }
}

/// The process-wide pool of clients, by settings.
fn pool() -> &'static Mutex<HashMap<ClientSettings, Arc<ClientCore>>> {
    static POOL: OnceLock<Mutex<HashMap<ClientSettings, Arc<ClientCore>>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The pooled client for `settings`, created on first use.
pub(super) fn client_for(settings: ClientSettings) -> Arc<ClientCore> {
    let mut pool = pool().lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(pool.entry(settings.clone()).or_insert_with(|| Arc::new(ClientCore::new(settings))))
}

/// A client as scripts see it: the `httpClient` of callbacks and interceptor data.
#[derive(Clone)]
pub(super) struct HttpClientObject {
    /// The pooled client.
    pub(super) core: Arc<ClientCore>,
}

impl std::fmt::Debug for HttpClientObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BoxHttpClient[{}]", self.core.key)
    }
}

impl HttpClientObject {
    /// Allocates a client object for `core` and returns it as a value.
    pub(super) fn value(vm: &mut dyn BxVM, core: &Arc<ClientCore>) -> BxValue {
        let object = HttpClientObject { core: Arc::clone(core) };
        BxValue::new_ptr(vm.native_object_new(std::rc::Rc::new(std::cell::RefCell::new(object))))
    }

    /// The struct `getStatistics()` returns, with BoxLang's keys.
    fn statistics(&self, vm: &mut dyn BxVM) -> BxValue {
        let core = &self.core;
        let out = vm.struct_new();
        let text = |vm: &mut dyn BxVM, text: &str| BxValue::new_ptr(vm.string_new(text.to_string()));
        let value = text(vm, &core.key);
        vm.struct_set(out, "clientKey", value);
        let value = text(vm, &core.settings.http_version);
        vm.struct_set(out, "httpVersion", value);
        vm.struct_set(out, "followRedirects", BxValue::new_bool(core.settings.redirect));
        vm.struct_set(out, "connectTimeoutSeconds", BxValue::new_number(core.settings.connect_timeout as f64));
        vm.struct_set(out, "connectTimeoutConfigured", BxValue::new_bool(true));
        let hosts = vm.array_new();
        for host in core.observed_hosts.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            let value = text(vm, &host);
            vm.array_push(hosts, value);
        }
        vm.struct_set(out, "observedHosts", BxValue::new_ptr(hosts));
        for (key, name) in [
            ("averageExecutionTimeMs", "averageexecutiontimems"),
            ("bytesReceived", "bytesreceived"),
            ("bytesSent", "bytessent"),
            ("connectionFailures", "connectionfailures"),
            ("failedRequests", "failedrequests"),
            ("httpProtocolFailures", "httpprotocolfailures"),
            ("maxExecutionTimeMs", "maxexecutiontimems"),
            ("minExecutionTimeMs", "minexecutiontimems"),
            ("successfulRequests", "successfulrequests"),
            ("timeoutFailures", "timeoutfailures"),
            ("tlsFailures", "tlsfailures"),
            ("totalExecutionTimeMs", "totalexecutiontimems"),
            ("totalRequests", "totalrequests"),
        ] {
            vm.struct_set(out, key, BxValue::new_number(core.statistic(name).unwrap_or(0) as f64));
        }
        let created = BxValue::new_ptr(vm.datetime_new(core.created_at));
        vm.struct_set(out, "createdAt", created);
        let last_used = *core.last_used.lock().unwrap_or_else(|e| e.into_inner());
        let last_used = last_used.map_or_else(BxValue::new_null, |when| BxValue::new_ptr(vm.datetime_new(when)));
        vm.struct_set(out, "lastUsedTimestamp", last_used);
        BxValue::new_ptr(out)
    }
}

impl BxNativeObject for HttpClientObject {
    /// Returns null: a client exposes its data through methods.
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    /// Ignores the assignment: a client has no settable properties.
    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    /// Text for string conversion: the client key.
    fn display_string(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    /// Runs a `BoxHttpClient` method: `getStatistics`, `resetStatistics`, the statistics getters,
    /// `getCreatedAt`, `getLastUsedTimestamp` and `newRequest( url )`.
    ///
    /// # Errors
    ///
    /// Fails for an unknown method or `newRequest()` without a URL.
    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "getstatistics" => Ok(self.statistics(vm)),
            "resetstatistics" => {
                self.core.reset();
                Ok(BxValue::new_null())
            }
            "getcreatedat" => Ok(BxValue::new_ptr(vm.datetime_new(self.core.created_at))),
            "getlastusedtimestamp" => {
                let last_used = *self.core.last_used.lock().unwrap_or_else(|e| e.into_inner());
                Ok(last_used.map_or_else(BxValue::new_null, |when| BxValue::new_ptr(vm.datetime_new(when))))
            }
            "newrequest" => {
                let url = args.first().map(|url| vm.to_string(*url)).ok_or("newRequest() requires a URL")?;
                Ok(super::request::HttpRequest::value(vm, Arc::clone(&self.core), url))
            }
            other => match other.strip_prefix("get").and_then(|stat| self.core.statistic(stat)) {
                Some(value) => Ok(BxValue::new_number(value as f64)),
                None => Err(format!("BoxHttpClient has no method [{name}]")),
            },
        }
    }

    /// A client has no delegated methods.
    fn delegated_callback(&self, _name: &str) -> Option<NativeCallback> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key hashes the settings text, so equal settings share a key and a password only shows as a flag.
    #[test]
    fn keys_follow_the_settings() {
        let settings =
            ClientSettings { http_version: "HTTP/2".into(), redirect: true, connect_timeout: 15, ..Default::default() };
        assert!(settings.key().starts_with("bxHttp-"));
        assert_eq!(settings.key(), settings.clone().key());
        let other = ClientSettings { redirect: false, ..settings.clone() };
        assert_ne!(settings.key(), other.key());
        let a = ClientSettings {
            client_cert: Some("c".into()),
            client_cert_password: Some("x".into()),
            ..settings.clone()
        };
        let b = ClientSettings { client_cert_password: Some("y".into()), ..a.clone() };
        assert_eq!(a.key(), b.key());
    }

    /// Statistics count requests and reset to zero.
    #[test]
    fn statistics_count() {
        let core = ClientCore::new(ClientSettings::default());
        core.request_started(Some("example.com"));
        core.request_finished(false, 10, 5, 3);
        core.request_started(Some("example.com"));
        core.request_finished(true, 30, 0, 0);
        assert_eq!(core.statistic("totalrequests"), Some(2));
        assert_eq!(core.statistic("failedrequests"), Some(1));
        assert_eq!(core.statistic("averageexecutiontimems"), Some(20));
        assert_eq!(core.statistic("minexecutiontimems"), Some(10));
        assert_eq!(core.observed_hosts.lock().unwrap().len(), 1);
        core.reset();
        assert_eq!(core.statistic("totalrequests"), Some(0));
        assert_eq!(core.statistic("minexecutiontimems"), Some(0));
    }
}
