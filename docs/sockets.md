# Sockets

`socketNew()` gives unix, TCP and UDP sockets one fluent API, with TLS for TCP. The BoxLang JVM has the same function and the same behavior, so a script runs on both. The conformance scripts in `tests/socket_conformance` run on both runtimes.

```boxlang
// a server: one line in, one line out
listener = socketNew( "tcp" ).bind( "127.0.0.1", 8080 ).listen();
client = listener.accept( 5000 );
client.writeLine( "echo: " & client.readLine( 5000 ) );
client.close();
listener.close();
```

```boxlang
// a client over TLS, trusting your own certificate authority
secure = socketNew( "tcp", { tls: { trust: "ca.pem" } } ).connect( "example.internal", 8443 );
secure.writeLine( "hello" );
println( secure.readLine( 5000 ) );
secure.close();
```

## Create a socket

`socketNew( type, [options] )` or `socketNew( { type: ..., ...options } )`.

| Option | Meaning |
| :--- | :--- |
| `type` | `unix`, `tcp` or `udp`. |
| `tls` | `tcp` only: `true`, or a struct with `verify`, `trust`, `clientCert`, `clientCertPassword`, `serverName` and `clientAuth`. |
| `charset` | The charset of text reads and writes. Default `UTF-8`. |
| `timeout` | The default wait of a call in milliseconds. `0` waits for ever. |

An unknown option throws a `BoxSocketException`.

## Methods

| Method | What it does |
| :--- | :--- |
| `bind( path )`, `bind( [host], port )` | Sets the address. Port `0` picks a free port. |
| `listen( [backlog] )` | Starts a stream server. |
| `connect( path )`, `connect( host, port )` | Connects a stream client. |
| `accept( [timeoutMs] )` | Waits for a client and returns its socket. |
| `readLine( [timeoutMs] )` | Reads a line, `null` at the end of the stream. |
| `read( maxBytes, [timeoutMs] )` | Reads up to `maxBytes` as binary, `null` at the end of the stream. |
| `write( data )`, `writeLine( text )` | Writes a string or binary. |
| `send( data, host, port )`, `receive( [maxBytes], [timeoutMs] )` | UDP. `receive()` returns `{ data, address: { host, port } }`. |
| `startTls( [options] )` | Upgrades a connected TCP socket to TLS. |
| `timeout( ms )`, `mode( "0600" )` | Setup calls. `mode()` sets the permissions of a unix socket file. |
| `isOpen()`, `isConnected()`, `isListening()`, `isEncrypted()`, `type()`, `address()`, `remoteAddress()` | State. |
| `close()` | Closes the socket and ends a call that waits on it in another thread. |

Setup calls and writes return the socket, so calls chain. A call in the wrong state throws a `BoxSocketException`, and a wait that ran out throws a `BoxSocketTimeoutException`.

## How it runs in MatchBox

MatchBox runs every fiber on one OS thread. Sockets are non-blocking, and a call that has to wait lets the other fibers (`thread`, `asyncRun()`, scheduled tasks) run, so only the calling fiber waits. A waiting call polls about once a millisecond.

A script can only call these methods from the VM's own method call. Calling a socket method from Rust code through `native_object_call_method` returns the retry marker `WOULD_BLOCK` instead of waiting.

## TLS

- A client checks the certificate chain and the host name (or the IP address for an IP host). `serverName` changes the name that is checked and sent as SNI.
- Roots: the system store, or the bundled Mozilla roots when the system has none, plus the PEM file named by `trust`.
- `verify: false` accepts any certificate. Use it only for tests.
- A server needs `clientCert`, a PKCS12 file with its certificate and private key. `clientAuth: "required"` also asks for a client certificate signed by an authority in `trust`.
- TLS 1.2 and 1.3.

## Platforms

- Unix sockets work on Linux and macOS. On Windows they throw a `BoxSocketException`.
- Sockets are not available in WebAssembly and ESP32 builds.
- The feature is `bif-socket` (on by default). It uses `rustls`, `socket2` and `p12-keystore`.
