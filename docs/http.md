# HTTP Requests

`http()` is BoxLang's fluent HTTP client. It is built in when MatchBox is built with the `bif-http` feature (on by default) and works in native binaries, the CLI and the browser. Requests run in process; no curl executable or shell is needed.

```boxlang
result = http( "https://api.example.com/data" ).send();
println( result.statusCode & " " & result.fileContent );

// POST a JSON body with a header and a request timeout in seconds
result = http( "https://api.example.com/data" )
    .post()
    .header( "Accept", "application/json" )
    .jsonBody( '{"name":"MatchBox"}' )
    .timeout( 30 )
    .send();

// Throw for 4xx and 5xx responses
result = http( "https://api.example.com/data" ).throwOnError( true ).send();
```

The API follows BoxLang's `http()` BIF and its `BoxHttpRequest`: the same arguments, chained methods, callbacks and result struct. [Differences from BoxLang](differences-from-boxlang.md#http-client-api) lists what MatchBox does not do the same way.

## `http()`

```boxlang
http( url, [connectionTimeout = 15], [redirect = true], [httpVersion = "HTTP/2"],
      [proxyServer], [proxyPort], [proxyUser], [proxyPassword], [clientCert], [clientCertPassword] )
```

| Argument | Meaning |
| :--- | :--- |
| `url` | The URL to send the request to. Required. |
| `connectionTimeout` | Seconds to wait for the connection, including DNS and TLS. |
| `redirect` | Whether redirects are followed. As in Java's `NORMAL` policy, a redirect from HTTPS to HTTP is not followed, and at most five redirects are. With `false` the 3xx response is returned. |
| `httpVersion` | `HTTP/2` (negotiated where the server supports it) or `HTTP/1.1`. |
| `proxyServer`, `proxyPort` | A proxy for every request of this client. Each requires the other. |
| `proxyUser`, `proxyPassword` | Proxy credentials. Each requires the other. |
| `clientCert`, `clientCertPassword` | A PKCS12 client certificate and its password. |

`http()` returns a request. Requests with the same connection settings share a pooled client, with its connections and statistics.

