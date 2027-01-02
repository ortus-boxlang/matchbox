//! The browser [`Exchange`]: `fetch` in place of `reqwest`, with the same events.
//!
//! A small JavaScript controller starts the fetch and hands out one promise at a time: the head, then each body
//! chunk. Each promise becomes a VM future ([`BxVM::js_promise_to_future`]) that [`Exchange::poll`] checks, so
//! `send()` waits without blocking the page. Settings `fetch` cannot honour fail with a clear message, from
//! [`check_client`] when `http()` is called and from [`check_supported`] when the request is sent.

use std::cell::RefCell;
use std::rc::Rc;

use js_sys::{Array, Function, Reflect, Uint8Array};
use wasm_bindgen::{JsCast, JsValue};

use super::client::{ClientCore, ClientSettings};
use super::exchange::{CHUNK_SIZE, Event, Failure, FailureKind, Head, Prepared};
use super::request::RequestState;
use crate::types::{BxVM, BxValue, FutureStatus, Tracer};

/// Starts a fetch and returns its controller: `head()` resolves to the head as JSON, `next()` to `"C"` and the
/// chunk's bytes as Latin-1 text or `"D"` at the end, and `abort()` cancels the request.
const CONTROLLER_JS: &str = r#"
const abort = new AbortController();
let reader = null;
const response = fetch(url, { method, headers, body, redirect: "follow", signal: abort.signal });
return {
    head: () => response.then((res) => {
        reader = res.body ? res.body.getReader() : null;
        const list = [];
        res.headers.forEach((value, name) => list.push([name, value]));
        return JSON.stringify({ status: res.status, url: res.url, headers: list });
    }),
    next: async () => {
        if (!reader) return "D";
        const part = await reader.read();
        if (part.done) return "D";
        let text = "C";
        for (let i = 0; i < part.value.length; i += 8192) {
            text += String.fromCharCode.apply(null, part.value.subarray(i, i + 8192));
        }
        return text;
    },
    abort: () => abort.abort(),
};
"#;

/// The headers browsers refuse to let a page set. Sending one would be silently dropped, so it fails instead.
const FORBIDDEN_HEADERS: [&str; 19] = [
    "accept-charset",
    "accept-encoding",
    "access-control-request-headers",
    "access-control-request-method",
    "connection",
    "content-length",
    "cookie",
    "date",
    "dnt",
    "expect",
    "host",
    "keep-alive",
    "origin",
    "referer",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "via",
];

/// The headers `http()` adds by default that a browser sets itself; they are left out of the fetch.
const BROWSER_SET: [&str; 3] = ["user-agent", "accept-encoding", "content-length"];

/// Fails for the connection settings of `http()` that `fetch` cannot honour.
///
/// # Errors
///
/// Fails for `redirect = false`, a proxy, a client certificate or a connection timeout other than the default.
pub(super) fn check_client(settings: &ClientSettings) -> Result<(), String> {
    let unsupported = |what: &str, why: &str| Err(format!("http() {what} is not supported in the browser: {why}"));
    if !settings.redirect {
        return unsupported("redirect = false", "fetch hides redirect responses");
    }
    if settings.proxy_server.is_some() || settings.proxy_user.is_some() {
        return unsupported("proxyServer", "the browser chooses the proxy");
    }
    if settings.client_cert.is_some() {
        return unsupported("clientCert", "the browser chooses client certificates");
    }
    if settings.connect_timeout != 15 {
        return unsupported("connectionTimeout", "fetch has no separate connection timeout; use timeout()");
    }
    Ok(())
}

