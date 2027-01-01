//! The request builder `http()` returns: MatchBox's equivalent of BoxLang's `BoxHttpRequest`.
//!
//! Every method runs as a delegated callback ([`BxNativeObject::delegated_callback`]), so the VM holds no borrow of
//! the object while it runs. That lets a callback such as `when( true, ( req ) => req.header( ... ) )` or an
//! `onChunk` closure use the same request. The state lives in [`RequestState`] behind an `Rc<RefCell>`, and no
//! method keeps it borrowed while it calls back into BoxLang. Sending lives in [`super::send`].

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use super::client::ClientCore;
use super::send::Sending;
use crate::types::{BxNativeObject, BxVM, BxValue, NativeCallback, Tracer};

/// The default `User-Agent`, as BoxLang's.
pub(super) const DEFAULT_USER_AGENT: &str = "BoxLang-HttpClient/1.0";
/// The status codes retried by default.
const DEFAULT_RETRY_ON: [u16; 5] = [408, 429, 502, 503, 504];

/// How the wait between retries grows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Backoff {
    /// The same wait every time.
    Fixed,
    /// The wait doubles every attempt.
    Exponential,
}

/// The retry settings of a request. Retry is off until [`Retry::times`] is above zero.
#[derive(Debug, Clone)]
pub(super) struct Retry {
    /// How many times to retry.
    pub(super) times: u32,
    /// Seconds between attempts.
    pub(super) delay: f64,
    /// The status codes that trigger a retry.
    pub(super) on: Vec<u16>,
    /// How the wait grows.
    pub(super) backoff: Backoff,
    /// The longest wait in seconds, also for a `Retry-After` header.
    pub(super) max_delay: f64,
    /// A function `( httpResult )` that returns true to retry.
    pub(super) when: Option<BxValue>,
    /// A function `( attempt, httpResult, waitSeconds )` called before each wait.
    pub(super) on_retry: Option<BxValue>,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            times: 0,
            delay: 1.0,
            on: DEFAULT_RETRY_ON.to_vec(),
            backoff: Backoff::Fixed,
            max_delay: 60.0,
            when: None,
            on_retry: None,
        }
    }
}

/// What `send()` returns instead of the result struct.
#[derive(Debug, Clone, Copy)]
pub(super) enum Transformer {
    /// `asJSON()`: the file content deserialized from JSON.
    Json,
    /// `asText()`: the file content.
    Text,
    /// `asXML()`: the file content parsed as XML.
    Xml,
    /// `transform( fn )`: what the function returns for the result.
    Function(BxValue),
}

