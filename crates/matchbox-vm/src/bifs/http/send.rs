//! `send()`: running a request the way BoxLang's `BoxHttpRequest.send()` does.
//!
//! A send is a state machine kept in [`Sending`]. Each call to `send()` advances it as far as the events that have
//! arrived allow, running the BoxLang callbacks on the VM thread, and returns [`WOULD_BLOCK`] while it waits. The
//! VM then lets other fibers run and repeats the call, so a waiting request blocks only its own fiber.
//!
//! One attempt follows BoxLang's `invoke()`: prepare the request ([`prepare`]), announce `onHTTPRequest`, call
//! `onRequestStart`, then read the response buffered or streamed (lines, Server-Sent Events or binary chunks).
//! Failures fill the result the way BoxLang does (408 for a timeout, 502 for a connection failure, 500 for the
//! rest) and call `onError`. Retries, `throwOnError` and the transformer wrap the attempts.

use std::cell::RefCell;
use std::rc::Rc;

use web_time::{Duration, Instant};

use super::client::HttpClientObject;
use super::exchange::{Event, Exchange, Failure, FailureKind, Head, Ntlm, Prepared, Transport};
use super::request::{Backoff, RequestState, Transformer, call, string};
use super::result::{self, get, set, set_text};
use super::sse::{EventParser, LineSplitter};
use super::views::{RawResponse, SentRequest};
use super::wire::{self, HeaderGroups};
use crate::types::{BxVM, BxValue, Tracer, WOULD_BLOCK};

/// The headers Java's HTTP client refuses, which BoxLang drops from the params.
const RESTRICTED_HEADERS: [&str; 5] = ["connection", "content-length", "expect", "host", "upgrade"];

/// The line separator BoxLang appends to streamed lines: the platform's.
const LINE_SEPARATOR: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// Where a send stands.
enum Phase {
    /// The next attempt has not started.
    Start,
    /// An attempt is running.
    Running,
    /// Waiting before the next attempt.
    Waiting(Instant),
}

/// A send in progress.
pub(super) struct Sending {
    /// The fiber that started it; another fiber cannot send the same request meanwhile.
    fiber: Option<usize>,
    /// Where it stands.
    phase: Phase,
    /// The running attempt.
    attempt: Option<Attempt>,
    /// How many retries happened.
    retry_count: u32,
    /// Whether `onError` and `onComplete` wait for the final attempt.
    defer: bool,
    /// The held back `onError` and `onComplete` calls of the current attempt.
    deferred: Vec<(BxValue, Vec<BxValue>)>,
    /// Whether a chunk callback fired, which rules out a retry.
    chunk_delivered: bool,
}

impl Sending {
    /// Keeps the values the send holds alive.
    pub(super) fn trace(&self, tracer: &mut dyn Tracer) {
        for (function, args) in &self.deferred {
            tracer.mark(function);
            for value in args {
                tracer.mark(value);
            }
        }
        if let Some(attempt) = &self.attempt {
            for value in [attempt.client, attempt.request_view, attempt.response_view] {
                tracer.mark(&value);
            }
            if let Some(exchange) = &attempt.exchange {
                exchange.trace(tracer);
            }
        }
    }
}

/// The settings of a request that an attempt reads, copied when it starts.
#[derive(Clone)]
struct Options {
    /// The timeout in seconds; 0 is none.
    timeout: i64,
    /// The request charset.
    charset: String,
    /// `asBinary()`.
    binary: bool,
    /// `asBinaryNever()`.
    binary_never: bool,
    /// `sse( true )`.
    sse: bool,
    /// The most characters a streamed `fileContent` keeps.
    stream_limit: usize,
    /// `onChunk`.
    on_chunk: Option<BxValue>,
    /// `onBinaryChunk`.
    on_binary_chunk: Option<BxValue>,
    /// `onError`.
    on_error: Option<BxValue>,
    /// `onComplete`.
    on_complete: Option<BxValue>,
    /// `outputDirectory`.
    output_directory: Option<String>,
    /// `outputFile`.
    output_file: Option<String>,
}

impl Options {
    /// Copies the settings of `state`.
    fn of(state: &RequestState) -> Self {
        Self {
            timeout: state.timeout,
            charset: state.charset.clone(),
            binary: state.binary,
            binary_never: state.binary_never,
            sse: state.sse,
            stream_limit: state.stream_limit,
            on_chunk: state.on_chunk,
            on_binary_chunk: state.on_binary_chunk,
            on_error: state.on_error,
            on_complete: state.on_complete,
            output_directory: state.output_directory.clone(),
            output_file: state.output_file.clone(),
        }
    }

    /// Whether the response is streamed to a chunk callback.
    fn streaming(&self) -> bool {
        self.on_chunk.is_some() || self.on_binary_chunk.is_some()
    }
}

/// Text decoded from a stream and split into lines, with a bounded copy kept for `fileContent`.
struct TextStream {
    /// Decodes the charset across chunk boundaries.
    decoder: encoding_rs::Decoder,
    /// Splits the text into lines.
    splitter: LineSplitter,
    /// The kept text.
    content: String,
    /// The length of [`TextStream::content`] in UTF-16 units, as Java counts.
    content_units: usize,
    /// Whether text was dropped because of the limit.
    truncated: bool,
}

impl TextStream {
    /// A stream for `charset`, `None` when the charset is unknown.
    fn new(charset: &str) -> Option<Self> {
        let encoding = encoding_rs::Encoding::for_label(charset.as_bytes())?;
        Some(Self {
            decoder: encoding.new_decoder_without_bom_handling(),
            splitter: LineSplitter::default(),
            content: String::new(),
            content_units: 0,
            truncated: false,
        })
    }

    /// Decodes `bytes` (the last ones when `last`) and returns the lines they completed.
    fn lines(&mut self, bytes: &[u8], last: bool) -> Vec<String> {
        let mut text = String::with_capacity(bytes.len() + 8);
        let needed = self.decoder.max_utf8_buffer_length(bytes.len()).unwrap_or(bytes.len() * 3 + 8);
        text.reserve(needed);
        let _ = self.decoder.decode_to_string(bytes, &mut text, last);
        let mut lines = self.splitter.push(&text);
        if last {
            lines.extend(self.splitter.finish());
        }
        lines
    }

    /// Keeps as much of `text` as the limit allows, as BoxLang's `appendTruncated`.
    fn keep(&mut self, text: &str, limit: usize) {
        let remaining = limit.saturating_sub(self.content_units);
        if remaining == 0 {
            self.truncated |= !text.is_empty();
            return;
        }
        let units = text.encode_utf16().count();
        if units <= remaining {
            self.content.push_str(text);
            self.content_units += units;
            return;
        }
        let mut taken = 0;
        for c in text.chars() {
            let width = c.len_utf16();
            if taken + width > remaining {
                break;
            }
            self.content.push(c);
            taken += width;
        }
        self.content_units += taken;
        self.truncated = true;
    }
}

/// How the body of the running attempt is read.
enum Mode {
    /// No head yet.
    Waiting,
    /// Buffered: the whole body is kept.
    Buffered(Vec<u8>),
    /// Streamed as lines to `onChunk`.
    Lines {
        /// The text stream.
        text: TextStream,
        /// Lines delivered.
        chunks: u64,
        /// Characters delivered, with separators, in UTF-16 units.
        total: u64,
    },
    /// Streamed as Server-Sent Events to `onChunk`.
    Events {
        /// The text stream.
        text: TextStream,
        /// The event parser.
        parser: EventParser,
        /// Events delivered.
        events: u64,
        /// The id of the last event that had one.
        last_id: Option<String>,
    },
    /// Streamed as bytes to `onBinaryChunk`.
    Binary {
        /// Chunks delivered.
        chunks: u64,
        /// Bytes delivered.
        total: u64,
    },
    /// A binary or event stream that answered with a non 2xx status: its body is read up to the limit.
    StreamError(Vec<u8>),
}