`http()` no longer takes a struct of options. `http( { url: ... } )` fails with a message that points to the chained calls; see [Moving from the struct form](#moving-from-the-struct-form).

## Building the request

Every method returns the request, so calls chain.

| Method | What it does |
| :--- | :--- |
| `get()`, `post()`, `put()`, `delete()`, `patch()`, `head()`, `options()`, `trace()` | Sets the method. |
| `fetch()` | Same as `get()`. |
| `method( name )` | Any method, upper-cased. |
| `url( url )`, `port( port )` | Replaces the URL, or only its port. |
| `httpVersion( version )`, `http1()`, `http2()` | The HTTP version of this request. |
| `timeout( seconds )` | How long to wait for the response headers; `0` (the default) waits forever. For a binary or Server-Sent Events stream it is the longest wait between received bytes. |
| `header( name, value )` | Sets a header, replacing an earlier one of the same name. `Connection`, `Content-Length`, `Expect`, `Host` and `Upgrade` are dropped, as in BoxLang. |
| `userAgent( text )` | The `User-Agent`; `BoxLang-HttpClient/1.0` by default. |
| `charset( name )` | The charset of the request and of text responses that name none; `UTF-8` by default. An unknown charset fails. |
| `body( value )` | The body: text or binary. |
| `jsonBody( text )`, `xmlBody( text )` | The body with `Content-Type: application/json; charset=utf-8` or `application/xml; charset=<charset>`. |
| `urlParam( name, value, [encoded = true] )` | Adds a query parameter, URL-encoded unless `encoded` is false. |
| `formField( name, value, [encoded = true] )` | Adds a form field: the body becomes `application/x-www-form-urlencoded`, or a multipart part when there are files. |
| `cookie( name, value )` | Adds a `Cookie` header with the value URL-encoded. |
| `file( name, path, [mimeType] )` | Uploads a file as `multipart/form-data`. The path is expanded like `expandPath()`; the MIME type comes from the extension when not given. |
| `multipart( boolean )` | Marks the request as multipart. Files make it multipart on their own. |
| `params( array )` | Replaces the params with an array of structs (`type`, `name`, `value`, `encoded`, `file`, `mimetype`), as `inspect().params` shows them. The types are `header`, `body`, `xml`, `cgi`, `file`, `url`, `formfield` and `cookie`. |
| `withBasicAuth( user, password )` | Basic authentication. |
| `withNTLMAuth( user, password, domain, workstation )` | NTLMv2 authentication. Forces HTTP/1.1. |
| `authType( type )` | `BASIC` or `NTLM`. |
| `debug( boolean )` | Kept and shown by `inspect()`. |
| `when( condition, fn )` | Calls `fn( request )` when the condition is true. |
| `ifNull( value, fn )`, `ifNotNull( value, fn )` | Calls `fn( request )` when the value is null, or not null. |

Only one body is allowed: a second `body()`, or a body together with form fields or files, fails when the request is sent.

## Reading the response

| Method | What it does |
| :--- | :--- |
| `throwOnError( boolean )` | A final status of 400 or more throws `HTTP request failed with status code [N]`, with the body as `detail` and the request struct as `extendedInfo`. |
| `asBinary()` | The file content is always binary. |
| `asBinaryNever()` | A binary response throws instead. |
| `asText()`, `asJSON()`, `asXML()` | `send()` returns the file content, the file content deserialized from JSON, or an XML document. |
| `transform( fn )` | `send()` returns what `fn( result )` returns. |
| `outputDirectory( path )` | Saves the response in this folder, named by `outputFile`, the `filename` of `Content-Disposition`, or the last part of the URL. |
| `outputFile( name )` | The file name for `outputDirectory`. On its own it saves nothing, as in BoxLang. |

A response is binary when `asBinary()` is set or its content type is binary (not `text/*` or `message/*`, and not JSON, XML, JavaScript or plain text). Text is decoded with the charset of the `Content-Type`, or the request charset. `gzip` and `deflate` bodies are decoded.

## Sending

| Method | What it does |
| :--- | :--- |
| `send()` | Sends the request and returns the result struct, or what the transformer returns. It waits without blocking other threads and fibers. |
| `sendAsync()` | Runs `send()` on its own fiber and returns its future. |
| `inspect()` | The request as it would be sent: method, URL, params, flags, `requestID`. The user name shows as `****`. |
| `getHttpResult()` | The result struct of the last send. |
| `hasError()`, `wasSuccessful()` | Whether the last send failed. |
| `getException()`, `getErrorMessage()` | The exception and message of the last failure. |
| `ifSuccessful( fn )` | Calls `fn( result )` when the last send succeeded. |
| `ifFailed( fn )` | Calls `fn( exception, result )` when it failed. |

## The result

| Key | Value |
| :--- | :--- |
| `statusCode`, `status_code` | The status, a number. |
| `statusText`, `status_text` | BoxLang's reason phrase for the status. |
| `fileContent` | The body: text, or binary. `Request Timeout` for a 408. |
| `responseHeader` | The headers: a single value as text, repeated values as an array. Also `HTTP_Version`, `status_code` and `explanation`. |
| `header` | The status line and every header, sorted by name, in one string. |
| `HTTP_Version` | `HTTP/1.1` or `HTTP/2`. |
| `mimetype`, `charset` | From the `Content-Type`. |
| `text` | Whether BoxLang treats the response as text. |
| `cookies` | A query of the `Set-Cookie` headers: `name`, `value`, `path`, `domain`, `expires`, `secure`, `httpOnly`, `samesite`. |
| `errorDetail` | Why the request failed, or empty. |
| `executionTime` | Milliseconds. |
| `requestID`, `userAgent`, `startTime` | The request's id, user agent and start time. |
| `request` | The request as sent: `charset`, `headers`, `httpVersion`, `method`, `multipart`, `timeout`, `URL`. |
| `stream`, `sse` | Whether the response was streamed, and read as Server-Sent Events. |
| `retryCount` | How many retries happened. |
| `certificate` | With `certInfo()` only: `{ sha256 }` of the server certificate. |

A streamed response adds `streamCompleted`, `streamContentTruncated`, `chunkCount`, `totalBytes` or `totalEvents`.

A request that fails is not thrown by default; the result says what happened:

| Failure | `statusCode` | `errorDetail` |
| :--- | :--- | :--- |
| No headers within `timeout` | 408 | `The request timed out after N second(s)` |
| Could not connect | 502 | `Unknown host: <host>: Name or service not known.` (BoxLang reports every connection failure this way) |
| TLS, I/O or other failure | 500 | The Java class name BoxLang shows and the message, such as `javax.net.ssl.SSLHandshakeException: ...` |

`onError( fn )` is called with the exception and the result.

## Retries

```boxlang
// Retry up to 3 times, waiting 1 second, on 408, 429, 502, 503 and 504
result = http( url ).withRetry( 3 ).send();

result = http( url )
    .withRetry( { times : 5, delay : 2, backoff : "exponential", maxDelay : 30, on : [ 429, 503 ] } )
    .withRetryWhen( ( httpResult ) => httpResult.fileContent contains "try again" )
    .onRetry( ( attempt, httpResult, waitSeconds ) => println( "Retry #attempt# in #waitSeconds#s" ) )
    .send();
```

`withRetryDelay( seconds )`, `withRetryOn( codes )` (an array, a list or one code), `withRetryBackoff( "fixed" | "exponential" )`, `withRetryMaxDelay( seconds )`, `withRetryWhen( fn )` and `onRetry( fn )` set one option each; the last call wins. A `Retry-After` header sets the wait, and when it asks for more than `maxDelay` (60 by default) retrying stops. `onError` and `onComplete` run for the final attempt only. Once a chunk callback has run, the request is not retried.

## Streaming

```boxlang
// Lines of a text response
http( url ).onChunk( ( chunkNumber, line, totalBytes, httpResult, httpClient, rawResponse ) => println( line ) ).send();

// Server-Sent Events: detected from text/event-stream, or forced with sse( true ). Return false to stop.
http( url ).sse( true ).onChunk( ( event, lastEventId, httpResult, httpClient, rawResponse ) => {
    if ( event.data == "[DONE]" ) return false;
    println( event.data );
} ).send();

// Raw bytes as they arrive. Return false to stop; info has chunkNumber, totalBytes, result, httpClient and,
// on the first chunk, headers.
result = http( url ).timeout( 30 ).onBinaryChunk( ( bytes, info ) => out.write( bytes ) ).send();
```

`fileContent` keeps at most `maxStreamingContentLength( characters )` (1 MB by default) of a streamed text response; callbacks still get all of it. A binary or event stream that answers with a status outside 2xx never reaches the chunk callback: `onError` gets `HTTP <status>: <body>`. A callback that throws ends the stream and is reported through `onError`.

## Callbacks and events

| Callback | Arguments |
| :--- | :--- |
| `onRequestStart( fn )` | Named: `result`, `httpClient`, `httpRequest`. |
| `onComplete( fn )` | `result`, `response`, `httpClient`, and the chunk or event count (0 when buffered). |
| `onError( fn )` | `exception`, `result`. |

BoxLang passes Java objects where MatchBox passes its own objects with the same methods:

- `httpClient` answers `getStatistics()` (with `clientKey`, `httpVersion`, `followRedirects`, `observedHosts`, the request counts and timings), `getTotalRequests()` and the other statistics getters, `resetStatistics()`, `getCreatedAt()`, `getLastUsedTimestamp()` and `newRequest( url )`.
- `httpRequest` answers `uri()`, `method()`, `headers()`, `version()` and `timeout()`.
- `response` and `rawResponse` answer `statusCode()`, `headers()`, `version()`, `uri()`, `request()` and `body()` (the bytes of a buffered response).

Interceptors hear `onHTTPRequest` (`result`, `httpClient`, `httpRequest`), `onHTTPRawResponse` (`result`, `response`, `httpClient`, `httpRequest`), `onHTTPResponse` (`result`, `response`, `httpClient`, `chunkCount`) and `onHTTPError` (`result`, `httpClient`).

## MatchBox-only options

| Method | What it does |
| :--- | :--- |
| `noProxy()` | Ignores the system and environment proxies for this request. |
| `ipv4Only()` | Connects over IPv4 only, redirects included. |
| `certInfo()` | Accepts any server certificate and adds `certificate.sha256` to the result, so a person can check the fingerprint before trusting it. It needs an `https` URL and cannot be combined with params, a body, credentials, `outputDirectory()` or `trustCertificate()`, because the server is not verified. |
| `trustCertificate( sha256 )` | Accepts exactly the server certificate with this SHA-256 (64 hex digits, colons allowed), such as a self-signed one. The handshake signature is still checked; the chain and host name are not. |

## In the browser

In a `--target js` build `http()` uses `fetch`, with the same API and result. Streaming works. What `fetch` cannot do fails with a message that says so: `redirect = false`, proxies, `clientCert`, a `connectionTimeout` other than the default, `httpVersion( "HTTP/1.1" )`, `withNTLMAuth()`, `noProxy()`, `ipv4Only()`, `certInfo()`, `trustCertificate()`, `file()`, `outputDirectory()`, `userAgent()`, `cookie()`, headers browsers forbid (such as `Cookie`, `Host` or `Referer`) and the `TRACE` method. The browser's rules also apply: the server must allow the request with CORS, `responseHeader` lists only the headers CORS exposes, and `Set-Cookie` is never visible, so `cookies` is empty. `HTTP_Version` is empty, because `fetch` does not report the protocol.

A WASI build (`--target wasi`) has no network access: `send()` fails with a message that says so.

## Moving from the struct form

| Before | Now |
| :--- | :--- |
| `http( { url: u } ).get()` and `jsonDeserialize()` | `http( u ).send()` returns the result struct |
| `method: "POST"` | `.post()` or `.method( "POST" )` |
| `headers: { A: "b" }` | `.header( "A", "b" )` |
| `body: text` | `.body( text )` |
| `timeout: 10` | `.timeout( 10 )` (seconds until the headers arrive) |
| `connectionTimeout: 2` | `http( u, 2 )` |
| `redirect: false` | `http( u, 15, false )` or `http( url = u, redirect = false )` |
| `path: file` | `.outputDirectory( folder ).outputFile( name )` |
| `noProxy`, `ipv4Only`, `certInfo`, `trustCertificate` | `.noProxy()`, `.ipv4Only()`, `.certInfo()`, `.trustCertificate( sha256 )` |
| `response.status`, `response.body`, `response.headers` | `result.statusCode`, `result.fileContent`, `result.responseHeader` |
| A failed request threw | It returns a result with `statusCode` 408, 502 or 500 and `errorDetail`; use `throwOnError( true )` to throw for 4xx and 5xx |
