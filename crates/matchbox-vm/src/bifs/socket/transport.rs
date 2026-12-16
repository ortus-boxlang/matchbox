//! The byte streams and listeners behind a socket object.
//!
//! Every handle here is non-blocking. A call that cannot finish returns [`io::ErrorKind::WouldBlock`], and the
//! socket object turns that into a retry (see [`crate::types::WOULD_BLOCK`]), so one fiber waiting on a socket
//! never stops the others.

use rustls::{ClientConnection, ServerConnection, StreamOwned};
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

/// Where a socket is, for `address()` and `remoteAddress()`.
#[derive(Debug, Clone)]
pub(super) enum Address {
    /// A host and port.
    Net(SocketAddr),
    /// A unix socket path, `None` for an unnamed one.
    Path(Option<String>),
}

/// A connected, non-blocking byte stream, plain or encrypted.
pub(super) enum Stream {
    /// A TCP connection.
    Tcp(TcpStream),
    /// A unix domain connection.
    #[cfg(unix)]
    Unix(UnixStream),
    /// A TCP connection where this side is the TLS client.
    TlsClient(Box<StreamOwned<ClientConnection, TcpStream>>),
    /// A TCP connection where this side is the TLS server.
    TlsServer(Box<StreamOwned<ServerConnection, TcpStream>>),
}

impl Stream {
    /// Takes the plain TCP connection out of a stream, for layering TLS on top.
    ///
    /// Returns the stream back when it is not a plain TCP connection.
    pub(super) fn into_tcp(self) -> Result<TcpStream, Stream> {
        match self {
            Stream::Tcp(tcp) => Ok(tcp),
            other => Err(other),
        }
    }

    /// Moves the TLS handshake forward.
    ///
    /// Returns `Ok(true)` when the handshake is finished (or there is none), `Ok(false)` when it waits for the
    /// network.
    ///
    /// # Errors
    /// Returns the I/O error when the handshake fails.
    pub(super) fn handshake_step(&mut self) -> io::Result<bool> {
        macro_rules! drive {
            ($stream:expr) => {{
                let stream = &mut **$stream;
                while stream.conn.is_handshaking() {
                    match stream.conn.complete_io(&mut stream.sock) {
                        Ok(_) => {}
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                        Err(error) => return Err(error),
                    }
                }
                // Send what the handshake left to write (TLS 1.3 session tickets, the finished message).
                while stream.conn.wants_write() {
                    match stream.conn.write_tls(&mut stream.sock) {
                        Ok(_) => {}
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                        Err(error) => return Err(error),
                    }
                }
                Ok(true)
            }};
        }
        match self {
            Stream::TlsClient(stream) => drive!(stream),
            Stream::TlsServer(stream) => drive!(stream),
            _ => Ok(true),
        }
    }

    /// True while a TLS handshake has not finished.
    pub(super) fn is_handshaking(&self) -> bool {
        match self {
            Stream::TlsClient(stream) => stream.conn.is_handshaking(),
            Stream::TlsServer(stream) => stream.conn.is_handshaking(),
            _ => false,
        }
    }

    /// The local address of the connection.
    pub(super) fn local_addr(&self) -> Option<Address> {
        match self {
            Stream::Tcp(tcp) => tcp.local_addr().ok().map(Address::Net),
            #[cfg(unix)]
            Stream::Unix(unix) => unix.local_addr().ok().map(|addr| Address::Path(path_of(&addr))),
            Stream::TlsClient(stream) => stream.sock.local_addr().ok().map(Address::Net),
            Stream::TlsServer(stream) => stream.sock.local_addr().ok().map(Address::Net),
        }
    }

    /// The address of the other end.
    pub(super) fn peer_addr(&self) -> Option<Address> {
        match self {
            Stream::Tcp(tcp) => tcp.peer_addr().ok().map(Address::Net),
            #[cfg(unix)]
            Stream::Unix(unix) => unix.peer_addr().ok().map(|addr| Address::Path(path_of(&addr))),
            Stream::TlsClient(stream) => stream.sock.peer_addr().ok().map(Address::Net),
            Stream::TlsServer(stream) => stream.sock.peer_addr().ok().map(Address::Net),
        }
    }