/// One attempt of a send.
struct Attempt {
    /// When it started.
    started: Instant,
    /// The exchange, until the body ended or the attempt stopped reading.
    exchange: Option<Exchange>,
    /// The `httpClient` value.
    client: BxValue,
    /// The `httpRequest` view.
    request_view: BxValue,
    /// The `response` view, once the head arrived.
    response_view: BxValue,
    /// The request as it went out.
    sent: SentRequest,
    /// Request body bytes.
    bytes_sent: u64,
    /// Raw response bytes received.
    received: u64,
    /// When waiting for the head times out.
    head_deadline: Option<Instant>,
    /// When a stalled binary or event stream times out.
    idle_deadline: Option<Instant>,
    /// The head, once it arrived.
    head: Option<Head>,
    /// Its headers, grouped.
    groups: HeaderGroups,
    /// The charset text is decoded with.
    charset: String,
    /// How the body is read.
    mode: Mode,
    /// Whether a callback stopped the stream or failed.
    stopped: bool,
    /// Whether a binary chunk callback failed.
    callback_failed: bool,
    /// The settings copied at the start.
    options: Options,
}

impl Attempt {
    /// Milliseconds since the attempt started.
    fn millis(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
}

/// What reading events left the attempt at.
enum Progress {
    /// It waits for more events.
    Pending,
    /// It ended, in success or failure.
    Finished,
}

/// Runs `send()` on `state`: returns the result (or the transformed result), [`WOULD_BLOCK`] while it waits, or
/// the failure BoxLang throws.
///
/// # Errors
///
/// Fails with [`WOULD_BLOCK`] while waiting, with BoxLang's exceptions for an invalid request, a binary response
/// with `asBinaryNever()` or a status of 400 or more with `throwOnError( true )`, and with what a callback threw.
pub(super) fn send(vm: &mut dyn BxVM, state: &Rc<RefCell<RequestState>>) -> Result<BxValue, String> {
    let fiber = vm.current_fiber_handle();
    let taken = state.borrow_mut().sending.take();
    let mut sending = match taken {
        Some(sending) if sending.fiber != fiber => {
            state.borrow_mut().sending = Some(sending);
            return Err("This HTTP request is already being sent by another thread".into());
        }
        Some(sending) => sending,
        None => {
            let defer = state.borrow().retry.times > 0;
            Box::new(Sending {
                fiber,
                phase: Phase::Start,
                attempt: None,
                retry_count: 0,
                defer,
                deferred: Vec::new(),
                chunk_delivered: false,
            })
        }
    };
    match drive(vm, state, &mut sending) {
        Ok(None) => {
            state.borrow_mut().sending = Some(sending);
            Err(WOULD_BLOCK.to_string())
        }
        Ok(Some(value)) => Ok(value),
        Err(error) => Err(error),
    }
}

/// Advances the send as far as it can. `None` means it waits.
///
/// # Errors
///
/// As [`send`], without [`WOULD_BLOCK`].
fn drive(
    vm: &mut dyn BxVM,
    state: &Rc<RefCell<RequestState>>,
    sending: &mut Sending,
) -> Result<Option<BxValue>, String> {
    loop {
        match sending.phase {
            Phase::Waiting(until) => {
                if Instant::now() < until {
                    return Ok(None);
                }
                reset_attempt_state(vm, state);
                sending.phase = Phase::Start;
            }
            Phase::Start => {
                sending.deferred.clear();
                if !sending.defer {
                    let result = state.borrow().result;
                    set(vm, result, "retryCount", BxValue::new_int(0));
                }
                if let Err(error) = start_attempt(vm, state, sending) {
                    finish_attempt(vm, state, sending)?;
                    return Err(error);
                }
                sending.phase = Phase::Running;
            }
            Phase::Running => {
                match advance(vm, state, sending) {
                    Ok(Progress::Pending) => return Ok(None),
                    Ok(Progress::Finished) => finish_attempt(vm, state, sending)?,
                    Err(error) => {
                        finish_attempt(vm, state, sending)?;
                        return Err(error);
                    }
                }
                if sending.defer {
                    let times = state.borrow().retry.times;
                    if sending.retry_count < times && should_retry(vm, state, sending)? {
                        let wait = next_wait(vm, state, sending.retry_count + 1);
                        if wait >= 0.0 {
                            sending.retry_count += 1;
                            let (on_retry, result) = {
                                let state = state.borrow();
                                (state.retry.on_retry, state.result)
                            };
                            if let Some(on_retry) = on_retry {
                                call(
                                    vm,
                                    on_retry,
                                    vec![
                                        BxValue::new_int(sending.retry_count as i32),
                                        result,
                                        BxValue::new_number(wait),
                                    ],
                                )?;
                            }
                            sending.phase = Phase::Waiting(Instant::now() + Duration::from_secs_f64(wait));
                            continue;
                        }
                    }
                    let result = state.borrow().result;
                    set(vm, result, "retryCount", BxValue::new_int(sending.retry_count as i32));
                    for (function, args) in std::mem::take(&mut sending.deferred) {
                        call(vm, function, args)?;
                    }
                }
                return complete(vm, state).map(Some);
            }
        }
    }
}

/// After the final attempt: throws for a status of 400 or more when `throwOnError` is set, then applies the
/// transformer.
///
/// # Errors
///
/// Fails with BoxLang's `HTTP request failed with status code [N]` exception, or what the transformer threw.
fn complete(vm: &mut dyn BxVM, state: &Rc<RefCell<RequestState>>) -> Result<BxValue, String> {
    let (result, throw_on_error, transformer, cause) = {
        let state = state.borrow();
        (state.result, state.throw_on_error, state.transformer, state.exception)
    };
    let status = get(vm, result, "statusCode");
    let status = if status.is_int() { status.as_int() as f64 } else { status.as_number() };
    if throw_on_error && status >= 400.0 {
        let message = format!("HTTP request failed with status code [{status}]");
        let detail = vm.to_string(get(vm, result, "fileContent"));
        let exception = vm.exception_new("Application", &message, &detail);
        let request = get(vm, result, "request");
        set(vm, exception, "extendedInfo", request);
        if let Some(cause) = cause {
            set(vm, exception, "cause", cause);
        }
        vm.raise_exception_value(exception, &message)?;
        return Err(message);
    }
    match transformer {
        None => Ok(result),
        Some(Transformer::Text) => Ok(get(vm, result, "fileContent")),
        Some(Transformer::Json) => {
            let content = get(vm, result, "fileContent");
            crate::bifs::json::json_deserialize(vm, &[content])
        }
        Some(Transformer::Xml) => {
            let content = vm.to_string(get(vm, result, "fileContent"));
            let content = string(vm, &content);
            crate::bifs::xml::xml_parse_bif(vm, &[content])
        }
        Some(Transformer::Function(function)) => call(vm, function, vec![result]),
    }
}

/// Clears what the last attempt left, so the next starts clean: a fresh result struct and no error.
fn reset_attempt_state(vm: &mut dyn BxVM, state: &Rc<RefCell<RequestState>>) {
    let result = BxValue::new_ptr(vm.struct_new());
    let mut state = state.borrow_mut();
    state.result = result;
    state.error = false;
    state.error_message = None;
    state.exception = None;
}

/// Calls `onError` or `onComplete` now, or holds the call back for the final attempt while retries are possible.
///
/// # Errors
///
/// Fails with what the callback threw when it runs now.
fn fire_final(vm: &mut dyn BxVM, sending: &mut Sending, function: BxValue, args: Vec<BxValue>) -> Result<(), String> {
    if sending.defer {
        sending.deferred.push((function, args));
        Ok(())
    } else {
        call(vm, function, args).map(|_| ())
    }
}

/// Records a failure on the request: its exception and message.
fn mark_error(state: &Rc<RefCell<RequestState>>, exception: BxValue, message: String) {
    let mut state = state.borrow_mut();
    state.error = true;
    state.exception = Some(exception);
    state.error_message = Some(message);
}

/// The exception a failed callback threw, as a value: the thrown BoxLang exception, or one built from `message`.
fn callback_exception(vm: &mut dyn BxVM, message: &str) -> BxValue {
    vm.take_pending_exception(message).unwrap_or_else(|| vm.exception_new("Application", message, ""))
}

/// Starts an attempt: prepares the request, fills the request keys of the result, announces `onHTTPRequest`,
/// calls `onRequestStart` and starts the exchange.
///
/// # Errors
///
/// Fails with BoxLang's message for an invalid request, a client that cannot be built, or what a callback threw.
fn start_attempt(vm: &mut dyn BxVM, state: &Rc<RefCell<RequestState>>, sending: &mut Sending) -> Result<(), String> {
    let started = Instant::now();
    let (options, core, result, request_id, user_agent, http_version, method, multipart, on_request_start) = {
        let state = state.borrow();
        (
            Options::of(&state),
            std::sync::Arc::clone(&state.client),
            state.result,
            state.request_id.clone(),
            state.user_agent.clone(),
            state.http_version.clone(),
            state.method.clone(),
            state.multipart,
            state.on_request_start,
        )
    };
    let client = HttpClientObject::value(vm, &core);
    let prepared = prepare(vm, state, &options);
    let (prepared, sent) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            core.request_started(None);
            sending.attempt = Some(Attempt::new(started, client, BxValue::new_null(), empty_sent(), 0, options));
            return Err(error);
        }
    };
    let host = reqwest_host(&sent.uri);
    core.request_started(host.as_deref());
    let bytes_sent = prepared.body.len() as u64;

    set_text(vm, result, "requestID", &request_id);
    set_text(vm, result, "userAgent", &user_agent);
    set(vm, result, "stream", BxValue::new_bool(options.streaming()));
    set(vm, result, "sse", BxValue::new_bool(options.sse));
    let start_time = BxValue::new_ptr(vm.datetime_new(chrono::Utc::now()));
    set(vm, result, "startTime", start_time);
    let request = vm.struct_new();
    let request_value = BxValue::new_ptr(request);
    set_text(vm, request_value, "charset", &options.charset);
    let headers = sent.headers_value(vm);
    vm.struct_set(request, "headers", headers);
    set_text(vm, request_value, "httpVersion", &http_version);
    set_text(vm, request_value, "method", &method);
    vm.struct_set(request, "multipart", BxValue::new_bool(multipart));
    vm.struct_set(request, "timeout", BxValue::new_number(options.timeout as f64));
    set_text(vm, request_value, "URL", &sent.uri);
    set(vm, result, "request", request_value);

    let request_view = sent.clone().value(vm);
    let mut attempt = Attempt::new(started, client, request_view, sent, bytes_sent, options.clone());
    if options.timeout > 0 {
        attempt.head_deadline = Some(started + Duration::from_secs(options.timeout as u64));
    }
    sending.attempt = Some(attempt);

    if vm.has_interceptors("onHTTPRequest") {
        announce(vm, "onHTTPRequest", &[("result", result), ("httpClient", client), ("httpRequest", request_view)])?;
    }
    if let Some(on_request_start) = on_request_start {
        vm.call_function_by_value_named(
            on_request_start,
            vec![result, client, request_view],
            Some(vec!["result".into(), "httpClient".into(), "httpRequest".into()]),
        )?;
    }
    let exchange = Exchange::start(vm, &core, prepared)?;
    if let Some(attempt) = sending.attempt.as_mut() {
        attempt.exchange = Some(exchange);
    }
    Ok(())
}