/// The state of one request: what the chained methods set, and the outcome of the last send.
pub(super) struct RequestState {
    /// The pooled client the request runs on.
    pub(super) client: Arc<ClientCore>,
    /// The target URL.
    pub(super) url: String,
    /// A port that replaces the URL's.
    pub(super) port: Option<i64>,
    /// `debug()`: kept and shown by `inspect()`; BoxLang does nothing else with it either.
    pub(super) debug: bool,
    /// `HTTP/1.1` or `HTTP/2`.
    pub(super) http_version: String,
    /// The method, upper case.
    pub(super) method: String,
    /// The timeout in seconds; 0 is none.
    pub(super) timeout: i64,
    /// The most characters a streamed `fileContent` keeps.
    pub(super) stream_limit: usize,
    /// The `User-Agent` header.
    pub(super) user_agent: String,
    /// The charset of the request and of text responses without one.
    pub(super) charset: String,
    /// Whether a status of 400 or more throws.
    pub(super) throw_on_error: bool,
    /// `asBinary()`: the file content is always binary.
    pub(super) binary: bool,
    /// `asBinaryNever()`: a binary response throws.
    pub(super) binary_never: bool,
    /// The params: an array of structs with `type`, `name`, `value` and, per type, `encoded`, `file`, `mimetype`.
    pub(super) params: BxValue,
    /// Whether the body is `multipart/form-data`.
    pub(super) multipart: bool,
    /// The user for basic or NTLM authentication.
    pub(super) username: Option<String>,
    /// The password for basic or NTLM authentication.
    pub(super) password: Option<String>,
    /// `BASIC` or `NTLM`.
    pub(super) auth_type: String,
    /// The NTLM domain.
    pub(super) domain: Option<String>,
    /// The NTLM workstation.
    pub(super) workstation: Option<String>,
    /// `onRequestStart`: called with `result`, `httpClient` and `httpRequest` before the request goes out.
    pub(super) on_request_start: Option<BxValue>,
    /// `onChunk`: called for each line or Server-Sent Event of a streamed response.
    pub(super) on_chunk: Option<BxValue>,
    /// `onBinaryChunk`: called with the raw bytes of a streamed response.
    pub(super) on_binary_chunk: Option<BxValue>,
    /// `onError`: called with the exception and the result when a request fails.
    pub(super) on_error: Option<BxValue>,
    /// `onComplete`: called with the result, the response, the client and the chunk count.
    pub(super) on_complete: Option<BxValue>,
    /// The retry settings.
    pub(super) retry: Retry,
    /// What `send()` returns instead of the result.
    pub(super) transformer: Option<Transformer>,
    /// `sse( true )`: the response is read as Server-Sent Events.
    pub(super) sse: bool,
    /// The folder a response is saved in.
    pub(super) output_directory: Option<String>,
    /// The file name a response is saved under.
    pub(super) output_file: Option<String>,
    /// MatchBox only: bypass system proxies.
    pub(super) no_proxy: bool,
    /// MatchBox only: connect over IPv4 only.
    pub(super) ipv4_only: bool,
    /// MatchBox only: read the server certificate without trusting it.
    pub(super) cert_info: bool,
    /// MatchBox only: the SHA-256 of the one server certificate to accept.
    pub(super) trust_certificate: Option<[u8; 32]>,
    /// The id of the request, a UUID.
    pub(super) request_id: String,
    /// The result struct of the last send.
    pub(super) result: BxValue,
    /// Whether the last send failed.
    pub(super) error: bool,
    /// The message of the last failure.
    pub(super) error_message: Option<String>,
    /// The exception of the last failure.
    pub(super) exception: Option<BxValue>,
    /// The send in progress, while `send()` waits.
    pub(super) sending: Option<Box<Sending>>,
}

/// The request object scripts hold.
pub(super) struct HttpRequest {
    /// The shared state, also captured by the delegated methods.
    state: Rc<RefCell<RequestState>>,
}

impl std::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.state.try_borrow() {
            Ok(state) => write!(f, "BoxHttpRequest[{} {}]", state.method, state.url),
            Err(_) => write!(f, "BoxHttpRequest"),
        }
    }
}

impl HttpRequest {
    /// A new request for `url` on `client`, as a value.
    pub(super) fn value(vm: &mut dyn BxVM, client: Arc<ClientCore>, url: String) -> BxValue {
        let params = BxValue::new_ptr(vm.array_new());
        let result = BxValue::new_ptr(vm.struct_new());
        let http_version = client.settings.http_version.clone();
        let state = RequestState {
            client,
            url,
            port: None,
            debug: false,
            http_version,
            method: "GET".into(),
            timeout: 0,
            stream_limit: 1_048_576,
            user_agent: DEFAULT_USER_AGENT.into(),
            charset: "UTF-8".into(),
            throw_on_error: false,
            binary: false,
            binary_never: false,
            params,
            multipart: false,
            username: None,
            password: None,
            auth_type: "BASIC".into(),
            domain: None,
            workstation: None,
            on_request_start: None,
            on_chunk: None,
            on_binary_chunk: None,
            on_error: None,
            on_complete: None,
            retry: Retry::default(),
            transformer: None,
            sse: false,
            output_directory: None,
            output_file: None,
            no_proxy: false,
            ipv4_only: false,
            cert_info: false,
            trust_certificate: None,
            request_id: uuid::Uuid::new_v4().to_string(),
            result,
            error: false,
            error_message: None,
            exception: None,
            sending: None,
        };
        let object = HttpRequest { state: Rc::new(RefCell::new(state)) };
        BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(object))))
    }
}