/// Fails for the request settings `fetch` cannot honour.
///
/// # Errors
///
/// Fails for NTLM, the MatchBox-only network options, HTTP/1.1, file uploads and saving, a custom user agent,
/// `cookie()`, headers browsers forbid, and the methods `fetch` refuses.
pub(super) fn check_supported(state: &Rc<RefCell<RequestState>>, output_directory: bool) -> Result<(), String> {
    let state = state.borrow();
    let unsupported = |what: &str, why: &str| Err(format!("{what} is not supported in the browser: {why}"));
    if state.auth_type.eq_ignore_ascii_case("NTLM") {
        return unsupported("withNTLMAuth()", "fetch cannot run the NTLM handshake");
    }
    if state.no_proxy {
        return unsupported("noProxy()", "the browser chooses the proxy");
    }
    if state.ipv4_only {
        return unsupported("ipv4Only()", "the browser chooses the route");
    }
    if state.cert_info || state.trust_certificate.is_some() {
        return unsupported("certInfo() and trustCertificate()", "the browser checks certificates itself");
    }
    if state.http_version.eq_ignore_ascii_case("HTTP/1.1") {
        return unsupported("HTTP/1.1", "fetch picks the protocol version");
    }
    if output_directory {
        return unsupported("outputDirectory()", "a page has no file system");
    }
    if state.user_agent != super::request::DEFAULT_USER_AGENT {
        return unsupported("userAgent()", "the browser sets the User-Agent");
    }
    if matches!(state.method.as_str(), "TRACE" | "CONNECT" | "TRACK") {
        return Err(format!("The {} method is not supported in the browser: fetch refuses it", state.method));
    }
    Ok(())
}

/// Fails for a param `fetch` cannot send: a file, a cookie, or a header the browser forbids.
///
/// # Errors
///
/// Fails with the reason.
pub(super) fn check_param(kind: &str, name: &str) -> Result<(), String> {
    match kind {
        "file" => Err("file() is not supported in the browser: a page has no file system".into()),
        "cookie" => Err("cookie() is not supported in the browser: the browser sends its own cookies".into()),
        "header" | "cgi"
            if FORBIDDEN_HEADERS.contains(&name.to_ascii_lowercase().as_str())
                || name.to_ascii_lowercase().starts_with("sec-")
                || name.to_ascii_lowercase().starts_with("proxy-") =>
        {
            Err(format!("The header [{name}] is not supported in the browser: browsers do not let a page set it"))
        }
        _ => Ok(()),
    }
}

/// What the exchange waits for.
enum Stage {
    /// The head.
    Head,
    /// The next body chunk.
    Body,
    /// Nothing: it ended.
    Done,
}

/// A fetch in progress.
pub(in super::super) struct Exchange {
    /// The JavaScript controller.
    controller: JsValue,
    /// The future of the promise being waited on.
    pending: Option<BxValue>,
    /// What it waits for.
    stage: Stage,
    /// Body bytes received, after the browser decoded them.
    received: u64,
    /// Chunks split to at most [`CHUNK_SIZE`], waiting to be handed out.
    queued: std::collections::VecDeque<Vec<u8>>,
}

impl Exchange {
    /// Starts `prepared` with `fetch`.
    ///
    /// # Errors
    ///
    /// Fails when the fetch cannot be started.
    pub(in super::super) fn start(_vm: &mut dyn BxVM, _core: &ClientCore, prepared: Prepared) -> Result<Self, String> {
        let headers = js_sys::Object::new();
        for (name, value) in &prepared.headers {
            if BROWSER_SET.contains(&name.to_ascii_lowercase().as_str()) {
                continue;
            }
            let existing = Reflect::get(&headers, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED);
            let value = match existing.as_string() {
                Some(previous) => format!("{previous}, {value}"),
                None => value.clone(),
            };
            Reflect::set(&headers, &JsValue::from_str(name), &JsValue::from_str(&value))
                .map_err(|error| format!("Invalid header [{name}]: {error:?}"))?;
        }
        let body = if prepared.body.is_empty() {
            JsValue::UNDEFINED
        } else {
            Uint8Array::from(prepared.body.as_slice()).into()
        };
        let arguments =
            Array::of4(&JsValue::from_str(&prepared.url), &JsValue::from_str(&prepared.method), &headers, &body);
        let start = Function::new_with_args("url, method, headers, body", CONTROLLER_JS);
        let controller = Reflect::apply(&start, &JsValue::NULL, &arguments)
            .map_err(|error| format!("Could not start the HTTP request: {error:?}"))?;
        Ok(Self { controller, pending: None, stage: Stage::Head, received: 0, queued: Default::default() })
    }