impl Attempt {
    /// A new attempt, before its exchange starts.
    fn new(
        started: Instant,
        client: BxValue,
        request_view: BxValue,
        sent: SentRequest,
        bytes_sent: u64,
        options: Options,
    ) -> Self {
        Self {
            started,
            exchange: None,
            client,
            request_view,
            response_view: BxValue::new_null(),
            sent,
            bytes_sent,
            received: 0,
            head_deadline: None,
            idle_deadline: None,
            head: None,
            groups: Vec::new(),
            charset: options.charset.clone(),
            mode: Mode::Waiting,
            stopped: false,
            callback_failed: false,
            options,
        }
    }
}

/// A placeholder request view for an attempt that failed before its request was built.
fn empty_sent() -> SentRequest {
    SentRequest { uri: String::new(), method: String::new(), headers: Vec::new(), version: String::new(), timeout: 0 }
}

/// The host of a URL, for the client's observed hosts.
fn reqwest_host(url: &str) -> Option<String> {
    url::Url::parse(url).ok().and_then(|url| url.host_str().map(str::to_string))
}

/// Announces `event` with a struct of `fields`.
///
/// # Errors
///
/// Fails when a listener throws.
fn announce(vm: &mut dyn BxVM, event: &str, fields: &[(&str, BxValue)]) -> Result<(), String> {
    let data = vm.struct_new();
    for (key, value) in fields {
        vm.struct_set(data, key, *value);
    }
    vm.announce(event, BxValue::new_ptr(data))
}

/// Ends an attempt, as BoxLang's `finally` block: the execution time, the default keys, the client statistics and,
/// for a failure, `onHTTPError`.
///
/// # Errors
///
/// Fails when an `onHTTPError` listener throws.
fn finish_attempt(vm: &mut dyn BxVM, state: &Rc<RefCell<RequestState>>, sending: &mut Sending) -> Result<(), String> {
    let Some(mut attempt) = sending.attempt.take() else { return Ok(()) };
    attempt.exchange = None;
    let (result, error, core, charset) = {
        let state = state.borrow();
        (state.result, state.error, std::sync::Arc::clone(&state.client), state.charset.clone())
    };
    let millis = attempt.millis();
    if get(vm, result, "executionTime").is_null() {
        set(vm, result, "executionTime", BxValue::new_number(millis as f64));
    }
    result::ensure_defaults(vm, result, &charset);
    let time = get(vm, result, "executionTime");
    let time = if time.is_int() { time.as_int() as u64 } else { time.as_number() as u64 };
    core.request_finished(error, time, attempt.received, attempt.bytes_sent);
    if error && vm.has_interceptors("onHTTPError") {
        announce(vm, "onHTTPError", &[("result", result), ("httpClient", attempt.client)])?;
    }
    Ok(())
}

/// Reads the events that arrived, as far as they go.
///
/// # Errors
///
/// Fails with what a callback or listener threw, and with the exceptions BoxLang raises while reading.
fn advance(vm: &mut dyn BxVM, state: &Rc<RefCell<RequestState>>, sending: &mut Sending) -> Result<Progress, String> {
    loop {
        let event = match sending.attempt.as_mut().and_then(|attempt| attempt.exchange.as_mut()) {
            Some(exchange) => exchange.poll(vm),
            None => None,
        };
        let Some(event) = event else {
            let attempt = sending.attempt.as_ref().ok_or("No HTTP attempt is running")?;
            let now = Instant::now();
            if attempt.head_deadline.is_some_and(|deadline| now >= deadline) {
                let timeout = attempt.options.timeout;
                fail(
                    vm,
                    state,
                    sending,
                    Failure {
                        kind: FailureKind::Timeout,
                        message: format!("The request timed out after {timeout} second(s)"),
                    },
                )?;
                return Ok(Progress::Finished);
            }
            if attempt.idle_deadline.is_some_and(|deadline| now >= deadline) {
                idle_timeout(vm, state, sending)?;
                return Ok(Progress::Finished);
            }
            return Ok(Progress::Pending);
        };
        match event {
            Event::Head(head) => {
                on_head(vm, state, sending, head)?;
                // Head processing can end the attempt itself, such as for a stream in an unknown charset.
                if sending.attempt.as_ref().is_some_and(|attempt| attempt.exchange.is_none()) {
                    return Ok(Progress::Finished);
                }
            }
            Event::Chunk(bytes) => {
                on_chunk(vm, state, sending, &bytes)?;
                let stopped = sending.attempt.as_ref().is_some_and(|attempt| attempt.stopped);
                if stopped {
                    if let Some(attempt) = sending.attempt.as_mut() {
                        attempt.exchange = None;
                    }
                    on_end(vm, state, sending)?;
                    return Ok(Progress::Finished);
                }
            }
            Event::End { received } => {
                if let Some(attempt) = sending.attempt.as_mut() {
                    attempt.received = received;
                }
                on_end(vm, state, sending)?;
                return Ok(Progress::Finished);
            }
            Event::Fail(failure) => {
                fail(vm, state, sending, failure)?;
                return Ok(Progress::Finished);
            }
        }
    }
}

