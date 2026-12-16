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

## Handlers

A socket can call functions instead of waiting. Handlers run on a fiber of their own, one call at a time and in order for each socket, so while a handler runs only that socket waits.

```boxlang
// a server: the function runs once for each client
listener = socketNew( "tcp" ).bind( "127.0.0.1", 8080 ).listen( ( client ) => {
    client.onLine( ( line, socket ) => socket.writeLine( "echo: " & line ) );
} );

// a device: lines it sends on its own
device = socketNew( "tcp" ).connect( "10.0.0.7", 9100 );
device.onError( ( error, socket ) => println( error.message ) )
      .onClose( ( socket ) => println( "device closed" ) )
      .onLine( ( line, socket ) => handle( line ) );
```

| Method | Runs |
| :--- | :--- |
| `listen( fn )`, `onAccept( fn )` | For each client of a listening socket, with the client. |
| `onOpen( fn )` | Once, when the loop starts, with the socket. |
| `onLine( fn )`, `onData( fn )`, `onDatagram( fn )` | For each line (string), chunk (binary) or datagram (`{ data, address }`), with the socket as the second argument. |
| `onError( fn )` | For an error in a handler or in the socket, with the error and the socket. |
| `onClose( fn )` | Once, when the socket closes, however it ends. |

- Attaching `onLine`, `onData` or `onDatagram` to a connected socket starts the loop, so attach `onOpen`, `onError` and `onClose` first. A socket delivers lines, bytes or datagrams, not two of them.
- A socket with handlers does not allow `readLine()`, `read()`, `receive()` or `accept()`. `write()` and `send()` still work, also from inside a handler.
- A handler's return value is ignored. To answer, call `write()` or `send()`.
- An error in a handler goes to `onError`, and reading goes on. Without `onError` the error is logged and the socket is closed. A failed read ends the loop.
- Everything is logged to `socket.log`.
- Handlers of different sockets run at the same time, so lock shared variables with a `lock`.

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