    /// Ends the connection: sends the TLS close notice when encrypted, then shuts both directions down.
    ///
    /// Errors are ignored, because the peer may be gone already.
    pub(super) fn close(&mut self) {
        match self {
            Stream::Tcp(tcp) => {
                let _ = tcp.shutdown(Shutdown::Both);
            }
            #[cfg(unix)]
            Stream::Unix(unix) => {
                let _ = unix.shutdown(Shutdown::Both);
            }
            Stream::TlsClient(stream) => {
                stream.conn.send_close_notify();
                let _ = stream.conn.complete_io(&mut stream.sock);
                let _ = stream.sock.shutdown(Shutdown::Both);
            }
            Stream::TlsServer(stream) => {
                stream.conn.send_close_notify();
                let _ = stream.conn.complete_io(&mut stream.sock);
                let _ = stream.sock.shutdown(Shutdown::Both);
            }
        }
    }
}

impl Read for Stream {
    /// Reads from the underlying stream.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Tcp(tcp) => tcp.read(buf),
            #[cfg(unix)]
            Stream::Unix(unix) => unix.read(buf),
            Stream::TlsClient(stream) => stream.read(buf),
            Stream::TlsServer(stream) => stream.read(buf),
        }
    }
}

impl Write for Stream {
    /// Writes to the underlying stream.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Tcp(tcp) => tcp.write(buf),
            #[cfg(unix)]
            Stream::Unix(unix) => unix.write(buf),
            Stream::TlsClient(stream) => stream.write(buf),
            Stream::TlsServer(stream) => stream.write(buf),
        }
    }

    /// Flushes buffered output, which matters for TLS.
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Tcp(tcp) => tcp.flush(),
            #[cfg(unix)]
            Stream::Unix(unix) => unix.flush(),
            Stream::TlsClient(stream) => stream.flush(),
            Stream::TlsServer(stream) => stream.flush(),
        }
    }
}

/// A listening socket that hands out [`Stream`]s.
pub(super) enum Listener {
    /// A TCP listener.
    Tcp(TcpListener),
    /// A unix domain listener and the path of its socket file.
    #[cfg(unix)]
    Unix(UnixListener, String),
}

impl Listener {
    /// Accepts one pending connection.
    ///
    /// # Errors
    /// Returns [`io::ErrorKind::WouldBlock`] when nobody is waiting.
    pub(super) fn accept(&self) -> io::Result<Stream> {
        match self {
            Listener::Tcp(listener) => {
                let (stream, _) = listener.accept()?;
                stream.set_nonblocking(true)?;
                let _ = stream.set_nodelay(true);
                Ok(Stream::Tcp(stream))
            }
            #[cfg(unix)]
            Listener::Unix(listener, _) => {
                let (stream, _) = listener.accept()?;
                stream.set_nonblocking(true)?;
                Ok(Stream::Unix(stream))
            }
        }
    }

    /// The address the listener is bound to.
    pub(super) fn local_addr(&self) -> Option<Address> {
        match self {
            Listener::Tcp(listener) => listener.local_addr().ok().map(Address::Net),
            #[cfg(unix)]
            Listener::Unix(_, path) => Some(Address::Path(Some(path.clone()))),
        }
    }

    /// Stops listening. A unix listener also removes its socket file.
    pub(super) fn close(self) {
        #[cfg(unix)]
        if let Listener::Unix(_, path) = &self {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The path of a unix socket address, `None` when it has none.
#[cfg(unix)]
fn path_of(addr: &std::os::unix::net::SocketAddr) -> Option<String> {
    addr.as_pathname().map(|path| path.to_string_lossy().into_owned())
}