/// The parameter names of each method, so named arguments reach the right place. `None` for an unknown method.
fn parameters(method: &str) -> Option<&'static [&'static str]> {
    Some(match method {
        "get" | "post" | "put" | "delete" | "patch" | "head" | "options" | "trace" | "fetch" | "http1" | "http2"
        | "asbinary" | "asbinarynever" | "astext" | "asjson" | "asxml" | "inspect" | "send" | "sendasync"
        | "gethttpresult" | "haserror" | "wassuccessful" | "getexception" | "geterrormessage" | "noproxy"
        | "ipv4only" | "certinfo" => &[],
        "url" => &["url"],
        "method" => &["method"],
        "port" => &["port"],
        "httpversion" => &["version"],
        "timeout" => &["timeout"],
        "maxstreamingcontentlength" => &["maxLength"],
        "useragent" => &["userAgent"],
        "charset" => &["charset"],
        "throwonerror" => &["throwOnError"],
        "debug" => &["debug"],
        "context" => &["context"],
        "multipart" => &["multipart"],
        "params" => &["params"],
        "body" => &["body"],
        "jsonbody" => &["jsonContent"],
        "xmlbody" => &["xmlContent"],
        "header" | "cookie" => &["name", "value"],
        "urlparam" | "formfield" => &["name", "value", "encoded"],
        "file" => &["name", "filePath", "mimeType"],
        "withbasicauth" => &["username", "password"],
        "withntlmauth" => &["username", "password", "domain", "workstation"],
        "authtype" => &["authType"],
        "outputdirectory" => &["outputDirectory"],
        "outputfile" => &["file"],
        "sse" => &["sse"],
        "transform" => &["transformer"],
        "when" => &["condition", "action"],
        "ifnull" | "ifnotnull" => &["value", "action"],
        "ifsuccessful" | "iffailed" => &["callback"],
        "onrequeststart" | "onchunk" | "onbinarychunk" | "onerror" | "oncomplete" | "withretrywhen" | "onretry" => {
            &["callback"]
        }
        "withretry" => &["options"],
        "withretrydelay" | "withretrymaxdelay" => &["seconds"],
        "withretryon" => &["codes"],
        "withretrybackoff" => &["backoff"],
        "trustcertificate" => &["sha256"],
        _ => return None,
    })
}

/// The argument at `index`, or null.
fn arg(args: &[BxValue], index: usize) -> BxValue {
    args.get(index).copied().unwrap_or_else(BxValue::new_null)
}

/// The argument at `index` as text, `None` when it is missing or null.
fn text_arg(vm: &dyn BxVM, args: &[BxValue], index: usize) -> Option<String> {
    let value = arg(args, index);
    (!value.is_null()).then(|| vm.to_string(value))
}

/// The argument at `index` cast to a boolean as BoxLang casts it.
///
/// # Errors
///
/// Fails when the value is missing or does not cast.
fn bool_arg(vm: &mut dyn BxVM, args: &[BxValue], index: usize, method: &str) -> Result<bool, String> {
    let value = arg(args, index);
    if value.is_null() {
        return Err(format!("{method}() requires a boolean argument"));
    }
    Ok(vm.cast_value_to_type(value, "boolean")?.as_bool())
}

/// The argument at `index` cast to a number as BoxLang casts it.
///
/// # Errors
///
/// Fails when the value is missing or does not cast.
fn number_arg(vm: &mut dyn BxVM, args: &[BxValue], index: usize, method: &str) -> Result<f64, String> {
    let value = arg(args, index);
    if value.is_null() {
        return Err(format!("{method}() requires a numeric argument"));
    }
    let number = vm.cast_value_to_type(value, "numeric")?;
    Ok(if number.is_int() { number.as_int() as f64 } else { number.as_number() })
}

/// The argument at `index` when it is a function, `None` when it is null.
///
/// # Errors
///
/// Fails with `message` when it is something else.
fn function_arg(vm: &dyn BxVM, args: &[BxValue], index: usize, message: &str) -> Result<Option<BxValue>, String> {
    let value = arg(args, index);
    if value.is_null() {
        return Ok(None);
    }
    if vm.function_info(value).is_none() {
        return Err(message.to_string());
    }
    Ok(Some(value))
}

/// Calls `function` with `args` in the calling code's context.
///
/// # Errors
///
/// Fails with what the function threw.
pub(super) fn call(vm: &mut dyn BxVM, function: BxValue, args: Vec<BxValue>) -> Result<BxValue, String> {
    let chunk = vm.current_chunk().unwrap_or_default();
    vm.call_function_by_value(&function, args, chunk)
}

/// Adds a struct param to the request's params array.
fn add_param(vm: &mut dyn BxVM, state: &Rc<RefCell<RequestState>>, fields: &[(&str, BxValue)]) {
    let param = vm.struct_new();
    for (key, value) in fields {
        vm.struct_set(param, key, *value);
    }
    let params = state.borrow().params;
    if let Some(id) = params.as_gc_id() {
        vm.array_push(id, BxValue::new_ptr(param));
    }
}

