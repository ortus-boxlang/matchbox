//! `socketNew()`: unix, TCP (with TLS) and UDP sockets behind one fluent object.
//!
//! The BoxLang JVM defines the behavior (`ortus.boxlang.runtime.net.socket`), and the same conformance scripts
//! run against both runtimes. MatchBox runs every fiber on one OS thread, so a socket call that has to wait must
//! not block the thread. Every handle is therefore non-blocking, and a call that cannot finish returns
//! [`WOULD_BLOCK`]: the VM puts the receiver and arguments back, lets the other fibers run, and repeats the call.
//! The object keeps what a repeated call needs (its deadline, the part of a write that went out, a connect in
//! progress), so from the script a call simply waits, and only the calling fiber waits.
//!
//! - [`tls`] reads the `tls` option and builds the rustls configurations.
//! - [`transport`] holds the non-blocking streams and listeners.

mod tls;
mod transport;

use crate::bifs::file_handle::Charset;
use crate::types::{BxNativeObject, BxVM, BxValue, WOULD_BLOCK};
use rustls::{ClientConnection, ServerConfig, ServerConnection, StreamOwned};
use socket2::{Domain, Protocol, Socket, Type};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tls::TlsOptions;
use transport::{Address, Listener, Stream};

/// The largest line `readLine()` accepts, as in the BoxLang JVM.
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// How many bytes one read pulls from the network.
const READ_CHUNK: usize = 8 * 1024;
/// The default `listen()` backlog, as in the BoxLang JVM.
const DEFAULT_BACKLOG: i32 = 50;
/// The default `receive()` size: the largest UDP payload.
const DEFAULT_DATAGRAM: usize = 65507;
/// How many TCP connects may be in progress at once. Each runs on a worker thread until it connects or gives up.
const MAX_CONNECT_WORKERS: usize = 64;
/// How long one connect attempt may take when the socket has no timeout.
const DEFAULT_CONNECT_LIMIT: Duration = Duration::from_secs(30);
/// The option keys of `socketNew()`, lower case.
const OPTION_KEYS: [&str; 4] = ["type", "tls", "charset", "timeout"];

/// How many connect worker threads run now.
static CONNECT_WORKERS: AtomicUsize = AtomicUsize::new(0);

/// Counts a connect worker thread while it lives.
struct WorkerSlot;

impl WorkerSlot {
    /// Takes a place among the running connect workers, or `None` when all places are taken.
    fn take() -> Option<Self> {
        if CONNECT_WORKERS.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECT_WORKERS {
            CONNECT_WORKERS.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self)
    }
}

impl Drop for WorkerSlot {
    /// Gives the place back.
    fn drop(&mut self) {
        CONNECT_WORKERS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The kind of socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A unix domain stream socket.
    Unix,
    /// A TCP stream socket.
    Tcp,
    /// A UDP datagram socket.
    Udp,
}

impl Kind {
    /// The name scripts use for the kind.
    fn name(self) -> &'static str {
        match self {
            Kind::Unix => "unix",
            Kind::Tcp => "tcp",
            Kind::Udp => "udp",
        }
    }
}

/// Where a socket is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Created, nothing set up yet.
    New,
    /// Bound to an address, not listening yet.
    Bound,
    /// Accepting connections.
    Listening,
    /// A connect, or the TLS handshake after it, is in progress.
    Connecting,
    /// Connected (a UDP socket counts once it has a local port).
    Connected,
    /// Closed for good.
    Closed,
}

/// Why a socket call did not finish.
enum Fail {
    /// The call failed: a `BoxSocketException`.
    Socket(String),
    /// The call timed out: a `BoxSocketTimeoutException`.
    Timeout(String),
    /// The call has to wait: repeat it later.
    Block,
}

/// The result of a socket call.
type Res<T> = Result<T, Fail>;

/// Fails with a `BoxSocketException`.
fn fail<T>(message: impl Into<String>) -> Res<T> {
    Err(Fail::Socket(message.into()))
}

/// A connect that is still going, running on a worker thread.
///
/// The standard library's blocking connect is the one call that behaves the same on every platform (a
/// non-blocking connect reports its result differently on Windows), so it runs on its own thread and the fiber
/// checks on it. The thread resolves the host and tries each address in turn.
struct Connecting {
    /// The host name as the script gave it, for TLS verification and error messages.
    host: String,
    /// The port.
    port: u16,
    /// Where the worker thread sends the connected stream, or the error.
    outcome: Receiver<io::Result<TcpStream>>,
}

/// The event handlers of a socket: BoxLang functions, kept alive by [`SocketObject::trace`].
#[derive(Default, Clone, Copy)]
struct Handlers {
    /// Runs once when the loop starts.
    open: Option<BxValue>,
    /// Runs once when the socket closes.
    close: Option<BxValue>,
    /// Runs for an error in a handler or in the socket.
    error: Option<BxValue>,
    /// Runs for each line.
    line: Option<BxValue>,
    /// Runs for each chunk of bytes.
    data: Option<BxValue>,
    /// Runs for each datagram.
    datagram: Option<BxValue>,
    /// Runs for each accepted client.
    accept: Option<BxValue>,
}

impl Handlers {
    /// Every handler that is set.
    fn all(&self) -> [Option<BxValue>; 7] {
        [self.open, self.close, self.error, self.line, self.data, self.datagram, self.accept]
    }

    /// True when a handler owns the incoming data, so the blocking reads must not take it.
    fn owns_input(&self) -> bool {
        self.line.is_some() || self.data.is_some() || self.datagram.is_some() || self.accept.is_some()
    }
}