    /// The next event, or `None` while the promise it waits on is pending.
    pub(in super::super) fn poll(&mut self, vm: &mut dyn BxVM) -> Option<Event> {
        if let Some(chunk) = self.queued.pop_front() {
            return Some(Event::Chunk(chunk));
        }
        let method = match self.stage {
            Stage::Head => "head",
            Stage::Body => "next",
            Stage::Done => return None,
        };
        let future = match self.pending {
            Some(future) => future,
            None => {
                let promise = Reflect::get(&self.controller, &JsValue::from_str(method))
                    .ok()
                    .and_then(|function| function.dyn_into::<Function>().ok())
                    .and_then(|function| function.call0(&self.controller).ok());
                let Some(promise) = promise else { return Some(self.fail("Could not read the response".into())) };
                match vm.js_promise_to_future(promise) {
                    Ok(future) => {
                        self.pending = Some(future);
                        future
                    }
                    Err(error) => return Some(self.fail(error)),
                }
            }
        };
        match vm.future_status(future)? {
            FutureStatus::Pending => None,
            FutureStatus::Failed(error) => {
                let message = vm.to_string(error);
                Some(self.fail(message))
            }
            FutureStatus::Completed => {
                self.pending = None;
                let text = vm.to_string(vm.future_value(future).unwrap_or_else(BxValue::new_null));
                Some(self.resolved(&text))
            }
        }
    }

    /// Turns a resolved promise into its event.
    fn resolved(&mut self, text: &str) -> Event {
        match self.stage {
            Stage::Head => {
                self.stage = Stage::Body;
                match serde_json::from_str::<serde_json::Value>(text) {
                    Ok(head) => {
                        let headers = head["headers"]
                            .as_array()
                            .map(|list| {
                                list.iter()
                                    .filter_map(|pair| {
                                        Some((pair[0].as_str()?.to_string(), pair[1].as_str()?.to_string()))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        Event::Head(Head {
                            status: head["status"].as_u64().unwrap_or(0) as u16,
                            // fetch does not report the protocol version.
                            version: String::new(),
                            headers,
                            url: head["url"].as_str().unwrap_or("").to_string(),
                            certificate: None,
                        })
                    }
                    Err(error) => self.fail(format!("Could not read the response head: {error}")),
                }
            }
            Stage::Body if text.starts_with('C') => {
                let bytes: Vec<u8> = text.chars().skip(1).map(|c| c as u32 as u8).collect();
                self.received += bytes.len() as u64;
                for piece in bytes.chunks(CHUNK_SIZE) {
                    self.queued.push_back(piece.to_vec());
                }
                Event::Chunk(self.queued.pop_front().unwrap_or_default())
            }
            _ => {
                self.stage = Stage::Done;
                Event::End { received: self.received }
            }
        }
    }

    /// Ends the exchange with a failure. A failed fetch is a network error, reported as a connection failure.
    fn fail(&mut self, message: String) -> Event {
        let kind = if matches!(self.stage, Stage::Head) { FailureKind::Connect } else { FailureKind::Io };
        self.stage = Stage::Done;
        self.pending = None;
        Event::Fail(Failure { kind, message })
    }

    /// Keeps the future being waited on alive.
    pub(in super::super) fn trace(&self, tracer: &mut dyn Tracer) {
        if let Some(future) = &self.pending {
            tracer.mark(future);
        }
    }
}

impl Drop for Exchange {
    /// Aborts the fetch when the exchange is dropped before it ended.
    fn drop(&mut self) {
        if matches!(self.stage, Stage::Done) {
            return;
        }
        if let Ok(abort) = Reflect::get(&self.controller, &JsValue::from_str("abort"))
            && let Ok(abort) = abort.dyn_into::<Function>()
        {
            let _ = abort.call0(&self.controller);
        }
    }
}