/// A string value.
pub(super) fn string(vm: &mut dyn BxVM, text: &str) -> BxValue {
    BxValue::new_ptr(vm.string_new(text.to_string()))
}

/// A string value, or null for `None`.
fn string_or_null(vm: &mut dyn BxVM, text: Option<&str>) -> BxValue {
    text.map_or_else(BxValue::new_null, |text| string(vm, text))
}

/// Reads a retry number: zero or more, finite.
///
/// # Errors
///
/// Fails with BoxLang's message when it is not a number or is negative.
fn retry_number(vm: &mut dyn BxVM, name: &str, value: BxValue) -> Result<f64, String> {
    let shown = vm.to_string(value);
    let number = if value.is_null() { None } else { vm.cast_value_to_type(value, "numeric").ok() };
    let Some(number) = number.map(|n| if n.is_int() { n.as_int() as f64 } else { n.as_number() }) else {
        return Err(format!("The retry {name} [{shown}] must be a number"));
    };
    if !number.is_finite() || number < 0.0 {
        return Err(format!("The retry {name} [{shown}] must be zero or greater"));
    }
    Ok(number)
}

/// Reads one retry status code: a whole number from 100 to 599.
///
/// # Errors
///
/// Fails with BoxLang's message otherwise.
fn retry_status(vm: &mut dyn BxVM, value: BxValue) -> Result<u16, String> {
    let shown = vm.to_string(value);
    let number = vm
        .cast_value_to_type(value, "numeric")
        .ok()
        .map(|n| if n.is_int() { n.as_int() as f64 } else { n.as_number() });
    match number {
        Some(number) if number.fract() == 0.0 && (100.0..=599.0).contains(&number) => Ok(number as u16),
        _ => Err(format!("The retry on status code [{shown}] must be a number from 100 to 599")),
    }
}

/// Applies one retry setting by its `withRetry()` struct key.
///
/// # Errors
///
/// Fails for an invalid value or an unknown key.
fn set_retry(vm: &mut dyn BxVM, state: &Rc<RefCell<RequestState>>, key: &str, value: BxValue) -> Result<(), String> {
    match key.to_ascii_lowercase().as_str() {
        "times" => {
            let times = retry_number(vm, "times", value)?;
            if times.fract() != 0.0 {
                let shown = vm.to_string(value);
                return Err(format!("The retry times [{shown}] must be a whole number"));
            }
            state.borrow_mut().retry.times = times as u32;
        }
        "delay" => state.borrow_mut().retry.delay = retry_number(vm, "delay", value)?,
        "maxdelay" => state.borrow_mut().retry.max_delay = retry_number(vm, "maxDelay", value)?,
        "on" => {
            if value.is_null() {
                return Err("The retry on value cannot be null".into());
            }
            let mut codes = Vec::new();
            let items: Vec<BxValue> = if vm.is_array_value(value) {
                let id = value.as_gc_id().unwrap_or_default();
                (0..vm.array_len(id)).map(|index| vm.array_get(id, index)).collect()
            } else if value.is_number() || value.is_int() {
                vec![value]
            } else {
                vm.to_string(value)
                    .split(',')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(|part| string(vm, part))
                    .collect()
            };
            for item in items {
                let code = retry_status(vm, item)?;
                if !codes.contains(&code) {
                    codes.push(code);
                }
            }
            state.borrow_mut().retry.on = codes;
        }
        "backoff" => {
            let text = if value.is_null() { String::new() } else { vm.to_string(value).trim().to_ascii_lowercase() };
            let backoff = match text.as_str() {
                "fixed" => Backoff::Fixed,
                "exponential" => Backoff::Exponential,
                _ => {
                    let shown = vm.to_string(value);
                    return Err(format!("The retry backoff [{shown}] must be one of: fixed, exponential"));
                }
            };
            state.borrow_mut().retry.backoff = backoff;
        }
        "when" => {
            state.borrow_mut().retry.when = function_arg(vm, &[value], 0, "The retry when value must be a function")?
        }
        "onretry" => {
            state.borrow_mut().retry.on_retry =
                function_arg(vm, &[value], 0, "The retry onRetry value must be a function")?
        }
        _ => {
            return Err(format!(
                "Unknown withRetry() option [{key}]. Valid options are: times, delay, on, backoff, maxDelay, when, onRetry"
            ));
        }
    }
    Ok(())
}