/// A `socketNew()` socket.
pub(crate) struct SocketObject {
    /// unix, tcp or udp.
    kind: Kind,
    /// Where the socket is in its life.
    state: State,
    /// The charset of text reads and writes.
    charset: Charset,
    /// The default timeout of a call in milliseconds, 0 for none.
    timeout_ms: u64,
    /// The `tls` option, when set.
    tls: Option<TlsOptions>,
    /// The server configuration of a TLS listener.
    server_config: Option<Arc<ServerConfig>>,
    /// True once the connection is encrypted.
    encrypted: bool,
    /// True while a TLS handshake is going.
    handshaking: bool,
    /// True when this socket came from `accept()`.
    accepted: bool,
    /// The host `connect()` was given, for `startTls()`.
    connected_host: Option<String>,
    /// The permissions of a unix socket file, from `mode()`.
    mode: Option<u32>,
    /// The path a unix socket binds to.
    bind_path: Option<String>,
    /// A bound TCP socket that does not listen yet.
    bound: Option<Socket>,
    /// The listener, once `listen()` ran.
    listener: Option<Listener>,
    /// The connection.
    stream: Option<Stream>,
    /// A connect in progress.
    connecting: Option<Connecting>,
    /// The UDP socket.
    udp: Option<UdpSocket>,
    /// Bytes received but not read yet.
    inbox: Vec<u8>,
    /// True once the peer ended the stream.
    eof: bool,
    /// The deadline of each call that waits, by call name and the fiber that made the call; `None` for no limit.
    deadlines: HashMap<(&'static str, usize), Option<Instant>>,
    /// The fiber whose `write()` is in progress. Other writers wait until it is done, so their bytes do not mix.
    writer: Option<usize>,
    /// How much of the pending `write()` of [`Self::writer`] went out already.
    written: usize,
    /// The fiber that makes the call running now.
    fiber: usize,
    /// How far into the inbox `readLine()` has looked for a line feed, so each byte is scanned once.
    scanned: usize,
    /// The event handlers.
    handlers: Handlers,
    /// True once a fiber runs the read or accept loop of the handlers.
    pumping: bool,
    /// True once the close handler was started.
    close_fired: bool,
}

impl fmt::Debug for SocketObject {
    /// Prints the kind and state, like `toString()`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "socket[{}, {:?}]", self.kind.name(), self.state)
    }
}

/// Raises `message` as an exception of `exception_type` and returns it for `Err`.
fn raise(vm: &mut dyn BxVM, exception_type: &str, message: String) -> String {
    let _ = vm.raise_typed_exception(exception_type, &message, "");
    message
}

/// Turns the outcome of a socket call into what the VM expects.
fn finish(vm: &mut dyn BxVM, outcome: Res<BxValue>) -> Result<BxValue, String> {
    match outcome {
        Ok(value) => Ok(value),
        Err(Fail::Block) => Err(WOULD_BLOCK.to_string()),
        Err(Fail::Socket(message)) => Err(raise(vm, "BoxSocketException", message)),
        Err(Fail::Timeout(message)) => Err(raise(vm, "BoxSocketTimeoutException", message)),
    }
}

/// Reads a milliseconds argument: `None` when absent or null.
fn millis_arg(vm: &dyn BxVM, value: Option<&BxValue>, name: &str) -> Res<Option<u64>> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    match number_of(vm, *value) {
        Some(number) if number >= 0.0 => Ok(Some(number as u64)),
        _ => fail(format!("The argument {name} must be zero or more")),
    }
}

/// The number a value holds, parsing text.
fn number_of(vm: &dyn BxVM, value: BxValue) -> Option<f64> {
    if value.is_int() {
        Some(value.as_int() as f64)
    } else if value.is_number() {
        Some(value.as_number())
    } else if vm.is_string_value(value) {
        vm.to_string(value).trim().parse().ok()
    } else {
        None
    }
}

/// Reads a port argument.
fn port_arg(vm: &dyn BxVM, value: Option<&BxValue>) -> Res<u16> {
    match value.and_then(|value| number_of(vm, *value)) {
        Some(number) if (0.0..=65535.0).contains(&number) => Ok(number as u16),
        _ => fail("The port must be a number from 0 to 65535"),
    }
}

/// Reads a text argument.
fn text_arg(vm: &dyn BxVM, value: Option<&BxValue>, name: &str) -> Res<String> {
    match value.filter(|value| !value.is_null()) {
        Some(value) => Ok(vm.to_string(*value)),
        None => fail(format!("The argument {name} is required")),
    }
}

/// Resolves a host and port to addresses.
fn resolve(host: &str, port: u16) -> Res<Vec<SocketAddr>> {
    match (host, port).to_socket_addrs() {
        Ok(addresses) => Ok(addresses.collect()),
        Err(error) => fail(format!("Could not resolve {host}: {error}")),
    }
}

impl SocketObject {
    /// Makes a new socket of `kind`.
    fn new(kind: Kind, charset: Charset, timeout_ms: u64, tls: Option<TlsOptions>) -> Self {
        Self {
            kind,
            state: State::New,
            charset,
            timeout_ms,
            tls,
            server_config: None,
            encrypted: false,
            handshaking: false,
            accepted: false,
            connected_host: None,
            mode: None,
            bind_path: None,
            bound: None,
            listener: None,
            stream: None,
            connecting: None,
            udp: None,
            inbox: Vec::new(),
            eof: false,
            deadlines: HashMap::new(),
            writer: None,
            written: 0,
            fiber: 0,
            scanned: 0,
            handlers: Handlers::default(),
            pumping: false,
            close_fired: false,
        }
    }

    /// Fails unless the socket is of `kind`.
    fn require_kind(&self, call: &str, kind: Kind) -> Res<()> {
        if self.kind == kind {
            Ok(())
        } else {
            fail(format!("{call}() is for {} sockets, this socket is {}", kind.name(), self.kind.name()))
        }
    }

    /// Fails unless the socket is in one of the `allowed` states.
    fn require_state(&self, call: &str, allowed: &[State]) -> Res<()> {
        if allowed.contains(&self.state) {
            Ok(())
        } else if self.state == State::Closed {
            fail(format!("{call}() cannot be used, the socket is closed"))
        } else {
            fail(format!("{call}() cannot be used on a socket that is {}", format!("{:?}", self.state).to_lowercase()))
        }
    }

    /// Fails unless the socket is a connected stream socket.
    fn require_stream(&self, call: &str) -> Res<()> {
        if self.kind == Kind::Udp {
            return fail(format!("{call}() is for stream sockets, a udp socket uses send() and receive()"));
        }
        self.require_state(call, &[State::Connected])?;
        if self.stream.is_none() {
            return fail(format!("{call}() cannot be used, the socket is closed"));
        }
        Ok(())
    }

    /// Records that `call` has to wait, and says whether its deadline has passed.
    ///
    /// The deadline starts with the first attempt and stays until the call finishes.
    fn blocked(&mut self, call: &'static str, timeout_ms: u64) -> Fail {
        let now = Instant::now();
        let deadline = *self
            .deadlines
            .entry((call, self.fiber))
            .or_insert_with(|| (timeout_ms > 0).then(|| now + Duration::from_millis(timeout_ms)));
        match deadline {
            Some(deadline) if now >= deadline => {
                self.deadlines.remove(&(call, self.fiber));
                Fail::Timeout(format!("{call}() timed out after {timeout_ms} ms"))
            }
            _ => Fail::Block,
        }
    }