/// The head arrived: fills the response metadata and picks how the body is read.
///
/// # Errors
///
/// Fails when an `onHTTPRawResponse` listener throws.
fn on_head(
    vm: &mut dyn BxVM,
    state: &Rc<RefCell<RequestState>>,
    sending: &mut Sending,
    head: Head,
) -> Result<(), String> {
    let result = state.borrow().result;
    let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
    attempt.head_deadline = None;
    attempt.groups = wire::group_headers(&head.headers);
    result::populate_metadata(vm, result, &attempt.groups, &head.version, head.status);
    if let Some(sha256) = &head.certificate {
        let certificate = BxValue::new_ptr(vm.struct_new());
        set_text(vm, certificate, "sha256", sha256);
        set(vm, result, "certificate", certificate);
    }
    let options = attempt.options.clone();
    if !options.streaming() {
        attempt.head = Some(head);
        attempt.mode = Mode::Buffered(Vec::new());
        return Ok(());
    }
    let content_type = wire::first_header(&attempt.groups, "content-type").map(str::to_string);
    let charset = result::process_content_type(vm, result, content_type.as_deref(), &options.charset);
    let binary = options.on_binary_chunk.is_some();
    let sse =
        !binary && (options.sse || content_type.as_deref().is_some_and(|value| value.contains("text/event-stream")));
    set(vm, result, "stream", BxValue::new_bool(true));
    set(vm, result, "sse", BxValue::new_bool(sse));
    if (binary || sse) && options.timeout > 0 {
        attempt.idle_deadline = Some(Instant::now() + Duration::from_secs(options.timeout as u64));
    }
    let response = RawResponse {
        status: head.status,
        headers: attempt.groups.clone(),
        version: head.version.clone(),
        uri: head.url.clone(),
        request: attempt.request_view,
        body: None,
    }
    .value(vm);
    attempt.response_view = response;
    attempt.charset = charset.clone();
    let success = (200..300).contains(&head.status);
    attempt.head = Some(head);
    let mode = if (binary || sse) && !success {
        Some(Mode::StreamError(Vec::new()))
    } else if binary {
        Some(Mode::Binary { chunks: 0, total: 0 })
    } else {
        TextStream::new(&charset).map(|text| {
            if sse {
                Mode::Events { text, parser: EventParser::default(), events: 0, last_id: None }
            } else {
                Mode::Lines { text, chunks: 0, total: 0 }
            }
        })
    };
    let client = attempt.client;
    let request_view = attempt.request_view;
    match mode {
        Some(mode) => attempt.mode = mode,
        None => {
            attempt.exchange = None;
            attempt.stopped = true;
            generic_failure(vm, state, sending, "java.nio.charset.UnsupportedCharsetException", &charset)?;
            return Ok(());
        }
    }
    if vm.has_interceptors("onHTTPRawResponse") {
        announce(
            vm,
            "onHTTPRawResponse",
            &[("result", result), ("response", response), ("httpClient", client), ("httpRequest", request_view)],
        )?;
    }
    Ok(())
}