/// A certificate fingerprint: 64 hex digits, with or without colons or spaces, in either case. `None` for empty.
///
/// # Errors
///
/// Fails when the text is not 64 hex digits.
fn fingerprint(text: &str) -> Result<Option<[u8; 32]>, String> {
    let digits: String = text.chars().filter(|c| *c != ':' && !c.is_whitespace()).collect();
    if digits.is_empty() {
        return Ok(None);
    }
    let invalid = || "trustCertificate() takes a SHA-256 fingerprint of 64 hex digits".to_string();
    if digits.len() != 64 || !digits.is_ascii() {
        return Err(invalid());
    }
    let mut out = [0u8; 32];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digits[index * 2..index * 2 + 2], 16).map_err(|_| invalid())?;
    }
    Ok(Some(out))
}

/// Runs the request method `method` (lowercase) on `state`. `this` is the request value setters return.
///
/// # Errors
///
/// Fails with BoxLang's message for an invalid argument, and with the failure of `send()`.
fn dispatch(
    vm: &mut dyn BxVM,
    state: &Rc<RefCell<RequestState>>,
    this: BxValue,
    method: &str,
    args: &[BxValue],
) -> Result<BxValue, String> {
    let set_method = |name: &str| {
        state.borrow_mut().method = name.to_string();
        Ok(this)
    };
    match method {
        "get" | "fetch" => set_method("GET"),
        "post" => set_method("POST"),
        "put" => set_method("PUT"),
        "delete" => set_method("DELETE"),
        "patch" => set_method("PATCH"),
        "head" => set_method("HEAD"),
        "options" => set_method("OPTIONS"),
        "trace" => set_method("TRACE"),
        "method" => {
            let name = text_arg(vm, args, 0).ok_or("method() requires a method name")?;
            set_method(&name.to_uppercase())
        }
        "url" => {
            state.borrow_mut().url = text_arg(vm, args, 0).ok_or("url() requires a URL")?;
            Ok(this)
        }
        "port" => {
            let port = if arg(args, 0).is_null() { None } else { Some(number_arg(vm, args, 0, "port")? as i64) };
            state.borrow_mut().port = port;
            Ok(this)
        }
        "http1" => {
            state.borrow_mut().http_version = "HTTP/1.1".into();
            Ok(this)
        }
        "http2" => {
            state.borrow_mut().http_version = "HTTP/2".into();
            Ok(this)
        }
        "httpversion" => {
            state.borrow_mut().http_version = text_arg(vm, args, 0).unwrap_or_else(|| "HTTP/2".into());
            Ok(this)
        }
        "timeout" => {
            let timeout = if arg(args, 0).is_null() { 0 } else { number_arg(vm, args, 0, "timeout")? as i64 };
            state.borrow_mut().timeout = timeout;
            Ok(this)
        }
        "maxstreamingcontentlength" => {
            let limit = number_arg(vm, args, 0, "maxStreamingContentLength")? as i64;
            if limit <= 0 {
                return Err("Maximum streaming content length must be greater than zero".into());
            }
            state.borrow_mut().stream_limit = limit as usize;
            Ok(this)
        }
        "useragent" => {
            state.borrow_mut().user_agent = text_arg(vm, args, 0).unwrap_or_default();
            Ok(this)
        }
        "charset" => {
            let charset = text_arg(vm, args, 0).unwrap_or_default();
            if !charset.is_empty() && encoding_rs::Encoding::for_label(charset.as_bytes()).is_none() {
                return Err(format!("Invalid or unsupported charset: {charset}"));
            }
            state.borrow_mut().charset = charset;
            Ok(this)
        }
        "throwonerror" => {
            state.borrow_mut().throw_on_error = bool_arg(vm, args, 0, "throwOnError")?;
            Ok(this)
        }
        "debug" => {
            state.borrow_mut().debug = bool_arg(vm, args, 0, "debug")?;
            Ok(this)
        }
        "context" => {
            Err("context() is not supported: MatchBox runs every request callback in the calling code's context".into())
        }
        "multipart" => {
            state.borrow_mut().multipart = bool_arg(vm, args, 0, "multipart")?;
            Ok(this)
        }
        "params" => {
            let params = arg(args, 0);
            if !vm.is_array_value(params) {
                return Err("params() requires an array of param structs".into());
            }
            state.borrow_mut().params = params;
            Ok(this)
        }
        "asbinary" => {
            state.borrow_mut().binary = true;
            Ok(this)
        }
        "asbinarynever" => {
            state.borrow_mut().binary_never = true;
            Ok(this)
        }
        "body" => {
            let kind = string(vm, "body");
            add_param(vm, state, &[("type", kind), ("value", arg(args, 0))]);
            Ok(this)
        }
        "jsonbody" | "xmlbody" => {
            let content_type = if method == "jsonbody" {
                "application/json; charset=utf-8".to_string()
            } else {
                format!("application/xml; charset={}", state.borrow().charset)
            };
            let (kind, name, value) = (string(vm, "header"), string(vm, "Content-Type"), string(vm, &content_type));
            add_param(vm, state, &[("type", kind), ("name", name), ("value", value)]);
            let body = text_arg(vm, args, 0).map_or_else(BxValue::new_null, |text| string(vm, &text));
            let kind = string(vm, "body");
            add_param(vm, state, &[("type", kind), ("value", body)]);
            Ok(this)
        }
        "header" | "cookie" => {
            let kind = string(vm, method);
            let name = text_arg(vm, args, 0).ok_or_else(|| format!("{method}() requires a name"))?;
            let name = string(vm, &name);
            let value = text_arg(vm, args, 1);
            let value = string_or_null(vm, value.as_deref());
            add_param(vm, state, &[("type", kind), ("name", name), ("value", value)]);
            Ok(this)
        }
        "urlparam" | "formfield" => {
            let kind = string(vm, if method == "urlparam" { "url" } else { "formfield" });
            let name = text_arg(vm, args, 0).ok_or_else(|| format!("{method}() requires a name"))?;
            let name = string(vm, &name);
            let value = text_arg(vm, args, 1);
            let value = string_or_null(vm, value.as_deref());
            let mut fields = vec![("type", kind), ("name", name), ("value", value)];
            if method == "urlparam" || !arg(args, 2).is_null() {
                let encoded = if arg(args, 2).is_null() { true } else { bool_arg(vm, args, 2, method)? };
                fields.push(("encoded", BxValue::new_bool(encoded)));
            }
            add_param(vm, state, &fields);
            Ok(this)
        }
        "file" => {
            let kind = string(vm, "file");
            let name = text_arg(vm, args, 0).ok_or("file() requires a field name")?;
            let name = string(vm, &name);
            let path = text_arg(vm, args, 1).ok_or("file() requires a file path")?;
            let path = string(vm, &path);
            let mime = text_arg(vm, args, 2);
            let mime = string_or_null(vm, mime.as_deref());
            add_param(vm, state, &[("type", kind), ("name", name), ("file", path), ("mimetype", mime)]);
            state.borrow_mut().multipart = true;
            Ok(this)
        }
        "withbasicauth" => {
            let (username, password) = (text_arg(vm, args, 0), text_arg(vm, args, 1));
            let mut state = state.borrow_mut();
            state.username = username;
            state.password = password;
            state.auth_type = "BASIC".into();
            Ok(this)
        }
        "withntlmauth" => {
            let values: Vec<Option<String>> = (0..4).map(|index| text_arg(vm, args, index)).collect();
            let mut state = state.borrow_mut();
            state.username = values[0].clone();
            state.password = values[1].clone();
            state.domain = values[2].clone();
            state.workstation = values[3].clone();
            state.auth_type = "NTLM".into();
            // NTLM does not work over HTTP/2.
            state.http_version = "HTTP/1.1".into();
            Ok(this)
        }
        "authtype" => {
            state.borrow_mut().auth_type = text_arg(vm, args, 0).unwrap_or_default().to_uppercase();
            Ok(this)
        }
        "onrequeststart" | "onchunk" | "onbinarychunk" | "onerror" | "oncomplete" => {
            let callback = function_arg(vm, args, 0, &format!("{method}() requires a function"))?;
            let mut state = state.borrow_mut();
            let slot = match method {
                "onrequeststart" => &mut state.on_request_start,
                "onchunk" => &mut state.on_chunk,
                "onbinarychunk" => &mut state.on_binary_chunk,
                "onerror" => &mut state.on_error,
                _ => &mut state.on_complete,
            };
            *slot = callback;
            Ok(this)
        }
        "withretry" => {
            let options = arg(args, 0);
            if options.is_null() {
                return Err("withRetry() requires a number of retries or a struct of options".into());
            }
            if vm.is_struct_value(options) {
                let id = options.as_gc_id().unwrap_or_default();
                for key in vm.struct_key_array(id) {
                    let value = vm.struct_get(id, &key);
                    set_retry(vm, state, &key, value)?;
                }
            } else {
                set_retry(vm, state, "times", options)?;
            }
            Ok(this)
        }
        "withretrydelay" => set_retry(vm, state, "delay", arg(args, 0)).map(|_| this),
        "withretrymaxdelay" => set_retry(vm, state, "maxDelay", arg(args, 0)).map(|_| this),
        "withretryon" => set_retry(vm, state, "on", arg(args, 0)).map(|_| this),
        "withretrybackoff" => set_retry(vm, state, "backoff", arg(args, 0)).map(|_| this),
        "withretrywhen" => set_retry(vm, state, "when", arg(args, 0)).map(|_| this),
        "onretry" => set_retry(vm, state, "onRetry", arg(args, 0)).map(|_| this),
        "transform" => {
            let function =
                function_arg(vm, args, 0, "Transformer must be a Function")?.ok_or("Transformer must be a Function")?;
            state.borrow_mut().transformer = Some(Transformer::Function(function));
            Ok(this)
        }
        "asjson" | "astext" | "asxml" => {
            let transformer = match method {
                "asjson" => Transformer::Json,
                "astext" => Transformer::Text,
                _ => Transformer::Xml,
            };
            state.borrow_mut().transformer = Some(transformer);
            Ok(this)
        }
        "outputdirectory" => {
            state.borrow_mut().output_directory = text_arg(vm, args, 0);
            Ok(this)
        }
        "outputfile" => {
            state.borrow_mut().output_file = text_arg(vm, args, 0);
            Ok(this)
        }
        "sse" => {
            state.borrow_mut().sse = bool_arg(vm, args, 0, "sse")?;
            Ok(this)
        }
        "when" => {
            if bool_arg(vm, args, 0, "when")? {
                let action = function_arg(vm, args, 1, "when() requires an action function")?
                    .ok_or("when() requires an action function")?;
                call(vm, action, vec![this])?;
            }
            Ok(this)
        }
        "ifnull" | "ifnotnull" => {
            let action = function_arg(vm, args, 1, &format!("{method}() requires an action function"))?
                .ok_or_else(|| format!("{method}() requires an action function"))?;
            if arg(args, 0).is_null() == (method == "ifnull") {
                call(vm, action, vec![this])?;
            }
            Ok(this)
        }
        "ifsuccessful" | "iffailed" => {
            let callback = function_arg(vm, args, 0, &format!("{method}() requires a function"))?
                .ok_or_else(|| format!("{method}() requires a function"))?;
            let (error, exception, result) = {
                let state = state.borrow();
                (state.error, state.exception, state.result)
            };
            if method == "ifsuccessful" && !error {
                call(vm, callback, vec![result])?;
            } else if method == "iffailed" && error {
                call(vm, callback, vec![exception.unwrap_or_else(BxValue::new_null), result])?;
            }
            Ok(this)
        }
        "noproxy" => {
            state.borrow_mut().no_proxy = true;
            Ok(this)
        }
        "ipv4only" => {
            state.borrow_mut().ipv4_only = true;
            Ok(this)
        }
        "certinfo" => {
            state.borrow_mut().cert_info = true;
            Ok(this)
        }
        "trustcertificate" => {
            let text = text_arg(vm, args, 0).unwrap_or_default();
            state.borrow_mut().trust_certificate = fingerprint(&text)?;
            Ok(this)
        }
        "inspect" => Ok(inspect(vm, state)),
        "gethttpresult" => Ok(state.borrow().result),
        "haserror" => Ok(BxValue::new_bool(state.borrow().error)),
        "wassuccessful" => Ok(BxValue::new_bool(!state.borrow().error)),
        "getexception" => Ok(state.borrow().exception.unwrap_or_else(BxValue::new_null)),
        "geterrormessage" => {
            let message = state.borrow().error_message.clone();
            Ok(string_or_null(vm, message.as_deref()))
        }
        "send" => super::send::send(vm, state),
        "sendasync" => {
            let helper = vm.get_global_value("__bxHttpSendAsync").ok_or("sendAsync() needs the standard library")?;
            call(vm, helper, vec![this])
        }
        _ => Err(format!("BoxHttpRequest has no method [{method}]")),
    }
}