    /// The timeout of a call: its own argument, else the socket default.
    fn timeout_of(&self, argument: Option<u64>) -> u64 {
        argument.unwrap_or(self.timeout_ms)
    }

    /// Closes everything the socket holds and marks it closed.
    fn close(&mut self) {
        if let Some(mut stream) = self.stream.take() {
            stream.close();
        }
        if let Some(listener) = self.listener.take() {
            listener.close();
        }
        self.bound = None;
        self.connecting = None;
        self.udp = None;
        self.inbox.clear();
        self.scanned = 0;
        self.state = State::Closed;
    }

    /// Sets the address a TCP or UDP socket binds to.
    fn bind(&mut self, vm: &dyn BxVM, args: &[BxValue]) -> Res<()> {
        self.require_state("bind", &[State::New])?;
        if self.kind == Kind::Unix {
            if args.len() != 1 {
                return fail("bind() of a unix socket takes a path, not a host and port");
            }
            self.bind_path = Some(text_arg(vm, args.first(), "path")?);
            self.state = State::Bound;
            return Ok(());
        }
        let (host, port) = match args {
            [port] if number_of(vm, *port).is_some() => ("0.0.0.0".to_string(), port_arg(vm, Some(port))?),
            [host, port] => (text_arg(vm, Some(host), "host")?, port_arg(vm, Some(port))?),
            _ => return fail(format!("bind() of a {} socket takes a port, or a host and a port", self.kind.name())),
        };
        let address = *resolve(&host, port)?
            .first()
            .ok_or_else(|| Fail::Socket(format!("Could not resolve {host}")))?;
        let describe = |error: io::Error| Fail::Socket(format!("Could not bind the {} socket to {host}:{port}: {error}", self.kind.name()));
        if self.kind == Kind::Udp {
            let udp = UdpSocket::bind(address).map_err(describe)?;
            udp.set_nonblocking(true).map_err(describe)?;
            self.udp = Some(udp);
            self.state = State::Connected;
        } else {
            let socket = Socket::new(Domain::for_address(address), Type::STREAM, Some(Protocol::TCP)).map_err(describe)?;
            #[cfg(unix)]
            socket.set_reuse_address(true).map_err(describe)?;
            socket.bind(&address.into()).map_err(describe)?;
            self.bound = Some(socket);
            self.state = State::Bound;
        }
        Ok(())
    }

    /// Starts listening on the bound address.
    fn listen(&mut self, vm: &dyn BxVM, args: &[BxValue]) -> Res<()> {
        if self.kind == Kind::Udp {
            return fail("listen() is for stream sockets, a udp socket receives with receive()");
        }
        self.require_state("listen", &[State::Bound])?;
        let backlog = match millis_arg(vm, args.first(), "backlog")? {
            Some(backlog) => i32::try_from(backlog).unwrap_or(i32::MAX),
            None => DEFAULT_BACKLOG,
        };
        if let Some(tls) = &self.tls {
            self.server_config = Some(tls.server_config().map_err(Fail::Socket)?);
        }
        if self.kind == Kind::Unix {
            return self.listen_unix();
        }
        let socket = self.bound.take().ok_or_else(|| Fail::Socket("listen() cannot be used, the socket is not bound".to_string()))?;
        let describe = |error: io::Error| Fail::Socket(format!("Could not listen on {}: {error}", describe_address(socket.local_addr().ok())));
        socket.listen(backlog).map_err(describe)?;
        socket.set_nonblocking(true).map_err(describe)?;
        self.listener = Some(Listener::Tcp(socket.into()));
        self.state = State::Listening;
        Ok(())
    }