/// Body bytes arrived: keeps them, or hands them to the chunk callback.
///
/// # Errors
///
/// Fails when the attempt is gone. Callback failures are reported through `onError`, as BoxLang does.
fn on_chunk(
    vm: &mut dyn BxVM,
    state: &Rc<RefCell<RequestState>>,
    sending: &mut Sending,
    bytes: &[u8],
) -> Result<(), String> {
    let result = state.borrow().result;
    let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
    if attempt.idle_deadline.is_some() {
        attempt.idle_deadline = Some(Instant::now() + Duration::from_secs(attempt.options.timeout.max(0) as u64));
    }
    if !matches!(attempt.mode, Mode::Buffered(_) | Mode::StreamError(_) | Mode::Waiting) {
        attempt.received += bytes.len() as u64;
    }
    match &mut attempt.mode {
        Mode::Waiting => {}
        Mode::Buffered(body) => body.extend_from_slice(bytes),
        Mode::StreamError(body) => {
            let limit = attempt.options.stream_limit;
            let room = limit.saturating_sub(body.len());
            body.extend_from_slice(&bytes[..bytes.len().min(room)]);
            if body.len() >= limit {
                attempt.stopped = true;
            }
        }
        Mode::Binary { .. } => binary_chunk(vm, state, sending, result, bytes)?,
        Mode::Lines { .. } | Mode::Events { .. } => {
            let lines = match &mut attempt.mode {
                Mode::Lines { text, .. } | Mode::Events { text, .. } => text.lines(bytes, false),
                _ => Vec::new(),
            };
            for line in lines {
                text_line(vm, state, sending, result, line)?;
                if sending.attempt.as_ref().is_some_and(|attempt| attempt.stopped) {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// Hands one binary chunk to `onBinaryChunk`; an explicit `false` stops the stream and a failure is reported.
///
/// # Errors
///
/// Fails when the attempt is gone.
fn binary_chunk(
    vm: &mut dyn BxVM,
    state: &Rc<RefCell<RequestState>>,
    sending: &mut Sending,
    result: BxValue,
    bytes: &[u8],
) -> Result<(), String> {
    let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
    let Mode::Binary { chunks, total } = &mut attempt.mode else { return Ok(()) };
    *chunks += 1;
    *total += bytes.len() as u64;
    let (number, total) = (*chunks, *total);
    let info = vm.struct_new();
    vm.struct_set(info, "chunkNumber", BxValue::new_number(number as f64));
    vm.struct_set(info, "totalBytes", BxValue::new_number(total as f64));
    vm.struct_set(info, "result", result);
    vm.struct_set(info, "httpClient", attempt.client);
    if number == 1 {
        let headers = get(vm, result, "responseHeader");
        vm.struct_set(info, "headers", headers);
    }
    let data = BxValue::new_ptr(vm.bytes_new(bytes.to_vec()));
    let callback = attempt.options.on_binary_chunk.ok_or("No binary chunk callback")?;
    sending.chunk_delivered = true;
    match call(vm, callback, vec![data, BxValue::new_ptr(info)]) {
        Ok(value) => {
            if value.is_bool()
                && !value.as_bool()
                && let Some(attempt) = sending.attempt.as_mut()
            {
                attempt.stopped = true;
            }
        }
        Err(message) => {
            if let Some(attempt) = sending.attempt.as_mut() {
                attempt.stopped = true;
                attempt.callback_failed = true;
            }
            callback_failed(vm, state, sending, result, &message, "Streaming callback error: ")?;
        }
    }
    Ok(())
}

/// Reports a failed streaming callback: records the error, sets `errorDetail` and calls `onError`, whose own
/// failure is ignored as BoxLang logs it.
///
/// # Errors
///
/// Never fails today; kept fallible for symmetry with the other reporters.
fn callback_failed(
    vm: &mut dyn BxVM,
    state: &Rc<RefCell<RequestState>>,
    sending: &mut Sending,
    result: BxValue,
    message: &str,
    prefix: &str,
) -> Result<(), String> {
    let exception = callback_exception(vm, message);
    let text = vm.to_string(get(vm, exception, "message"));
    mark_error(state, exception, text.clone());
    set_text(vm, result, "errorDetail", &format!("{prefix}{text}"));
    let on_error = sending.attempt.as_ref().and_then(|attempt| attempt.options.on_error);
    if let Some(on_error) = on_error
        && let Err(error) = fire_final(vm, sending, on_error, vec![exception, result])
    {
        let _ = vm.take_pending_exception(&error);
    }
    Ok(())
}

/// Hands one line to `onChunk`: as a line, or to the event parser and then as an event.
///
/// # Errors
///
/// Fails when the attempt is gone.
fn text_line(
    vm: &mut dyn BxVM,
    state: &Rc<RefCell<RequestState>>,
    sending: &mut Sending,
    result: BxValue,
    line: String,
) -> Result<(), String> {
    let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
    let limit = attempt.options.stream_limit;
    let callback = attempt.options.on_chunk.ok_or("No chunk callback")?;
    let (client, response) = (attempt.client, attempt.response_view);
    let (args, prefix) = match &mut attempt.mode {
        Mode::Lines { text, chunks, total } => {
            *chunks += 1;
            *total += (line.encode_utf16().count() + LINE_SEPARATOR.len()) as u64;
            text.keep(&format!("{line}{LINE_SEPARATOR}"), limit);
            let (number, total) = (*chunks, *total);
            let content = string(vm, &line);
            (
                vec![
                    BxValue::new_number(number as f64),
                    content,
                    BxValue::new_number(total as f64),
                    result,
                    client,
                    response,
                ],
                "Streaming callback error: ",
            )
        }
        Mode::Events { text, parser, events, last_id } => {
            let Some(event) = parser.line(&line) else { return Ok(()) };
            *events += 1;
            if let Some(id) = event.id.as_ref().filter(|id| !id.is_empty()) {
                *last_id = Some(id.clone());
            }
            text.keep(&format!("{}{LINE_SEPARATOR}", event.data), limit);
            let data = vm.struct_new();
            let value = string(vm, &event.data);
            vm.struct_set(data, "data", value);
            let value = event.event.as_deref().map_or_else(BxValue::new_null, |text| string(vm, text));
            vm.struct_set(data, "event", value);
            let value = event.id.as_deref().map_or_else(BxValue::new_null, |text| string(vm, text));
            vm.struct_set(data, "id", value);
            let last = last_id.clone();
            let last = last.as_deref().map_or_else(BxValue::new_null, |text| string(vm, text));
            (vec![BxValue::new_ptr(data), last, result, client, response], "SSE parsing error: ")
        }
        _ => return Ok(()),
    };
    let events = matches!(attempt.mode, Mode::Events { .. });
    sending.chunk_delivered = true;
    match call(vm, callback, args) {
        Ok(value) => {
            if events
                && value.is_bool()
                && !value.as_bool()
                && let Some(attempt) = sending.attempt.as_mut()
            {
                attempt.stopped = true;
            }
        }
        Err(message) => {
            if let Some(attempt) = sending.attempt.as_mut() {
                attempt.stopped = true;
            }
            callback_failed(vm, state, sending, result, &message, prefix)?;
        }
    }
    Ok(())
}

/// The body ended or a callback stopped it: finishes the attempt by its mode.
///
/// # Errors
///
/// Fails with what a callback or listener threw, and with the exception for a binary response under
/// `asBinaryNever()`.
fn on_end(vm: &mut dyn BxVM, state: &Rc<RefCell<RequestState>>, sending: &mut Sending) -> Result<(), String> {
    let result = state.borrow().result;
    let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
    match std::mem::replace(&mut attempt.mode, Mode::Waiting) {
        Mode::Waiting => Ok(()),
        Mode::Buffered(body) => end_buffered(vm, state, sending, result, body),
        Mode::StreamError(body) => {
            let charset = attempt.charset.clone();
            let millis = attempt.millis();
            let status = attempt.head.as_ref().map_or(500, |head| head.status);
            let text = decode(&body, &charset).0;
            let message = format!("HTTP {status}: {text}");
            let exception = vm.exception_new("Application", &message, "");
            mark_error(state, exception, message.clone());
            set_text(vm, result, "fileContent", &text);
            set_text(vm, result, "errorDetail", &message);
            set(vm, result, "streamCompleted", BxValue::new_bool(false));
            set(vm, result, "executionTime", BxValue::new_number(millis as f64));
            let on_error = attempt.options.on_error;
            if let Some(on_error) = on_error {
                fire_final(vm, sending, on_error, vec![exception, result])?;
            }
            Ok(())
        }
        Mode::Binary { chunks, total } => {
            let stopped = attempt.stopped;
            let failed = attempt.callback_failed;
            set_text(vm, result, "fileContent", "");
            set(vm, result, "chunkCount", BxValue::new_number(chunks as f64));
            set(vm, result, "totalBytes", BxValue::new_number(total as f64));
            set(vm, result, "streamCompleted", BxValue::new_bool(!stopped && !failed));
            if !failed {
                set_text(vm, result, "errorDetail", "");
            }
            set(vm, result, "executionTime", BxValue::new_number(attempt.millis() as f64));
            stream_complete(vm, sending, result, chunks, false)
        }
        Mode::Lines { mut text, mut chunks, mut total } => {
            if !attempt.stopped {
                attempt.mode = Mode::Lines { text, chunks, total };
                let lines = match &mut attempt.mode {
                    Mode::Lines { text, .. } => text.lines(&[], true),
                    _ => Vec::new(),
                };
                for line in lines {
                    text_line(vm, state, sending, result, line)?;
                }
                let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
                let Mode::Lines { text: t, chunks: c, total: n } = std::mem::replace(&mut attempt.mode, Mode::Waiting)
                else {
                    return Ok(());
                };
                (text, chunks, total) = (t, c, n);
            }
            let _ = total;
            let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
            set_text(vm, result, "fileContent", &text.content);
            set(vm, result, "streamContentTruncated", BxValue::new_bool(text.truncated));
            set_text(vm, result, "errorDetail", "");
            set(vm, result, "executionTime", BxValue::new_number(attempt.millis() as f64));
            if let Some(directory) = attempt.options.output_directory.clone() {
                let charset = attempt.charset.clone();
                if let Err((class, message)) = save(attempt, &directory, Saved::Text(&text.content, &charset)) {
                    return generic_failure(vm, state, sending, class, &message);
                }
            }
            stream_complete(vm, sending, result, chunks, false)
        }
        Mode::Events { mut text, mut parser, mut events, mut last_id } => {
            if !attempt.stopped {
                attempt.mode = Mode::Events { text, parser, events, last_id };
                let lines = match &mut attempt.mode {
                    Mode::Events { text, .. } => text.lines(&[], true),
                    _ => Vec::new(),
                };
                for line in lines {
                    text_line(vm, state, sending, result, line)?;
                    if sending.attempt.as_ref().is_some_and(|attempt| attempt.stopped) {
                        break;
                    }
                }
                let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
                let Mode::Events { text: t, parser: p, events: e, last_id: l } =
                    std::mem::replace(&mut attempt.mode, Mode::Waiting)
                else {
                    return Ok(());
                };
                (text, parser, events, last_id) = (t, p, e, l);
            }
            let _ = (parser, last_id);
            let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
            let stopped = attempt.stopped && !state.borrow().error;
            set_text(vm, result, "fileContent", &text.content);
            set(vm, result, "streamContentTruncated", BxValue::new_bool(text.truncated));
            set(vm, result, "streamCompleted", BxValue::new_bool(!stopped));
            set_text(vm, result, "errorDetail", "");
            set(vm, result, "executionTime", BxValue::new_number(attempt.millis() as f64));
            set(vm, result, "totalEvents", BxValue::new_number(events as f64));
            stream_complete(vm, sending, result, events, true)
        }
    }
}

/// The end of a streamed response: announces `onHTTPResponse` and calls `onComplete` with the chunk or event count.
///
/// # Errors
///
/// Fails with what a listener or `onComplete` threw.
fn stream_complete(
    vm: &mut dyn BxVM,
    sending: &mut Sending,
    result: BxValue,
    count: u64,
    events: bool,
) -> Result<(), String> {
    let attempt = sending.attempt.as_ref().ok_or("No HTTP attempt is running")?;
    let (client, response, on_complete) = (attempt.client, attempt.response_view, attempt.options.on_complete);
    if vm.has_interceptors("onHTTPResponse") {
        let count_value = BxValue::new_number(count as f64);
        if events {
            let request_id = get(vm, result, "requestID");
            announce(
                vm,
                "onHTTPResponse",
                &[
                    ("requestID", request_id),
                    ("response", response),
                    ("result", result),
                    ("stream", BxValue::new_bool(true)),
                    ("sse", BxValue::new_bool(true)),
                    ("eventCount", count_value),
                ],
            )?;
        } else {
            announce(
                vm,
                "onHTTPResponse",
                &[("result", result), ("response", response), ("httpClient", client), ("chunkCount", count_value)],
            )?;
        }
    }
    if let Some(on_complete) = on_complete {
        fire_final(vm, sending, on_complete, vec![result, response, client, BxValue::new_number(count as f64)])?;
    }
    Ok(())
}

/// Text decoded from `bytes` in `charset`, falling back to UTF-8 for an unknown charset, with the charset used.
fn decode(bytes: &[u8], charset: &str) -> (String, String) {
    match encoding_rs::Encoding::for_label(charset.as_bytes()) {
        Some(encoding) => (encoding.decode_without_bom_handling(bytes).0.into_owned(), charset.to_string()),
        None => (String::from_utf8_lossy(bytes).into_owned(), "UTF-8".to_string()),
    }
}

/// What to save under `outputDirectory`.
enum Saved<'a> {
    /// Text, encoded in the charset.
    Text(&'a str, &'a str),
    /// Bytes as they are.
    Bytes(&'a [u8]),
}

/// Saves the response under `directory`, named as BoxLang names it.
///
/// # Errors
///
/// Fails with a Java class name and message, as BoxLang reports the failure, when no file name can be found or
/// the file cannot be written.
fn save(attempt: &Attempt, directory: &str, content: Saved<'_>) -> Result<(), (&'static str, String)> {
    let disposition = wire::first_header(&attempt.groups, "content-disposition");
    let path = url::Url::parse(&attempt.sent.uri).map(|url| url.path().to_string()).unwrap_or_default();
    let name = wire::output_filename(attempt.options.output_file.as_deref(), disposition, &path)
        .ok_or(("java.lang.RuntimeException", "Unable to determine filename from response".to_string()))?;
    write_file(directory, &name, content).map_err(|message| ("java.io.IOException", message))
}

/// Writes `content` to `name` in `directory`, creating the folders.
///
/// # Errors
///
/// Fails with the I/O message.
#[cfg(not(target_arch = "wasm32"))]
fn write_file(directory: &str, name: &str, content: Saved<'_>) -> Result<(), String> {
    let path = std::path::Path::new(directory).join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let bytes = match content {
        Saved::Bytes(bytes) => bytes.to_vec(),
        Saved::Text(text, charset) => match encoding_rs::Encoding::for_label(charset.as_bytes()) {
            Some(encoding) => encoding.encode(text).0.into_owned(),
            None => text.as_bytes().to_vec(),
        },
    };
    std::fs::write(&path, bytes).map_err(|error| error.to_string())
}

/// The browser has no file system; `prepare` refuses `outputDirectory` there, so this is never reached.
///
/// # Errors
///
/// Always fails.
#[cfg(target_arch = "wasm32")]
fn write_file(_directory: &str, _name: &str, _content: Saved<'_>) -> Result<(), String> {
    Err("outputDirectory() is not supported in the browser".into())
}

/// The end of a buffered response, as BoxLang's `processBufferedResponse`: announces `onHTTPRawResponse`, decides
/// between text and binary, saves the file, fills the result, announces `onHTTPResponse` and calls `onComplete`.
///
/// # Errors
///
/// Fails with the `asBinaryNever()` exception, or what a listener or callback threw.
fn end_buffered(
    vm: &mut dyn BxVM,
    state: &Rc<RefCell<RequestState>>,
    sending: &mut Sending,
    result: BxValue,
    body: Vec<u8>,
) -> Result<(), String> {
    let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
    let head = attempt.head.clone().ok_or("The response has no head")?;
    let response = RawResponse {
        status: head.status,
        headers: attempt.groups.clone(),
        version: head.version.clone(),
        uri: head.url.clone(),
        request: attempt.request_view,
        body: Some(body.clone()),
    }
    .value(vm);
    attempt.response_view = response;
    let (client, request_view) = (attempt.client, attempt.request_view);
    if vm.has_interceptors("onHTTPRawResponse") {
        announce(
            vm,
            "onHTTPRawResponse",
            &[("result", result), ("response", response), ("httpClient", client), ("httpRequest", request_view)],
        )?;
    }
    let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
    let options = attempt.options.clone();
    let content_type = wire::first_header(&attempt.groups, "content-type").map(str::to_string);
    let mut text: Option<String> = None;
    let mut bytes: Option<Vec<u8>> = None;
    if !body.is_empty() {
        let binary_type = wire::is_binary_mime(content_type.as_deref());
        if (options.binary || binary_type) && !options.binary_never {
            bytes = Some(body);
        } else if options.binary_never && binary_type {
            return Err("The response is a binary type, but the getAsBinary attribute was set to 'never'".into());
        } else {
            let charset = content_type.as_deref().and_then(wire::charset_of).unwrap_or_else(|| options.charset.clone());
            text = Some(decode(&body, &charset).0);
        }
    }
    if let Some(directory) = &options.output_directory {
        let saved = match (&text, &bytes) {
            (Some(text), _) => Saved::Text(text, &options.charset),
            (None, Some(bytes)) => Saved::Bytes(bytes),
            (None, None) => Saved::Text("", &options.charset),
        };
        if let Err((class, message)) = save(attempt, directory, saved) {
            return generic_failure(vm, state, sending, class, &message);
        }
    }
    let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
    let content = if head.status == 408 {
        string(vm, "Request Timeout")
    } else if let Some(bytes) = bytes {
        BxValue::new_ptr(vm.bytes_new(bytes))
    } else {
        string(vm, text.as_deref().unwrap_or(""))
    };
    set(vm, result, "fileContent", content);
    set_text(vm, result, "errorDetail", "");
    set(vm, result, "executionTime", BxValue::new_number(attempt.millis() as f64));
    result::process_content_type(vm, result, content_type.as_deref(), &options.charset);
    if vm.has_interceptors("onHTTPResponse") {
        announce(
            vm,
            "onHTTPResponse",
            &[
                ("result", result),
                ("response", response),
                ("httpClient", client),
                ("chunkCount", BxValue::new_number(0.0)),
            ],
        )?;
    }
    if let Some(on_complete) = options.on_complete {
        fire_final(vm, sending, on_complete, vec![result, response, client, BxValue::new_number(0.0)])?;
    }
    Ok(())
}

/// A failure BoxLang catches in its catch-all: calls `onError` first, then records a 500 with
/// `errorDetail` of `class: message`.
///
/// # Errors
///
/// Fails with what `onError` threw.
fn generic_failure(
    vm: &mut dyn BxVM,
    state: &Rc<RefCell<RequestState>>,
    sending: &mut Sending,
    class: &str,
    message: &str,
) -> Result<(), String> {
    let result = state.borrow().result;
    let exception = vm.exception_new(class, message, "");
    let on_error = sending.attempt.as_ref().and_then(|attempt| attempt.options.on_error);
    if let Some(on_error) = on_error {
        fire_final(vm, sending, on_error, vec![exception, result])?;
    }
    mark_error(state, exception, message.to_string());
    set(vm, result, "statusCode", BxValue::new_int(500));
    set(vm, result, "status_code", BxValue::new_int(500));
    set_text(vm, result, "statusText", "Internal Server Error");
    set_text(vm, result, "status_text", "Internal Server Error");
    set_text(vm, result, "errorDetail", &format!("{class}: {message}"));
    let charset = state.borrow().charset.clone();
    set_text(vm, result, "charset", &charset);
    let millis = sending.attempt.as_ref().map_or(0, Attempt::millis);
    set(vm, result, "executionTime", BxValue::new_number(millis as f64));
    Ok(())
}

/// The request failed before or while its body arrived: fills the result as BoxLang's catch blocks do and calls
/// `onError`.
///
/// # Errors
///
/// Fails with BoxLang's exception for a failure it raises (an NTLM server that sends no challenge), or what
/// `onError` threw.
fn fail(
    vm: &mut dyn BxVM,
    state: &Rc<RefCell<RequestState>>,
    sending: &mut Sending,
    failure: Failure,
) -> Result<(), String> {
    let (result, charset, core) = {
        let state = state.borrow();
        (state.result, state.charset.clone(), std::sync::Arc::clone(&state.client))
    };
    let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
    attempt.exchange = None;
    let millis = attempt.millis();
    let timeout = attempt.options.timeout;
    let host = reqwest_host(&attempt.sent.uri).unwrap_or_default();
    let streaming = attempt.head.is_some() && attempt.options.streaming();
    let on_error = attempt.options.on_error;
    use std::sync::atomic::Ordering::Relaxed;
    let (class, exception_message, status, status_text, content, detail) = match failure.kind {
        FailureKind::Raise => return Err(failure.message),
        FailureKind::Argument => {
            return generic_failure(vm, state, sending, "java.lang.IllegalArgumentException", &failure.message);
        }
        FailureKind::Io if streaming => {
            return generic_failure(vm, state, sending, "java.io.IOException", &failure.message);
        }
        FailureKind::Timeout => {
            core.stats.timeouts.fetch_add(1, Relaxed);
            (
                "java.net.http.HttpTimeoutException",
                "request timed out".to_string(),
                408,
                "Request Timeout",
                "Request Timeout",
                format!("The request timed out after {timeout} second(s)"),
            )
        }
        FailureKind::Connect => {
            core.stats.connection_failures.fetch_add(1, Relaxed);
            (
                "java.net.ConnectException",
                failure.message.clone(),
                502,
                "Bad Gateway",
                "Connection Failure",
                format!("Unknown host: {host}: Name or service not known."),
            )
        }
        FailureKind::Tls => {
            let detail = format!("javax.net.ssl.SSLHandshakeException: {}", failure.message);
            ("javax.net.ssl.SSLHandshakeException", failure.message.clone(), 500, "Internal Server Error", "", detail)
        }
        FailureKind::Io => {
            let detail = format!("java.io.IOException: {}", failure.message);
            ("java.io.IOException", failure.message.clone(), 500, "Internal Server Error", "", detail)
        }
    };
    let exception = vm.exception_new(class, &exception_message, "");
    mark_error(state, exception, format!("{class}: {exception_message}"));
    result::populate_error(vm, result, status, status_text, content, &detail, &charset, millis);
    if let Some(on_error) = on_error {
        fire_final(vm, sending, on_error, vec![exception, result])?;
    }
    Ok(())
}

/// A binary or event stream received nothing for longer than the timeout: reported as a 408, as BoxLang's idle
/// watchdog does.
///
/// # Errors
///
/// Fails with what `onError` threw.
fn idle_timeout(vm: &mut dyn BxVM, state: &Rc<RefCell<RequestState>>, sending: &mut Sending) -> Result<(), String> {
    let (result, charset, core) = {
        let state = state.borrow();
        (state.result, state.charset.clone(), std::sync::Arc::clone(&state.client))
    };
    let attempt = sending.attempt.as_mut().ok_or("No HTTP attempt is running")?;
    attempt.exchange = None;
    attempt.mode = Mode::Waiting;
    core.stats.timeouts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let detail =
        format!("The stream was idle for more than {} second(s) without receiving data", attempt.options.timeout);
    let millis = attempt.millis();
    let on_error = attempt.options.on_error;
    let exception = vm.exception_new("java.net.http.HttpTimeoutException", &detail, "");
    mark_error(state, exception, detail.clone());
    result::populate_error(vm, result, 408, "Request Timeout", "Request Timeout", &detail, &charset, millis);
    set(vm, result, "streamCompleted", BxValue::new_bool(false));
    if let Some(on_error) = on_error {
        fire_final(vm, sending, on_error, vec![exception, result])?;
    }
    Ok(())
}

/// Whether the attempt that just ended is retried: not once a chunk was delivered; yes for a status in the retry
/// list, or when the `when` predicate says so.
///
/// # Errors
///
/// Fails with what the predicate threw or when its answer is not a boolean.
fn should_retry(vm: &mut dyn BxVM, state: &Rc<RefCell<RequestState>>, sending: &Sending) -> Result<bool, String> {
    if sending.chunk_delivered {
        return Ok(false);
    }
    let (result, on, when) = {
        let state = state.borrow();
        (state.result, state.retry.on.clone(), state.retry.when)
    };
    let status = get(vm, result, "statusCode");
    let status = if status.is_null() {
        500
    } else if status.is_int() {
        status.as_int()
    } else {
        status.as_number() as i32
    };
    if on.iter().any(|code| i32::from(*code) == status) {
        return Ok(true);
    }
    match when {
        Some(when) => {
            let answer = call(vm, when, vec![result])?;
            Ok(vm.cast_value_to_type(answer, "boolean")?.as_bool())
        }
        None => Ok(false),
    }
}

/// The seconds to wait before retry number `retry` (from 1): the `Retry-After` header when there is one (or -1
/// when it asks for more than the max delay), else the delay, doubled per attempt for exponential backoff, capped
/// at the max delay.
fn next_wait(vm: &dyn BxVM, state: &Rc<RefCell<RequestState>>, retry: u32) -> f64 {
    let (result, retry_settings) = {
        let state = state.borrow();
        (state.result, state.retry.clone())
    };
    if let Some(after) =
        result::first_response_header(vm, result, "Retry-After").and_then(|value| retry_after_seconds(&value))
    {
        return if after > retry_settings.max_delay { -1.0 } else { after };
    }
    let mut wait = retry_settings.delay;
    if retry_settings.backoff == Backoff::Exponential {
        wait = retry_settings.delay * 2f64.powi(retry as i32 - 1);
    }
    wait.min(retry_settings.max_delay)
}

/// A `Retry-After` value in seconds: a number, or an HTTP date from now. `None` when it cannot be read.
fn retry_after_seconds(value: &str) -> Option<f64> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(seconds) = value.parse::<f64>() {
        return (seconds.is_finite() && seconds >= 0.0).then_some(seconds);
    }
    let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    let millis = (date.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_milliseconds();
    Some((millis as f64 / 1000.0).max(0.0))
}

/// Builds the request from the state, as BoxLang's `prepareRequest`: the URL with the port and URL params, the
/// default headers, basic authentication, the params in order and the body.
///
/// # Errors
///
/// Fails with BoxLang's messages for a second body, an unknown param type, a body that is neither text nor binary,
/// and for the MatchBox-only options used together in ways that cannot work.
fn prepare(
    vm: &mut dyn BxVM,
    state: &Rc<RefCell<RequestState>>,
    options: &Options,
) -> Result<(Prepared, SentRequest), String> {
    let (
        url,
        port,
        method,
        http_version,
        user_agent,
        username,
        password,
        auth_type,
        domain,
        workstation,
        params,
        sse,
        transport_flags,
    ) = {
        let state = state.borrow();
        (
            state.url.clone(),
            state.port,
            state.method.clone(),
            state.http_version.clone(),
            state.user_agent.clone(),
            state.username.clone(),
            state.password.clone(),
            state.auth_type.clone(),
            state.domain.clone(),
            state.workstation.clone(),
            state.params,
            state.sse,
            (
                state.no_proxy,
                state.ipv4_only,
                state.cert_info,
                state.trust_certificate,
                state.client.settings.proxy_server.is_some(),
            ),
        )
    };
    let (no_proxy, ipv4_only, cert_info, trust, has_proxy) = transport_flags;
    #[cfg(all(target_arch = "wasm32", feature = "js"))]
    super::browser::check_supported(state, options.output_directory.is_some())?;

    // The URL: everything before the first `?`, and the pairs of the query that follows it.
    let mut parts = url.split('?');
    let mut base = parts.next().unwrap_or("").to_string();
    let mut pairs: Vec<String> = parts
        .next()
        .map(|query| {
            query
                .split('&')
                .map(|pair| {
                    let mut pieces = pair.split('=');
                    let name = pieces.next().unwrap_or("");
                    match pieces.next() {
                        Some(value) => format!("{name}={value}"),
                        None => name.to_string(),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(port) = port {
        let mut parsed = url::Url::parse(&base).map_err(|_| format!("Invalid URI: {base}"))?;
        let port = u16::try_from(port).map_err(|_| format!("Invalid URI: {base}"))?;
        parsed.set_port(Some(port)).map_err(|_| format!("Invalid URI: {base}"))?;
        base = parsed.to_string();
        if !url.split('?').next().unwrap_or("").ends_with('/') && base.ends_with('/') && parsed.path() == "/" {
            base.pop();
        }
    }

    let mut version_http1 = http_version.eq_ignore_ascii_case("HTTP/1.1");
    let mut headers: Vec<(String, String)> = vec![
        ("User-Agent".into(), user_agent),
        ("Accept-Encoding".into(), "gzip, deflate".into()),
        ("Accept".into(), if sse { "text/event-stream".into() } else { "*/*".into() }),
        ("Cache-Control".into(), "no-cache".into()),
    ];
    let ntlm_auth = auth_type.eq_ignore_ascii_case("NTLM");
    if let (Some(user), Some(pass)) = (&username, &password)
        && !ntlm_auth
    {
        use base64::Engine;
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        headers.push(("Authorization".into(), format!("Basic {token}")));
    }

    let mut body: Option<Vec<u8>> = None;
    let mut fields: Vec<(String, String, bool)> = Vec::new();
    let mut files: Vec<(String, String, Option<String>)> = Vec::new();
    let mut user_params = false;
    let params_id = params.as_gc_id().ok_or("The params are not an array")?;
    for index in 0..vm.array_len(params_id) {
        let param = vm.array_get(params_id, index);
        let param_id =
            param.as_gc_id().filter(|_| vm.is_struct_value(param)).ok_or("Each http param must be a struct")?;
        let text = |vm: &dyn BxVM, key: &str| {
            let value = vm.struct_get(param_id, key);
            (!value.is_null()).then(|| vm.to_string(value))
        };
        let flag = |vm: &mut dyn BxVM, key: &str, default: bool| -> Result<bool, String> {
            let value = vm.struct_get(param_id, key);
            if value.is_null() { Ok(default) } else { Ok(vm.cast_value_to_type(value, "boolean")?.as_bool()) }
        };
        let kind = text(vm, "type").unwrap_or_default();
        let name = text(vm, "name").unwrap_or_default();
        #[cfg(all(target_arch = "wasm32", feature = "js"))]
        super::browser::check_param(&kind.to_ascii_lowercase(), &name)?;
        user_params = true;
        match kind.to_ascii_lowercase().as_str() {
            "header" => {
                if RESTRICTED_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
                    continue;
                }
                let value = text(vm, "value").unwrap_or_default();
                if name.eq_ignore_ascii_case("TE") && !value.eq_ignore_ascii_case("trailers") {
                    version_http1 = true;
                }
                headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
                headers.push((name, value));
            }
            "body" => {
                if body.is_some() {
                    return Err("Cannot use a body httpparam with an existing http body".into());
                }
                let value = vm.struct_get(param_id, "value");
                body = Some(if vm.is_bytes(value) {
                    vm.to_bytes(value)?
                } else if value.is_null() || vm.is_array_value(value) || vm.is_struct_value(value) {
                    return Err("The body attribute provided is not a valid string nor a binary object.".into());
                } else {
                    vm.to_string(value).into_bytes()
                });
            }
            "xml" => {
                if body.is_some() {
                    return Err("Cannot use a xml httpparam with an existing http body".into());
                }
                headers.push(("Content-Type".into(), "text/xml".into()));
                body = Some(text(vm, "value").unwrap_or_default().into_bytes());
            }
            "cgi" => {
                let value = text(vm, "value").unwrap_or_default();
                let value = if flag(vm, "encoded", false)? { wire::url_encode(&value) } else { value };
                headers.push((name, value));
            }
            "file" => files.push((name, text(vm, "file").unwrap_or_default(), text(vm, "mimetype"))),
            "url" => {
                let value = text(vm, "value").unwrap_or_default();
                let value = if flag(vm, "encoded", true)? { wire::url_encode(&value) } else { value };
                pairs.push(format!("{name}={value}"));
            }
            "formfield" => {
                let value = text(vm, "value").unwrap_or_default();
                let encoded = flag(vm, "encoded", true)?;
                fields.push((name, value, encoded));
            }
            "cookie" => {
                let value = text(vm, "value").unwrap_or_default();
                headers.push(("Cookie".into(), format!("{name}={}", wire::url_encode(&value))));
            }
            _ => return Err(format!("Unhandled HTTPParam type: {kind}")),
        }
    }
    if !files.is_empty() {
        if body.is_some() {
            return Err("Cannot use a multipart body with an existing http body".into());
        }
        let mut parts = Vec::new();
        for (name, path, mime) in files {
            let (filename, bytes) = read_upload(vm, &path)?;
            let content_type = mime
                .or_else(|| {
                    let extension = filename
                        .rsplit_once('.')
                        .map(|(_, extension)| extension.to_ascii_lowercase())
                        .unwrap_or_default();
                    crate::bifs::mime::for_extension(&extension).map(str::to_string)
                })
                .unwrap_or_else(|| "application/octet-stream".into());
            parts.push(super::multipart::Part::File { name, filename, content_type, bytes });
        }
        for (name, value, _) in fields {
            parts.push(super::multipart::Part::Field { name, value });
        }
        let (content_type, bytes) = super::multipart::build(&parts);
        headers.push(("Content-Type".into(), content_type));
        body = Some(bytes);
    } else if !fields.is_empty() {
        if body.is_some() {
            return Err("Cannot use a formfield httpparam with an existing http body".into());
        }
        let encoded: Vec<String> = fields
            .into_iter()
            .map(|(name, value, encoded)| format!("{name}={}", if encoded { wire::url_encode(&value) } else { value }))
            .collect();
        headers.push(("Content-Type".into(), "application/x-www-form-urlencoded".into()));
        body = Some(encoded.join("&").into_bytes());
    }
    if body.is_none() {
        headers.push(("Content-Length".into(), "0".into()));
    }

    if cert_info {
        if !base.to_ascii_lowercase().starts_with("https://") {
            return Err("certInfo() needs an https URL".into());
        }
        if user_params || options.output_directory.is_some() {
            return Err("certInfo() cannot be combined with params, a body or an output file, because the server is not verified".into());
        }
        if trust.is_some() {
            return Err("certInfo() and trustCertificate() cannot be combined".into());
        }
        let userinfo = url::Url::parse(&base).is_ok_and(|url| !url.username().is_empty() || url.password().is_some());
        if username.is_some() || password.is_some() || userinfo {
            return Err("certInfo() cannot be combined with credentials, because the server is not verified".into());
        }
    }
    if no_proxy && has_proxy {
        return Err("noProxy() cannot be combined with a proxyServer".into());
    }

    let uri = if pairs.is_empty() { base } else { format!("{base}?{}", pairs.join("&")) };
    let ntlm = (ntlm_auth && !options.streaming())
        .then(|| match (&username, &password) {
            (Some(username), Some(password)) => Some(Ntlm {
                username: username.clone(),
                password: password.clone(),
                domain: domain.clone().unwrap_or_default(),
                workstation: workstation.clone().unwrap_or_default(),
            }),
            _ => None,
        })
        .flatten();
    let sent = SentRequest {
        uri: uri.clone(),
        method: method.clone(),
        headers: wire::group_headers(&headers),
        version: if version_http1 { "HTTP/1.1".into() } else { "HTTP/2".into() },
        timeout: options.timeout,
    };
    let prepared = Prepared {
        url: uri,
        method,
        headers,
        body: body.unwrap_or_default(),
        ntlm,
        transport: Transport { http1: version_http1, no_proxy, ipv4_only, cert_info, trust },
    };
    Ok((prepared, sent))
}

/// Reads a file to upload: its name and bytes. The path is expanded like `expandPath()`.
///
/// # Errors
///
/// Fails when the file cannot be read.
#[cfg(not(target_arch = "wasm32"))]
fn read_upload(vm: &mut dyn BxVM, path: &str) -> Result<(String, Vec<u8>), String> {
    let expanded = crate::paths::expand_for_vm(vm, path)?;
    let file = std::path::Path::new(&expanded);
    let bytes = std::fs::read(file).map_err(|error| format!("The file [{expanded}] could not be read: {error}"))?;
    let name = file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    Ok((name, bytes))
}

/// The browser has no file system; `prepare` refuses `file()` there first.
///
/// # Errors
///
/// Always fails.
#[cfg(target_arch = "wasm32")]
fn read_upload(_vm: &mut dyn BxVM, _path: &str) -> Result<(String, Vec<u8>), String> {
    Err("file() is not supported in the browser".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Retry-After reads seconds and HTTP dates, and rejects the rest.
    #[test]
    fn retry_after() {
        assert_eq!(retry_after_seconds("3"), Some(3.0));
        assert_eq!(retry_after_seconds("1.5"), Some(1.5));
        assert_eq!(retry_after_seconds("-1"), None);
        assert_eq!(retry_after_seconds("NaN"), None);
        assert_eq!(retry_after_seconds("Wed, 21 Oct 2015 07:28:00 GMT"), Some(0.0));
        assert_eq!(retry_after_seconds("soon"), None);
    }

    /// Text kept for a stream is bounded and reports truncation.
    #[test]
    fn text_is_bounded() {
        let mut text = TextStream::new("UTF-8").unwrap();
        text.keep("abc", 4);
        assert!(!text.truncated);
        text.keep("def", 4);
        assert_eq!(text.content, "abcd");
        assert!(text.truncated);
        assert!(TextStream::new("no-such-charset").is_none());
    }

    /// Decoding follows the charset and falls back to UTF-8.
    #[test]
    fn decoding() {
        assert_eq!(decode(&[0xE9], "ISO-8859-1").0, "é");
        assert_eq!(decode("é".as_bytes(), "bogus"), ("é".to_string(), "UTF-8".to_string()));
    }
}