/// The struct `inspect()` returns: the state of the request before it is sent, with BoxLang's keys.
fn inspect(vm: &mut dyn BxVM, state: &Rc<RefCell<RequestState>>) -> BxValue {
    let state = state.borrow();
    let out = vm.struct_new();
    let texts: [(&str, Option<&str>); 9] = [
        ("authType", Some(&state.auth_type)),
        ("charset", Some(&state.charset)),
        ("errorMessage", state.error_message.as_deref()),
        ("httpVersion", Some(&state.http_version)),
        ("method", Some(&state.method)),
        ("outputDirectory", state.output_directory.as_deref()),
        ("outputFile", state.output_file.as_deref()),
        ("requestID", Some(&state.request_id)),
        ("userAgent", Some(&state.user_agent)),
    ];
    for (key, value) in texts {
        let value = string_or_null(vm, value);
        vm.struct_set(out, key, value);
    }
    let url = string(vm, &state.url);
    vm.struct_set(out, "URL", url);
    for (key, value) in [
        ("error", state.error),
        ("isBinaryNever", state.binary_never),
        ("isBinaryRequest", state.binary),
        ("multipart", state.multipart),
        ("sse", state.sse),
        ("throwOnError", state.throw_on_error),
    ] {
        vm.struct_set(out, key, BxValue::new_bool(value));
    }
    vm.struct_set(out, "params", state.params);
    let port = state.port.map_or_else(BxValue::new_null, |port| BxValue::new_number(port as f64));
    vm.struct_set(out, "port", port);
    vm.struct_set(out, "timeout", BxValue::new_number(state.timeout as f64));
    let username = string_or_null(vm, state.username.as_ref().map(|_| "****"));
    vm.struct_set(out, "username", username);
    BxValue::new_ptr(out)
}