    /// Binds and listens on the unix socket path, applying `mode()`.
    #[cfg(unix)]
    fn listen_unix(&mut self) -> Res<()> {
        use std::os::unix::fs::PermissionsExt;
        let path = self.bind_path.clone().unwrap_or_default();
        let describe = |error: io::Error| Fail::Socket(format!("Could not listen on {path}: {error}"));
        let listener = std::os::unix::net::UnixListener::bind(&path).map_err(describe)?;
        listener.set_nonblocking(true).map_err(describe)?;
        if let Some(mode) = self.mode {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).map_err(describe)?;
        }
        self.listener = Some(Listener::Unix(listener, path));
        self.state = State::Listening;
        Ok(())
    }

    /// Fails, because this platform has no unix domain sockets in Rust's standard library.
    #[cfg(not(unix))]
    fn listen_unix(&mut self) -> Res<()> {
        fail("unix sockets are not supported on this platform")
    }

    /// Connects, in as many calls as it takes.
    ///
    /// The first call resolves the host and starts a connection; each repeat checks on it, tries the next address
    /// when it failed, and drives the TLS handshake once connected.
    fn connect(&mut self, vm: &dyn BxVM, args: &[BxValue], timeout: Option<u64>) -> Res<()> {
        if self.kind == Kind::Udp {
            return fail("connect() is for stream sockets, a udp socket uses send() and receive()");
        }
        if self.state == State::New {
            self.start_connect(vm, args)?;
        } else if self.state != State::Connecting {
            self.require_state("connect", &[State::New])?;
        }
        let timeout = self.timeout_of(timeout);
        if self.stream.is_none() {
            if self.kind == Kind::Unix {
                return match self.connect_unix() {
                    Err(Fail::Block) => match self.blocked("connect", timeout) {
                        Fail::Timeout(message) => {
                            self.state = State::New;
                            Err(Fail::Timeout(message))
                        }
                        other => Err(other),
                    },
                    other => other,
                };
            }
            if !self.connect_attempt()? {
                return match self.blocked("connect", timeout) {
                    Fail::Timeout(message) => {
                        self.connecting = None;
                        self.state = State::New;
                        Err(Fail::Timeout(message))
                    }
                    other => Err(other),
                };
            }
        }
        if self.handshaking && !self.drive_handshake()? {
            return Err(self.blocked("connect", timeout));
        }
        self.state = State::Connected;
        Ok(())
    }

    /// Checks the arguments of `connect()` and prepares the attempt.
    fn start_connect(&mut self, vm: &dyn BxVM, args: &[BxValue]) -> Res<()> {
        if self.kind == Kind::Unix {
            if args.len() != 1 {
                return fail("connect() of a unix socket takes a path, not a host and port");
            }
            self.bind_path = Some(text_arg(vm, args.first(), "path")?);
            self.state = State::Connecting;
            return Ok(());
        }
        if args.len() != 2 {
            return fail("connect() of a tcp socket takes a host and a port");
        }
        let host = text_arg(vm, args.first(), "host")?;
        let port = port_arg(vm, args.get(1))?;
        let slot = WorkerSlot::take().ok_or_else(|| Fail::Socket("Too many connections are being opened at once".to_string()))?;
        let limit = if self.timeout_ms > 0 { Duration::from_millis(self.timeout_ms) } else { DEFAULT_CONNECT_LIMIT };
        let (sender, outcome) = mpsc::channel();
        let target = host.clone();
        std::thread::spawn(move || {
            let _slot = slot;
            // Each address gets at most `limit`, so the thread ends soon after the socket gave up on it. The receiver is gone then.
            let result = (target.as_str(), port).to_socket_addrs().and_then(|addresses| {
                let mut last = io::Error::other("the host has no address");
                for address in addresses {
                    match TcpStream::connect_timeout(&address, limit) {
                        Ok(stream) => return Ok(stream),
                        Err(error) => last = error,
                    }
                }
                Err(last)
            });
            let _ = sender.send(result);
        });
        self.connecting = Some(Connecting { host, port, outcome });
        self.state = State::Connecting;
        Ok(())
    }

    /// Tries to connect the unix socket without waiting.
    ///
    /// A listener whose queue of waiting clients is full refuses a non-blocking connect with "would block"; the call
    /// then returns [`Fail::Block`] and is tried again.
    #[cfg(unix)]
    fn connect_unix(&mut self) -> Res<()> {
        let path = self.bind_path.clone().unwrap_or_default();
        let describe = |error: io::Error| Fail::Socket(format!("Could not connect to {path}: {error}"));
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None).map_err(describe)?;
        socket.set_nonblocking(true).map_err(describe)?;
        let address = socket2::SockAddr::unix(&path).map_err(describe)?;
        match socket.connect(&address) {
            Ok(()) => {
                self.bind_path = None;
                self.stream = Some(Stream::Unix(socket.into()));
                self.state = State::Connected;
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Err(Fail::Block),
            Err(error) => {
                self.state = State::New;
                Err(describe(error))
            }
        }
    }

    /// Fails, because this platform has no unix domain sockets in Rust's standard library.
    #[cfg(not(unix))]
    fn connect_unix(&mut self) -> Res<()> {
        self.state = State::New;
        fail("unix sockets are not supported on this platform")
    }

    /// Moves a TCP connect forward. Returns true when connected, false when it has to wait.
    ///
    /// # Errors
    /// Fails when the worker thread could not connect.
    fn connect_attempt(&mut self) -> Res<bool> {
        let Some(connecting) = self.connecting.as_ref() else {
            return fail("connect() cannot be used, the socket is closed");
        };
        let result = match connecting.outcome.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(false),
            Err(TryRecvError::Disconnected) => Err(io::Error::other("the connect thread stopped")),
        };
        let connecting = self.connecting.take().ok_or_else(|| Fail::Socket("connect() failed".to_string()))?;
        let tcp = match result {
            Ok(tcp) => tcp,
            Err(error) => {
                self.state = State::New;
                return fail(format!("Could not connect to {}:{}: {error}", connecting.host, connecting.port));
            }
        };
        tcp.set_nonblocking(true).map_err(|error| Fail::Socket(format!("connect() failed: {error}")))?;
        let _ = tcp.set_nodelay(true);
        self.connected_host = Some(connecting.host.clone());
        match &self.tls {
            Some(tls) => {
                match client_stream(tls, &connecting.host, tcp) {
                    Ok(stream) => {
                        self.stream = Some(stream);
                        self.handshaking = true;
                    }
                    Err(message) => {
                        // The connection is dropped; the socket is new again, so a corrected setting can be tried.
                        self.state = State::New;
                        return fail(message);
                    }
                }
            }
            None => self.stream = Some(Stream::Tcp(tcp)),
        }
        Ok(true)
    }

    /// Moves the TLS handshake forward. Returns true when it is done, false when it waits.
    ///
    /// # Errors
    /// Fails, and closes the socket, when the handshake fails.
    fn drive_handshake(&mut self) -> Res<bool> {
        let Some(stream) = self.stream.as_mut() else {
            return fail("The TLS handshake failed: the socket is closed");
        };
        match stream.handshake_step() {
            Ok(true) => {
                self.handshaking = false;
                self.encrypted = true;
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(error) => {
                self.close();
                fail(format!("The TLS handshake failed: {error}"))
            }
        }
    }

    /// Upgrades the connection to TLS, in as many calls as it takes.
    fn start_tls(&mut self, vm: &mut dyn BxVM, args: &[BxValue], timeout: Option<u64>) -> Res<()> {
        self.require_kind("startTls", Kind::Tcp)?;
        self.require_state("startTls", &[State::Connected])?;
        let timeout = self.timeout_of(timeout);
        if !self.handshaking {
            if self.encrypted {
                return fail("The socket is already using TLS");
            }
            if !self.inbox.is_empty() {
                return fail(format!("startTls() needs all received bytes to be read first, {} bytes are unread", self.inbox.len()));
            }
            if let Some(options) = args.first().filter(|value| !value.is_null()) {
                self.tls = Some(
                    TlsOptions::from_value(vm, *options)
                        .map_err(Fail::Socket)?
                        .ok_or_else(|| Fail::Socket("startTls() needs tls options or true".to_string()))?,
                );
            } else if self.tls.is_none() {
                self.tls = Some(TlsOptions::defaults());
            }
            let tls = self.tls.clone().unwrap_or_else(TlsOptions::defaults);
            // Everything that can fail on the settings fails before the connection is taken out of the socket.
            let server_config = if self.accepted { Some(tls.server_config().map_err(Fail::Socket)?) } else { None };
            let tcp = match self.stream.take() {
                Some(stream) => stream.into_tcp().map_err(|_| Fail::Socket("startTls() needs a plain tcp connection".to_string()))?,
                None => return fail("startTls() cannot be used, the socket is closed"),
            };
            let upgraded = if let Some(config) = &server_config {
                server_stream(config, tcp)
            } else {
                let host = self.connected_host.clone().unwrap_or_default();
                client_stream(&tls, &host, tcp)
            };
            self.stream = Some(upgraded.map_err(|error| {
                self.state = State::Closed;
                Fail::Socket(error)
            })?);
            self.handshaking = true;
        }
        if self.drive_handshake()? {
            Ok(())
        } else {
            Err(self.blocked("startTls", timeout))
        }
    }

    /// Takes the next connection from the listener as a new socket.
    fn accept(&mut self, timeout: Option<u64>) -> Res<SocketObject> {
        if self.kind == Kind::Udp {
            return fail("accept() is for stream sockets, a udp socket receives with receive()");
        }
        self.require_state("accept", &[State::Listening])?;
        let timeout = self.timeout_of(timeout);
        let accepted = match self.listener.as_ref().map(Listener::accept) {
            Some(Ok(stream)) => stream,
            Some(Err(error)) if error.kind() == io::ErrorKind::WouldBlock => return Err(self.blocked("accept", timeout)),
            Some(Err(error)) => return fail(format!("accept() failed: {error}")),
            None => return fail("accept() cannot be used, the socket is closed"),
        };
        let mut peer = SocketObject::new(self.kind, self.charset, self.timeout_ms, self.tls.clone());
        peer.accepted = true;
        peer.state = State::Connected;
        peer.stream = Some(match (&self.server_config, accepted) {
            (Some(config), stream) => {
                let tcp = stream.into_tcp().map_err(|_| Fail::Socket("accept() failed: not a tcp connection".to_string()))?;
                peer.encrypted = true;
                server_stream(config, tcp).map_err(Fail::Socket)?
            }
            (None, stream) => stream,
        });
        Ok(peer)
    }

    /// Reads once from the stream into the inbox. Returns the bytes read, 0 at the end of the stream.
    fn fill(&mut self) -> io::Result<usize> {
        let Some(stream) = self.stream.as_mut() else {
            return Ok(0);
        };
        let mut chunk = [0u8; READ_CHUNK];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => {
                    self.eof = true;
                    return Ok(0);
                }
                Ok(count) => {
                    self.inbox.extend_from_slice(&chunk[..count]);
                    return Ok(count);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                // A peer that hangs up without the TLS close notice ends the stream, but not before the handshake is done.
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof && !stream.is_handshaking() => {
                    self.eof = true;
                    return Ok(0);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Reads one line, `None` at the end of the stream.
    fn read_line(&mut self, timeout: Option<u64>) -> Res<Option<String>> {
        self.require_stream("readLine")?;
        let timeout = self.timeout_of(timeout);
        loop {
            let from = self.scanned.min(self.inbox.len());
            if let Some(offset) = self.inbox[from..].iter().position(|byte| *byte == b'\n') {
                let end = from + offset;
                self.scanned = 0;
                let mut line: Vec<u8> = self.inbox.drain(..=end).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(self.charset.decode_all(&line)));
            }
            self.scanned = self.inbox.len();
            if self.inbox.len() > MAX_LINE_BYTES {
                return fail(format!("A line is longer than {MAX_LINE_BYTES} bytes"));
            }
            if self.eof {
                if self.inbox.is_empty() {
                    return Ok(None);
                }
                let rest = std::mem::take(&mut self.inbox);
                self.scanned = 0;
                return Ok(Some(self.charset.decode_all(&rest)));
            }
            match self.fill() {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(self.blocked("readLine", timeout)),
                Err(error) => return Err(self.io_failure("readLine", error)),
            }
        }
    }

    /// Reads up to `max` bytes, `None` at the end of the stream.
    fn read_bytes(&mut self, max: usize, timeout: Option<u64>) -> Res<Option<Vec<u8>>> {
        self.require_stream("read")?;
        let timeout = self.timeout_of(timeout);
        loop {
            if !self.inbox.is_empty() || max == 0 {
                let count = max.min(self.inbox.len());
                self.scanned = 0;
                return Ok(Some(self.inbox.drain(..count).collect()));
            }
            if self.eof {
                return Ok(None);
            }
            match self.fill() {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(self.blocked("read", timeout)),
                Err(error) => return Err(self.io_failure("read", error)),
            }
        }
    }

    /// Writes all of `bytes`, in as many calls as it takes, then flushes.
    fn write_all(&mut self, call: &'static str, bytes: &[u8], timeout: Option<u64>) -> Res<()> {
        self.require_stream(call)?;
        let timeout = self.timeout_of(timeout);
        match self.writer {
            Some(owner) if owner != self.fiber => return Err(self.blocked(call, timeout)),
            _ => self.writer = Some(self.fiber),
        }
        while self.written < bytes.len() {
            let offset = self.written;
            let Some(stream) = self.stream.as_mut() else {
                return fail(format!("{call}() cannot be used, the socket is closed"));
            };
            match stream.write(&bytes[offset..]) {
                Ok(count) => self.written += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(self.blocked(call, timeout)),
                Err(error) => {
                    self.written = 0;
                    return Err(self.io_failure(call, error));
                }
            }
        }
        let flushed = match self.stream.as_mut() {
            Some(stream) => stream.flush(),
            None => Ok(()),
        };
        match flushed {
            Ok(()) => {
                self.written = 0;
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Err(self.blocked(call, timeout)),
            Err(error) => {
                self.written = 0;
                Err(self.io_failure(call, error))
            }
        }
    }

    /// Sends a datagram.
    fn send(&mut self, vm: &dyn BxVM, args: &[BxValue]) -> Res<()> {
        self.require_kind("send", Kind::Udp)?;
        self.require_state("send", &[State::New, State::Connected])?;
        let data = args.first().ok_or_else(|| Fail::Socket("send() takes the data, a host and a port".to_string()))?;
        let host = text_arg(vm, args.get(1), "host")?;
        let port = port_arg(vm, args.get(2))?;
        let bytes = self.bytes_of(vm, *data)?;
        let address = *resolve(&host, port)?
            .first()
            .ok_or_else(|| Fail::Socket(format!("Could not resolve {host}")))?;
        let socket = self.datagram_socket(address.is_ipv6())?;
        let sent = socket.send_to(&bytes, address);
        match sent {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Err(self.blocked("send", self.timeout_ms)),
            Err(error) => fail(format!("send() failed: {error}")),
        }
    }

    /// Receives a datagram: the data and where it came from.
    fn receive(&mut self, max: Option<u64>, timeout: Option<u64>) -> Res<(Vec<u8>, SocketAddr)> {
        self.require_kind("receive", Kind::Udp)?;
        self.require_state("receive", &[State::New, State::Connected])?;
        let timeout = self.timeout_of(timeout);
        // Receive into a full size buffer and cut afterwards: Windows fails a receive into a smaller one.
        let mut buffer = vec![0u8; DEFAULT_DATAGRAM];
        let socket = self.datagram_socket(false)?;
        match socket.recv_from(&mut buffer) {
            Ok((count, from)) => {
                buffer.truncate(max.map_or(count, |max| count.min(max as usize)));
                Ok((buffer, from))
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Err(self.blocked("receive", timeout)),
            Err(error) => fail(format!("receive() failed: {error}")),
        }
    }

    /// The UDP socket, bound to a free port first when it was never bound.
    fn datagram_socket(&mut self, ipv6: bool) -> Res<&UdpSocket> {
        if self.udp.is_none() {
            let any: SocketAddr = if ipv6 { "[::]:0" } else { "0.0.0.0:0" }
                .parse()
                .map_err(|_| Fail::Socket("Could not bind the udp socket".to_string()))?;
            let udp = UdpSocket::bind(any).map_err(|error| Fail::Socket(format!("Could not bind the udp socket: {error}")))?;
            udp.set_nonblocking(true).map_err(|error| Fail::Socket(format!("Could not bind the udp socket: {error}")))?;
            self.udp = Some(udp);
            self.state = State::Connected;
        }
        self.udp.as_ref().ok_or_else(|| Fail::Socket("The udp socket is closed".to_string()))
    }

    /// The bytes of a `write()` or `send()` argument: binary as it is, anything else as text in the charset.
    fn bytes_of(&self, vm: &dyn BxVM, value: BxValue) -> Res<Vec<u8>> {
        if vm.is_bytes(value) {
            vm.to_bytes(value).map_err(Fail::Socket)
        } else if vm.is_string_value(value) || value.is_number() || value.is_bool() {
            Ok(self.charset.encode(&vm.to_string(value)))
        } else {
            fail("write() takes a string or binary data")
        }
    }

    /// An I/O failure of a call as a socket error.
    fn io_failure(&self, call: &str, error: io::Error) -> Fail {
        if self.state == State::Closed {
            Fail::Socket(format!("{call}() failed, the socket is closed"))
        } else {
            Fail::Socket(format!("{call}() failed: {error}"))
        }
    }

    /// The local address, as a script sees it.
    fn local_address(&self) -> Option<Address> {
        if let Some(listener) = &self.listener {
            return listener.local_addr();
        }
        if let Some(stream) = &self.stream {
            return stream.local_addr();
        }
        if let Some(udp) = &self.udp {
            return udp.local_addr().ok().map(Address::Net);
        }
        if let Some(bound) = &self.bound {
            return bound.local_addr().ok().and_then(|address| address.as_socket()).map(Address::Net);
        }
        self.bind_path.clone().map(|path| Address::Path(Some(path)))
    }
}

/// A TLS client stream over `tcp`; the handshake runs on the first calls to [`Stream::handshake_step`].
fn client_stream(tls: &TlsOptions, host: &str, tcp: TcpStream) -> Result<Stream, String> {
    let connection = ClientConnection::new(tls.client_config()?, tls.server_name_for(host)?)
        .map_err(|error| format!("Could not set up TLS: {error}"))?;
    Ok(Stream::TlsClient(Box::new(StreamOwned::new(connection, tcp))))
}

/// A TLS server stream over `tcp`.
fn server_stream(config: &Arc<ServerConfig>, tcp: TcpStream) -> Result<Stream, String> {
    let connection = ServerConnection::new(config.clone()).map_err(|error| format!("Could not set up TLS: {error}"))?;
    Ok(Stream::TlsServer(Box::new(StreamOwned::new(connection, tcp))))
}

/// An address as text for error messages.
fn describe_address(address: Option<socket2::SockAddr>) -> String {
    address
        .and_then(|address| address.as_socket())
        .map_or_else(|| "the address".to_string(), |address| address.to_string())
}

/// Builds the `{ host, port }` or `{ path }` struct of an address.
fn address_value(vm: &mut dyn BxVM, address: Option<Address>) -> BxValue {
    let id = vm.struct_new();
    match address {
        Some(Address::Net(address)) => {
            let host = vm.string_new(address.ip().to_string());
            vm.struct_set(id, "host", BxValue::new_ptr(host));
            vm.struct_set(id, "port", BxValue::new_int(i32::from(address.port())));
        }
        Some(Address::Path(Some(path))) => {
            let path = vm.string_new(path);
            vm.struct_set(id, "path", BxValue::new_ptr(path));
        }
        _ => {}
    }
    BxValue::new_ptr(id)
}

impl SocketObject {
    /// Starts the fiber that runs the read loop or the accept loop of the handlers, once.
    ///
    /// The loops are BoxLang functions of the prelude that read with the socket's blocking calls, so a waiting loop lets
    /// the other fibers run, and they call the handlers one at a time.
    fn start_pump(&mut self, vm: &mut dyn BxVM, id: usize, function: &str) -> Res<()> {
        if self.pumping {
            return Ok(());
        }
        let pump = vm.get_global_value(function).ok_or_else(|| Fail::Socket(format!("{function} is not loaded")))?;
        let chunk = vm.current_chunk().ok_or_else(|| Fail::Socket("Handlers need a running script".to_string()))?;
        vm.spawn_by_value(&pump, vec![BxValue::new_ptr(id)], 0, chunk).map_err(Fail::Socket)?;
        self.pumping = true;
        Ok(())
    }

    /// Starts the close handler on a fiber of its own, once.
    fn fire_close(&mut self, vm: &mut dyn BxVM, id: usize) {
        if self.handlers.close.is_none() || self.close_fired {
            return;
        }
        self.close_fired = true;
        if let (Some(function), Some(chunk)) = (vm.get_global_value("__bxSocketClosed"), vm.current_chunk()) {
            let _ = vm.spawn_by_value(&function, vec![BxValue::new_ptr(id)], 0, chunk);
        }
    }

    /// The handlers as a struct, with a null for each one that is not set. The loops of the prelude read them from it.
    fn handlers_struct(&self, vm: &mut dyn BxVM) -> BxValue {
        let result = vm.struct_new();
        let named = [
            ("open", self.handlers.open),
            ("close", self.handlers.close),
            ("error", self.handlers.error),
            ("line", self.handlers.line),
            ("data", self.handlers.data),
            ("datagram", self.handlers.datagram),
            ("accept", self.handlers.accept),
        ];
        for (key, handler) in named {
            vm.struct_set(result, key, handler.unwrap_or_else(BxValue::new_null));
        }
        BxValue::new_ptr(result)
    }

    /// Runs a method call. Errors are classified as [`Fail`] and turned into exceptions by [`finish`].
    fn dispatch(&mut self, vm: &mut dyn BxVM, id: usize, name: &str, args: &[BxValue]) -> Res<BxValue> {
        let this = BxValue::new_ptr(id);
        let boolean = BxValue::new_bool;
        // The loops of the handlers read with `__readLine`, `__read`, `__receive` and `__accept`, which are the reads
        // without the check that keeps scripts from taking bytes away from the handlers.
        let (name, internal) = match name.strip_prefix("__") {
            Some(rest @ ("readline" | "read" | "receive" | "accept")) => (rest, true),
            _ => (name, false),
        };
        if !internal && matches!(name, "readline" | "read" | "receive" | "accept") && self.handlers.owns_input() {
            return fail(format!("{name}() cannot be used on a socket with handlers, they read it"));
        }
        match name {
            "onopen" | "onclose" | "onerror" => {
                let handler = handler_arg(vm, args)?;
                match name {
                    "onopen" => self.handlers.open = Some(handler),
                    "onclose" => self.handlers.close = Some(handler),
                    _ => self.handlers.error = Some(handler),
                }
                Ok(this)
            }
            "online" | "ondata" | "ondatagram" => {
                let handler = handler_arg(vm, args)?;
                let others = match name {
                    "online" => self.handlers.data.is_some() || self.handlers.datagram.is_some(),
                    "ondata" => self.handlers.line.is_some() || self.handlers.datagram.is_some(),
                    _ => self.handlers.line.is_some() || self.handlers.data.is_some(),
                };
                if others {
                    return fail(format!("{name}() cannot be used together with another data handler: a socket delivers lines, bytes or datagrams, not two of them"));
                }
                let ready = if self.kind == Kind::Udp { self.state != State::Closed } else { self.state == State::Connected };
                if !ready {
                    return fail(format!("{name}() needs a connected socket. Connect it first, then attach the handler."));
                }
                match name {
                    "online" => self.handlers.line = Some(handler),
                    "ondata" => self.handlers.data = Some(handler),
                    _ => self.handlers.datagram = Some(handler),
                }
                self.start_pump(vm, id, "__bxSocketPump")?;
                Ok(this)
            }
            "onaccept" => {
                self.handlers.accept = Some(handler_arg(vm, args)?);
                if self.state == State::Listening {
                    self.start_pump(vm, id, "__bxSocketAccepting")?;
                }
                Ok(this)
            }
            "__handlers" => Ok(self.handlers_struct(vm)),
            "__log" => {
                let level = vm.to_string(args.first().copied().unwrap_or_else(BxValue::new_null));
                let text = vm.to_string(args.get(1).copied().unwrap_or_else(BxValue::new_null));
                let _ = matchbox_utility::logger::write(&text, &level, matchbox_utility::logger::SOCKET_LOGGER, false);
                Ok(BxValue::new_null())
            }
            "bind" => self.bind(vm, args).map(|()| this),
            "listen" => {
                // listen( fn ) gives each client to a function; listen( [backlog] ) only listens.
                let given = args.first().filter(|value| vm.function_info(**value).is_some()).copied();
                if let Some(handler) = given {
                    self.handlers.accept = Some(handler);
                }
                self.listen(vm, if given.is_some() { &[] } else { args })?;
                if self.handlers.accept.is_some() {
                    self.start_pump(vm, id, "__bxSocketAccepting")?;
                }
                Ok(this)
            }
            "connect" => {
                let timeout = None;
                self.connect(vm, args, timeout).map(|()| this)
            }
            "timeout" => {
                self.timeout_ms = millis_arg(vm, args.first(), "timeout")?.ok_or_else(|| Fail::Socket("The argument timeout must be zero or more".to_string()))?;
                Ok(this)
            }
            "mode" => {
                self.require_kind("mode", Kind::Unix)?;
                self.require_state("mode", &[State::New, State::Bound])?;
                let text = text_arg(vm, args.first(), "mode")?;
                self.mode = Some(u32::from_str_radix(text.trim(), 8).map_err(|_| Fail::Socket(format!("The mode [{text}] is not an octal permission such as 0600")))?);
                Ok(this)
            }
            "starttls" => {
                self.start_tls(vm, args, None)?;
                Ok(this)
            }
            "accept" => {
                let timeout = millis_arg(vm, args.first(), "timeout")?;
                let peer = self.accept(timeout)?;
                let id = vm.native_object_new(Rc::new(RefCell::new(peer)));
                Ok(BxValue::new_ptr(id))
            }
            "readline" => {
                let timeout = millis_arg(vm, args.first(), "timeout")?;
                Ok(match self.read_line(timeout)? {
                    Some(line) => BxValue::new_ptr(vm.string_new(line)),
                    None => BxValue::new_null(),
                })
            }
            "read" => {
                let max = millis_arg(vm, args.first(), "maxBytes")?.ok_or_else(|| Fail::Socket("read() takes the most bytes to read".to_string()))?;
                let timeout = millis_arg(vm, args.get(1), "timeout")?;
                Ok(match self.read_bytes(max as usize, timeout)? {
                    Some(bytes) => BxValue::new_ptr(vm.bytes_new(bytes)),
                    None => BxValue::new_null(),
                })
            }
            "write" | "writeline" => {
                let data = *args.first().ok_or_else(|| Fail::Socket(format!("{name}() takes the data to write")))?;
                let mut bytes = self.bytes_of(vm, data)?;
                if name == "writeline" {
                    bytes.extend_from_slice(&self.charset.encode("\n"));
                }
                let call = if name == "write" { "write" } else { "writeLine" };
                self.write_all(call, &bytes, None)?;
                Ok(this)
            }
            "flush" => {
                self.require_stream("flush")?;
                Ok(this)
            }
            "send" => self.send(vm, args).map(|()| this),
            "receive" => {
                let max = millis_arg(vm, args.first(), "maxBytes")?;
                let timeout = millis_arg(vm, args.get(1), "timeout")?;
                let (bytes, from) = self.receive(max, timeout)?;
                let data = BxValue::new_ptr(vm.bytes_new(bytes));
                let address = address_value(vm, Some(Address::Net(from)));
                let result = vm.struct_new();
                vm.struct_set(result, "data", data);
                vm.struct_set(result, "address", address);
                Ok(BxValue::new_ptr(result))
            }
            "isopen" => Ok(boolean(self.state != State::Closed)),
            "isconnected" => Ok(boolean(self.state == State::Connected)),
            "islistening" => Ok(boolean(self.state == State::Listening)),
            "isencrypted" => Ok(boolean(self.encrypted && !self.handshaking)),
            "type" => Ok(BxValue::new_ptr(vm.string_new(self.kind.name().to_string()))),
            "address" => Ok(address_value(vm, self.local_address())),
            "remoteaddress" => {
                let remote = self.stream.as_ref().and_then(Stream::peer_addr);
                Ok(address_value(vm, remote))
            }
            "close" => {
                self.close();
                self.fire_close(vm, id);
                Ok(BxValue::new_null())
            }
            "tostring" => Ok(BxValue::new_ptr(vm.string_new(format!("{self:?}")))),
            _ => fail(format!("Socket method '{name}' not found")),
        }
    }
}

impl BxNativeObject for SocketObject {
    /// Returns null, because sockets expose their data through methods.
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    /// Ignores the assignment, because socket properties are read-only.
    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    /// Keeps the handler functions alive while the socket does.
    fn trace(&self, tracer: &mut dyn crate::types::Tracer) {
        for handler in self.handlers.all().into_iter().flatten() {
            tracer.mark(&handler);
        }
    }

    /// Runs a socket method, matched case-insensitively.
    ///
    /// The setup methods (`bind`, `listen`, `connect`, `timeout`, `mode`, `startTls`) and the write methods
    /// return the socket. A call that has to wait returns [`WOULD_BLOCK`], and the VM repeats it.
    ///
    /// # Errors
    /// Raises a `BoxSocketException` for a call in the wrong state, a failed I/O call or an unknown method, and a
    /// `BoxSocketTimeoutException` when a wait ran out.
    fn call_method(&mut self, vm: &mut dyn BxVM, id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        let lower = name.to_ascii_lowercase();
        self.fiber = vm.current_fiber_handle().unwrap_or(0);
        let outcome = self.dispatch(vm, id, &lower, args);
        if !matches!(outcome, Err(Fail::Block)) {
            self.deadlines.remove(&(call_key(&lower), self.fiber));
            // A write that ended, in success or failure, gives up its place and its progress.
            if matches!(lower.as_str(), "write" | "writeline") && self.writer == Some(self.fiber) {
                self.writer = None;
                self.written = 0;
            }
        }
        finish(vm, outcome)
    }
}

/// The deadline key of a method.
fn call_key(name: &str) -> &'static str {
    match name {
        "connect" => "connect",
        "starttls" => "startTls",
        "accept" => "accept",
        "readline" => "readLine",
        "read" => "read",
        "write" => "write",
        "writeline" => "writeLine",
        "receive" => "receive",
        "send" => "send",
        _ => "",
    }
}

/// Reads the function a handler method was given.
fn handler_arg(vm: &dyn BxVM, args: &[BxValue]) -> Res<BxValue> {
    match args.first() {
        Some(value) if vm.function_info(*value).is_some() => Ok(*value),
        _ => fail("The handler must be a function"),
    }
}

/// Implements `socketNew( type, [options] )` and `socketNew( { type, ...options } )`.
///
/// # Errors
/// Raises a `BoxSocketException` for an unknown type or option, a struct together with options, or a `tls` option on
/// a socket that is not TCP.
pub fn socket_new(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    match build(vm, args) {
        Ok(socket) => {
            let id = vm.native_object_new(Rc::new(RefCell::new(socket)));
            Ok(BxValue::new_ptr(id))
        }
        Err(message) => Err(raise(vm, "BoxSocketException", message)),
    }
}

/// Reads the arguments of `socketNew()` into a new socket.
fn build(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<SocketObject, String> {
    let first = args.first().copied().filter(|value| !value.is_null()).ok_or("socketNew() takes a type: unix, tcp or udp")?;
    let second = args.get(1).copied().filter(|value| !value.is_null());
    let (kind_name, options) = if vm.is_struct_value(first) {
        if second.is_some() {
            return Err("socketNew() takes a struct, or a type and options, not both".to_string());
        }
        (None, first)
    } else {
        (Some(vm.to_string(first)), second.unwrap_or_else(BxValue::new_null))
    };
    let mut kind_name = kind_name;
    let mut charset = Charset::Utf8;
    let mut timeout_ms = 0;
    let mut tls_value = BxValue::new_null();
    if let Some(id) = options.as_gc_id().filter(|_| vm.is_struct_value(options)) {
        let keys = vm.struct_key_array(id);
        for key in &keys {
            let value = vm.struct_get(id, key);
            match key.to_ascii_lowercase().as_str() {
                "type" if kind_name.is_none() => kind_name = Some(vm.to_string(value)),
                "type" => return Err("The option type belongs to the first argument".to_string()),
                "tls" => tls_value = value,
                "charset" if !value.is_null() => {
                    let name = vm.to_string(value);
                    charset = Charset::from_name(&name).ok_or_else(|| format!("The charset [{name}] is not supported"))?;
                }
                "timeout" if !value.is_null() => {
                    timeout_ms = match number_of(vm, value) {
                        Some(number) if number >= 0.0 => number as u64,
                        _ => return Err("The option timeout must be zero or more".to_string()),
                    };
                }
                "charset" | "timeout" => {}
                _ => {
                    return Err(format!(
                        "Unknown socket option [{key}]. Valid options are: {}",
                        OPTION_KEYS.join(", ")
                    ));
                }
            }
        }
    } else if !options.is_null() {
        return Err("The options of socketNew() must be a struct".to_string());
    }
    let kind = match kind_name.as_deref().map(|name| name.trim().to_ascii_lowercase()).as_deref() {
        Some("unix") => Kind::Unix,
        Some("tcp") => Kind::Tcp,
        Some("udp") => Kind::Udp,
        Some(other) => return Err(format!("Unknown socket type [{other}]. Valid types are: unix, tcp, udp")),
        None => return Err("socketNew() takes a type: unix, tcp or udp".to_string()),
    };
    let tls = TlsOptions::from_value(vm, tls_value)?;
    if tls.is_some() && kind != Kind::Tcp {
        return Err(format!("The tls option is only for tcp sockets, not {}", kind.name()));
    }
    Ok(SocketObject::new(kind, charset, timeout_ms, tls))
}