impl BxNativeObject for HttpRequest {
    /// Returns null: a request exposes its data through methods.
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    /// Ignores the assignment: a request is changed through its methods.
    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    /// Text for string conversion.
    fn display_string(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    /// Keeps the params, callbacks, result and the send in progress alive while the request is.
    fn trace(&self, tracer: &mut dyn Tracer) {
        let Ok(state) = self.state.try_borrow() else { return };
        tracer.mark(&state.params);
        tracer.mark(&state.result);
        let callbacks = [
            state.on_request_start,
            state.on_chunk,
            state.on_binary_chunk,
            state.on_error,
            state.on_complete,
            state.retry.when,
            state.retry.on_retry,
            state.exception,
        ];
        for value in callbacks.into_iter().flatten() {
            tracer.mark(&value);
        }
        if let Some(Transformer::Function(function)) = state.transformer {
            tracer.mark(&function);
        }
        if let Some(sending) = &state.sending {
            sending.trace(tracer);
        }
    }

    /// Methods run as delegated callbacks; this is reached only for a name that is not a method.
    ///
    /// # Errors
    ///
    /// Always fails: the method does not exist.
    fn call_method(
        &mut self,
        _vm: &mut dyn BxVM,
        _id: usize,
        name: &str,
        _args: &[BxValue],
    ) -> Result<BxValue, String> {
        Err(format!("BoxHttpRequest has no method [{name}]"))
    }

    /// The method `name` as a callback that runs without a borrow of this object.
    fn delegated_callback(&self, name: &str) -> Option<NativeCallback> {
        let method = name.to_ascii_lowercase();
        let parameters = parameters(&method)?;
        let state = Rc::clone(&self.state);
        Some(NativeCallback {
            parameters: parameters.iter().map(|name| (*name).to_string()).collect(),
            callback: Rc::new(move |vm, args| {
                let this = args.first().copied().unwrap_or_else(BxValue::new_null);
                dispatch(vm, &state, this, &method, args.get(1..).unwrap_or(&[]))
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fingerprints accept colons and either case, and reject anything but 64 hex digits.
    #[test]
    fn fingerprints() {
        let hex = "AB".repeat(32);
        assert_eq!(fingerprint(&hex).unwrap(), Some([0xAB; 32]));
        let colons = vec!["ab"; 32].join(":");
        assert_eq!(fingerprint(&colons).unwrap(), Some([0xAB; 32]));
        assert_eq!(fingerprint("").unwrap(), None);
        assert!(fingerprint("abc").is_err());
        assert!(fingerprint(&"zz".repeat(32)).is_err());
    }

    /// Every method has its parameter list and an unknown one has none.
    #[test]
    fn methods_are_known() {
        for method in ["get", "header", "withretry", "onbinarychunk", "send", "sendasync", "trustcertificate"] {
            assert!(parameters(method).is_some(), "{method}");
        }
        assert!(parameters("bogus").is_none());
    }
}
