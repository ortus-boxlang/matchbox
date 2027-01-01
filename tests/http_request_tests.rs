//! `http()` against local servers: every chained method of the request builder, the result struct, failures,
//! retries, streaming, callbacks, interceptor events, NTLM, proxies and the MatchBox-only TLS options.
//! No test reaches the network beyond the loopback interface.

#![cfg(all(feature = "bif-http", not(target_arch = "wasm32")))]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// One request the test server received.
#[derive(Debug, Clone)]
struct Request {
    /// The method.
    method: String,
    /// The target, with the query.
    target: String,
    /// The headers, names lowercase.
    headers: Vec<(String, String)>,
    /// The body.
    body: Vec<u8>,
}

impl Request {
    /// The first value of a header.
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    /// Every value of a header.
    fn headers_named(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(key, _)| key == name).map(|(_, value)| value.as_str()).collect()
    }

    /// The body as text.
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Reads one request from `socket`, or `None` when the client closed it first.
fn read_request(socket: &mut TcpStream) -> Option<Request> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        if socket.read(&mut byte).ok()? == 0 {
            return None;
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let target = first.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    socket.read_exact(&mut body).ok()?;
    Some(Request { method, target, headers, body })
}

/// A complete response with `Connection: close`.
fn response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

/// A test server: answers every connection with `respond` until the test ends, and records the requests.
struct Server {
    /// Its address.
    address: SocketAddr,
    /// The requests received, in order.
    requests: Arc<Mutex<Vec<Request>>>,
}

impl Server {
    /// Starts a server on a free loopback port. `respond` gets the request and the socket, and writes the answer.
    fn start(respond: impl Fn(&Request, &mut TcpStream) + Send + Sync + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let respond = Arc::new(respond);
        thread::spawn(move || {
            for connection in listener.incoming() {
                let Ok(mut socket) = connection else { continue };
                let respond = Arc::clone(&respond);
                let recorded = Arc::clone(&recorded);
                thread::spawn(move || {
                    socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                    if let Some(request) = read_request(&mut socket) {
                        recorded.lock().unwrap().push(request.clone());
                        respond(&request, &mut socket);
                    }
                });
            }
        });
        Server { address, requests }
    }

    /// The base URL.
    fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// The requests received so far.
    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

/// Removes the proxy variables, so the tests connect directly unless they set one.
fn clear_proxies(command: &mut Command) {
    for key in
        ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "all_proxy", "no_proxy"]
    {
        command.env_remove(key);
    }
}

/// Runs a script with MatchBox and returns its output.
fn run(source: &str, environment: &[(&str, String)]) -> Output {
    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("http_test.bxs");
    std::fs::write(&script, source).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_matchbox"));
    command.arg(&script).current_dir(directory.path());
    clear_proxies(&mut command);
    for (key, value) in environment {
        command.env(key, value);
    }
    command.output().unwrap()
}

/// Asserts the run succeeded and returns its standard output.
fn assert_success(output: Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    stdout
}

/// Runs `script` with `BASE` set to the server URL and the helper `check( condition, message )`, and asserts success.
fn check(server: &Server, script: &str) -> String {
    let source = format!(
        "BASE = \"{}\";\nfunction check( condition, message ) {{ if ( !condition ) throw( message ); }}\n{script}",
        server.url()
    );
    assert_success(run(&source, &[]))
}

/// A server that answers every request with a JSON echo of it.
fn echo_server() -> Server {
    Server::start(|request, socket| {
        let headers: Vec<String> =
            request.headers.iter().map(|(name, value)| format!("\"{name}\":\"{}\"", value.replace('"', "'"))).collect();
        let body = format!(
            "{{\"method\":\"{}\",\"target\":\"{}\",\"headers\":{{{}}},\"body\":\"{}\"}}",
            request.method,
            request.target,
            headers.join(","),
            request.text().replace('\\', "\\\\").replace('"', "\\\"").replace("\r\n", "\\r\\n").replace('\n', "\\n")
        );
        let _ = socket.write_all(&response("200 OK", &[("Content-Type", "application/json")], body.as_bytes()));
    })
}

#[test]
fn the_struct_form_fails_with_a_pointer_to_the_new_api() {
    let out = assert_success(run(
        r#"
        try { http( { url: "http://127.0.0.1:1/" } ); println( "no error" ); }
        catch ( any e ) { println( e.message ); }
        try { http(); } catch ( any e ) { println( "missing: " & e.message ); }
    "#,
        &[],
    ));
    assert!(out.contains("http() no longer takes a struct of options"), "{out}");
    assert!(out.contains("http( url ).method("), "{out}");
    assert!(out.contains("missing: "), "{out}");
}

#[test]
fn every_builder_method_is_reflected_by_inspect() {
    let server = echo_server();
    check(
        &server,
        r#"
        req = http( BASE & "/x" );
        i = req.inspect();
        check( i.method == "GET" && i.httpVersion == "HTTP/2" && i.charset == "UTF-8", "defaults" );
        check( i.userAgent == "BoxLang-HttpClient/1.0" && i.authType == "BASIC" && i.timeout == 0, "default agent" );
        check( !i.throwOnError && !i.isBinaryRequest && !i.isBinaryNever && !i.multipart && !i.sse, "default flags" );
        check( isNull( i.port ) && isNull( i.username ) && isNull( i.outputDirectory ) && len( i.requestID ) == 36, "default nulls" );
        check( structCount( req.getHttpResult() ) == 0, "empty result before send" );
        for ( m in [ "get", "post", "put", "delete", "patch", "head", "options", "trace" ] ) {
            check( invoke( req, m ).inspect().method == uCase( m ), m );
        }
        check( req.fetch().inspect().method == "GET", "fetch" );
        check( req.method( "propfind" ).inspect().method == "PROPFIND", "method" );
        req.url( BASE & "/y" ).port( 8080 ).timeout( 5 ).userAgent( "agent" ).charset( "ISO-8859-1" ).debug( true )
            .throwOnError( true ).asBinary().asBinaryNever().multipart( true ).sse( true )
            .outputDirectory( "out" ).outputFile( "f.txt" ).authType( "ntlm" );
        i = req.inspect();
        check( i.URL == BASE & "/y" && i.port == 8080 && i.timeout == 5 && i.userAgent == "agent", "setters" );
        check( i.charset == "ISO-8859-1" && i.throwOnError && i.isBinaryRequest && i.isBinaryNever, "flags" );
        check( i.multipart && i.sse && i.outputDirectory == "out" && i.outputFile == "f.txt" && i.authType == "NTLM", "more" );
        check( req.http1().inspect().httpVersion == "HTTP/1.1", "http1" );
        check( req.http2().inspect().httpVersion == "HTTP/2", "http2" );
        check( req.httpVersion( "HTTP/1.1" ).inspect().httpVersion == "HTTP/1.1", "httpVersion" );
        check( req.withBasicAuth( "u", "p" ).inspect().username == "****", "basic auth masked" );
        n = http( BASE ).withNTLMAuth( "u", "p", "D", "W" ).inspect();
        check( n.authType == "NTLM" && n.httpVersion == "HTTP/1.1", "ntlm forces HTTP/1.1" );

        p = http( BASE ).header( "X-A", "1" ).body( "b" ).urlParam( "q", "v" ).urlParam( "r", "a b", false )
            .formField( "f", "v" ).formField( "g", "w", false ).cookie( "c", "v" ).file( "up", "a.txt", "text/plain" )
            .jsonBody( "{}" ).xmlBody( "<a/>" ).inspect().params;
        types = p.map( ( x ) => x.type ).toList();
        check( types == "header,body,url,url,formfield,formfield,cookie,file,header,body,header,body", "param types " & types );
        check( p[ 3 ].encoded == true && p[ 4 ].encoded == false && !structKeyExists( p[ 5 ], "encoded" ) && p[ 6 ].encoded == false, "encoded" );
        check( p[ 8 ].file == "a.txt" && p[ 8 ].mimetype == "text/plain", "file param" );
        check( p[ 9 ].value == "application/json; charset=utf-8" && p[ 11 ].value == "application/xml; charset=UTF-8", "body types" );
        check( http( BASE ).file( "up", "a.txt" ).inspect().multipart, "file sets multipart" );
        own = [ { type : "header", name : "X-Own", value : "yes" } ];
        check( http( BASE ).params( own ).inspect().params[ 1 ].name == "X-Own", "params()" );

        function fails( f ) { try { f(); return ""; } catch ( any e ) { return e.message; } }
        check( fails( () => http( BASE ).charset( "nope-charset" ) ) contains "Invalid or unsupported charset", "charset" );
        check( fails( () => http( BASE ).maxStreamingContentLength( 0 ) ) contains "greater than zero", "max length" );
        check( fails( () => http( BASE ).context( {} ) ) contains "context() is not supported", "context" );
        check( fails( () => http( BASE ).transform( "x" ) ) == "Transformer must be a Function", "transform" );
        check( fails( () => http( BASE ).trustCertificate( "abc" ) ) contains "64 hex digits", "fingerprint" );
        check( fails( () => http( BASE ).bogus() ) contains "bogus", "unknown method" );
        println( "ok" );
    "#,
    );
}

#[test]
fn methods_headers_params_and_bodies_reach_the_server() {
    let server = echo_server();
    let directory = tempfile::tempdir().unwrap();
    let upload = directory.path().join("upload.txt");
    std::fs::write(&upload, "file-content").unwrap();
    check(
        &server,
        &format!(
            r#"
        function sendEcho( req ) {{ return jsonDeserialize( req.send().fileContent ); }}
        for ( m in [ "post", "put", "delete", "patch", "options" ] ) {{
            check( sendEcho( invoke( http( BASE ), m ) ).method == uCase( m ), m );
        }}
        check( sendEcho( http( BASE ).method( "PROPFIND" ) ).method == "PROPFIND", "custom method" );
        check( http( BASE ).head().send().statusCode == 200, "head" );
        e = sendEcho( http( BASE & "/p?a=1&b" ).urlParam( "q", "a b&c" ).urlParam( "raw", "x%20y", false ) );
        check( e.target == "/p?a=1&b&q=a%20b%26c&raw=x%20y", "url params " & e.target );
        e = sendEcho( http( BASE ) );
        check( e.headers[ "user-agent" ] == "BoxLang-HttpClient/1.0" && e.headers[ "accept" ] == "*/*", "default headers" );
        check( e.headers[ "accept-encoding" ] == "gzip, deflate" && e.headers[ "cache-control" ] == "no-cache", "more defaults" );
        check( e.headers[ "content-length" ] == "0", "empty body has a zero length" );
        e = sendEcho( http( BASE ).userAgent( "mine" ).header( "X-One", "1" ).header( "Accept", "text/plain" ).header( "Host", "ignored" ) );
        check( e.headers[ "user-agent" ] == "mine" && e.headers[ "x-one" ] == "1" && e.headers[ "accept" ] == "text/plain", "headers" );
        e = sendEcho( http( BASE ).cookie( "sid", "a b" ) );
        check( e.headers[ "cookie" ] == "sid=a%20b", "cookie" );
        e = sendEcho( http( BASE ).withBasicAuth( "user", "pass" ) );
        check( e.headers[ "authorization" ] == "Basic " & toBase64( "user:pass" ), "basic auth" );
        e = sendEcho( http( BASE ).post().formField( "a", "1 2" ).formField( "b", "x&y", false ) );
        check( e.body == "a=1%202&b=x&y" && e.headers[ "content-type" ] == "application/x-www-form-urlencoded", "form " & e.body );
        e = sendEcho( http( BASE ).post().jsonBody( '{{"k":1}}' ) );
        check( e.body == '{{"k":1}}' && e.headers[ "content-type" ] == "application/json; charset=utf-8", "json body" );
        e = sendEcho( http( BASE ).post().xmlBody( "<a/>" ) );
        check( e.body == "<a/>" && e.headers[ "content-type" ] == "application/xml; charset=UTF-8", "xml body" );
        e = sendEcho( http( BASE ).post().body( charsetDecode( "bin", "utf-8" ) ) );
        check( e.body == "bin", "binary body" );
        e = sendEcho( http( BASE ).post().file( "up", "{upload}" ).formField( "note", "hi" ) );
        check( e.headers[ "content-type" ] contains "multipart/form-data; boundary=", "multipart type" );
        check( e.body contains 'name="up"; filename="upload.txt"' && e.body contains "file-content", "file part" );
        check( e.body contains "Content-Type: text/plain" && e.body contains 'name="note"', "field part" );
        e = sendEcho( http( BASE ).post().params( [ {{ type : "xml", value : "<x/>" }}, {{ type : "cgi", name : "X-Cgi", value : "a b", encoded : true }} ] ) );
        check( e.body == "<x/>" && e.headers[ "content-type" ] == "text/xml" && e.headers[ "x-cgi" ] == "a%20b", "xml and cgi params" );
        function fails( f ) {{ try {{ f(); return ""; }} catch ( any e ) {{ return e.message; }} }}
        check( fails( () => http( BASE ).body( "a" ).body( "b" ).send() ) contains "existing http body", "two bodies" );
        check( fails( () => http( BASE ).body( "a" ).formField( "f", "v" ).send() ) contains "existing http body", "body and form" );
        check( fails( () => http( BASE ).params( [ {{ type : "nope" }} ] ).send() ) == "Unhandled HTTPParam type: nope", "param type" );
        println( "ok" );
    "#,
            upload = upload.display().to_string().replace('\\', "/")
        ),
    );
    let requests = server.requests();
    assert!(requests.iter().any(|request| request.method == "HEAD"));
    assert!(requests.iter().all(|request| request.header("host").is_some_and(|host| host != "ignored")));
}

#[test]
fn the_url_and_port_methods_change_the_target() {
    let server = echo_server();
    let port = server.address.port();
    check(
        &server,
        &format!(
            r#"
        e = jsonDeserialize( http( "http://127.0.0.1:1/first" ).url( "http://127.0.0.1:1/second" ).port( {port} ).send().fileContent );
        check( e.target == "/second", "url and port " & e.target );
        println( "ok" );
    "#
        ),
    );
}

#[test]
fn the_result_struct_has_boxlang_keys_and_types() {
    let server = Server::start(|_, socket| {
        let _ = socket.write_all(&response(
            "200 OK",
            &[
                ("Content-Type", "text/html; charset=UTF-8"),
                ("Set-Cookie", "sid=abc; Path=/; Secure; HttpOnly"),
                ("Set-Cookie", "t=1; Max-Age=86400"),
                ("X-Single", "one"),
            ],
            b"<p>hi</p>",
        ));
    });
    check(
        &server,
        r#"
        r = http( BASE & "/page" ).send();
        for ( k in [ "statusCode", "status_code", "statusText", "status_text", "fileContent", "responseHeader", "header",
                     "HTTP_Version", "mimetype", "charset", "text", "cookies", "errorDetail", "executionTime", "requestID",
                     "userAgent", "stream", "sse", "startTime", "request", "retryCount" ] ) {
            check( structKeyExists( r, k ), "missing " & k );
        }
        check( r.statusCode == 200 && r.status_code == 200 && r.statusText == "OK" && r.status_text == "OK", "status" );
        check( r.fileContent == "<p>hi</p>" && r.mimetype == "text/html" && r.charset == "UTF-8" && r.text, "content" );
        check( r.HTTP_Version == "HTTP/1.1" && r.errorDetail == "" && isNumeric( r.executionTime ), "metadata" );
        check( r.responseHeader[ "x-single" ] == "one" && isArray( r.responseHeader[ "set-cookie" ] ), "header values" );
        check( r.responseHeader.status_code == "200" && r.responseHeader.explanation == "OK" && r.responseHeader.HTTP_Version == "HTTP/1.1", "added headers" );
        check( left( r.header, 15 ) == "HTTP/1.1 200 OK" && r.header contains "x-single: one", "header string" );
        check( isQuery( r.cookies ) && r.cookies.recordCount == 2, "cookies query" );
        check( r.cookies.columnList == "name,value,path,domain,expires,secure,httpOnly,samesite", "cookie columns " & r.cookies.columnList );
        check( r.cookies.name[ 1 ] == "sid" && r.cookies.path[ 1 ] == "/" && r.cookies.secure[ 1 ] == true, "first cookie" );
        check( r.cookies.expires[ 2 ] == "1.0", "max-age becomes days" );
        check( isDate( r.startTime ) && len( r.requestID ) == 36 && r.userAgent == "BoxLang-HttpClient/1.0", "request info" );
        check( !r.stream && !r.sse && r.retryCount == 0, "flags" );
        check( r.request.method == "GET" && r.request.URL == BASE & "/page" && r.request.httpVersion == "HTTP/2", "request struct" );
        check( isArray( r.request.headers[ "User-Agent" ] ) && r.request.timeout == 0 && !r.request.multipart, "request headers" );
        println( "ok" );
    "#,
    );
}

#[test]
fn response_bodies_are_decoded_typed_saved_and_transformed() {
    let server = Server::start(|request, socket| {
        let path = request.target.as_str();
        let answer = if path.starts_with("/gzip") {
            let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(b"hello gzip").unwrap();
            response(
                "200 OK",
                &[("Content-Type", "text/plain"), ("Content-Encoding", "gzip")],
                &encoder.finish().unwrap(),
            )
        } else if path.starts_with("/deflate") {
            let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(b"hello deflate").unwrap();
            response(
                "200 OK",
                &[("Content-Type", "text/plain"), ("Content-Encoding", "deflate")],
                &encoder.finish().unwrap(),
            )
        } else if path.starts_with("/png") {
            response("200 OK", &[("Content-Type", "image/png")], b"\x89PNG")
        } else if path.starts_with("/latin") {
            response("200 OK", &[("Content-Type", "text/plain; charset=ISO-8859-1")], b"caf\xe9")
        } else if path.starts_with("/json") {
            response("200 OK", &[("Content-Type", "application/json")], br#"{"a":[1,2]}"#)
        } else if path.starts_with("/xml") {
            response("200 OK", &[("Content-Type", "application/xml")], b"<root><item>x</item></root>")
        } else if path.starts_with("/timeout") {
            response("408 Request Timeout", &[("Content-Type", "text/plain")], b"server said")
        } else if path.starts_with("/disposition") {
            response(
                "200 OK",
                &[("Content-Type", "text/plain"), ("Content-Disposition", "attachment; filename=\"named.txt\"")],
                b"named",
            )
        } else {
            response("200 OK", &[("Content-Type", "text/plain")], b"plain body")
        };
        let _ = socket.write_all(&answer);
    });
    let out = check(
        &server,
        r#"
        check( http( BASE & "/gzip" ).send().fileContent == "hello gzip", "gzip" );
        check( http( BASE & "/deflate" ).send().fileContent == "hello deflate", "deflate" );
        png = http( BASE & "/png" ).send();
        check( isBinary( png.fileContent ) && len( png.fileContent ) == 4 && !png.text, "binary by type" );
        check( isBinary( http( BASE & "/plain" ).asBinary().send().fileContent ), "asBinary" );
        threw = "";
        try { http( BASE & "/png" ).asBinaryNever().send(); } catch ( any e ) { threw = e.message; }
        check( threw == "The response is a binary type, but the getAsBinary attribute was set to 'never'", "asBinaryNever " & threw );
        latin = http( BASE & "/latin" ).send();
        check( latin.fileContent == "café" && latin.charset == "ISO-8859-1", "charset decoding" );
        check( http( BASE & "/timeout" ).send().fileContent == "Request Timeout", "408 content" );
        check( http( BASE & "/json" ).asJSON().send().a[ 2 ] == 2, "asJSON" );
        check( http( BASE & "/plain" ).asText().send() == "plain body", "asText" );
        check( isXML( http( BASE & "/xml" ).asXML().send() ), "asXML" );
        check( http( BASE & "/plain" ).transform( ( r ) => r.statusCode * 2 ).send() == 400, "transform" );
        http( BASE & "/files/by-url.txt" ).outputDirectory( "saved" ).send();
        check( fileRead( "saved/by-url.txt" ) == "plain body", "file named from the URL" );
        http( BASE & "/disposition" ).outputDirectory( "saved" ).send();
        check( fileRead( "saved/named.txt" ) == "named", "file named from Content-Disposition" );
        http( BASE & "/plain" ).outputDirectory( "saved" ).outputFile( "chosen.txt" ).send();
        check( fileRead( "saved/chosen.txt" ) == "plain body", "outputFile" );
        http( BASE & "/png" ).outputDirectory( "saved" ).outputFile( "img.png" ).send();
        check( len( fileReadBinary( "saved/img.png" ) ) == 4, "binary saved" );
        http( BASE & "/plain" ).outputFile( "ignored.txt" ).send();
        check( !fileExists( "ignored.txt" ), "outputFile alone saves nothing, as in BoxLang" );
        r = http( BASE & "/" ).outputDirectory( "saved" ).send();
        check( r.statusCode == 500 && r.errorDetail == "java.lang.RuntimeException: Unable to determine filename from response", "no file name " & r.errorDetail );
        println( "ok" );
    "#,
    );
    assert!(out.contains("ok"));
}

#[test]
fn failures_fill_the_result_and_call_on_error() {
    let server = Server::start(|request, socket| {
        if request.target.starts_with("/slow") {
            thread::sleep(Duration::from_millis(2500));
        }
        let status = if request.target.starts_with("/missing") { "404 Not Found" } else { "200 OK" };
        let _ = socket.write_all(&response(status, &[("Content-Type", "text/plain")], b"body"));
    });
    check(
        &server,
        r#"
        r = http( "http://testuser:url-secret@127.0.0.1:1/?key=query-secret" ).post().header( "Authorization", "header-secret" ).body( "body-secret" ).send();
        check( r.statusCode == 502 && r.statusText == "Bad Gateway" && r.fileContent == "Connection Failure", "refused " & r.statusCode );
        check( r.errorDetail == "Unknown host: 127.0.0.1: Name or service not known.", "refused detail " & r.errorDetail );
        for ( secret in [ "header-secret", "url-secret", "query-secret", "body-secret" ] ) {
            check( !( r.errorDetail contains secret ) && !( r.fileContent contains secret ), "echoed " & secret );
        }
        seen = [];
        req = http( BASE & "/slow" ).timeout( 1 ).onError( ( e, res ) => seen.append( e.message & "|" & res.statusCode ) );
        r = req.send();
        check( r.statusCode == 408 && r.statusText == "Request Timeout" && r.fileContent == "Request Timeout", "timeout" );
        check( r.errorDetail == "The request timed out after 1 second(s)", "timeout detail" );
        check( seen.len() == 1 && seen[ 1 ] == "request timed out|408", "onError " & seen.toList() );
        check( req.hasError() && !req.wasSuccessful() && req.getErrorMessage() contains "HttpTimeoutException", "error state" );
        check( req.getException().type contains "HttpTimeoutException", "exception" );
        failed = [];
        req.ifFailed( ( e, res ) => failed.append( res.statusCode ) ).ifSuccessful( ( res ) => failed.append( "wrong" ) );
        check( failed.toList() == "408", "ifFailed" );
        ok = http( BASE & "/ok" );
        ok.send();
        good = [];
        ok.ifSuccessful( ( res ) => good.append( res.statusCode ) ).ifFailed( ( e, res ) => good.append( "wrong" ) );
        check( good.toList() == "200" && ok.wasSuccessful() && isNull( ok.getException() ), "ifSuccessful" );
        check( http( BASE & "/missing" ).send().statusCode == 404, "errors are returned by default" );
        try {
            http( BASE & "/missing" ).throwOnError( true ).send();
            check( false, "throwOnError must throw" );
        } catch ( any e ) {
            check( e.message == "HTTP request failed with status code [404]" && e.detail == "body", "throwOnError " & e.message );
            check( e.type == "Application" && e.extendedInfo.method == "GET", "throwOnError info" );
        }
        println( "ok" );
    "#,
    );
}

#[test]
fn retries_follow_boxlang_rules() {
    let hits = Arc::new(Mutex::new(0usize));
    let counter = Arc::clone(&hits);
    let server = Server::start(move |request, socket| {
        let path = request.target.as_str();
        let count = {
            let mut hits = counter.lock().unwrap();
            *hits += 1;
            *hits
        };
        let answer = if path.starts_with("/flaky") && count % 3 != 0 {
            response("503 Service Unavailable", &[], b"busy")
        } else if path.starts_with("/later") {
            response("429 Too Many Requests", &[("Retry-After", "120")], b"later")
        } else if path.starts_with("/soon") {
            response("429 Too Many Requests", &[("Retry-After", "0")], b"soon")
        } else if path.starts_with("/teapot") {
            response("418 I'm a Teapot", &[], b"try again")
        } else {
            response("200 OK", &[], b"fine")
        };
        let _ = socket.write_all(&answer);
    });
    check(
        &server,
        r#"
        events = [];
        r = http( BASE & "/flaky" ).withRetry( { times : 3, delay : 0 } )
            .onRetry( ( attempt, res, wait ) => events.append( "retry" & attempt & ":" & res.statusCode & ":" & wait ) )
            .onError( ( e, res ) => events.append( "error" ) )
            .onComplete( ( res ) => events.append( "complete" & res.statusCode ) ).send();
        check( r.statusCode == 200 && r.retryCount == 2, "flaky " & r.statusCode & " " & r.retryCount );
        check( events.toList() == "retry1:503:0,retry2:503:0,complete200", "events " & events.toList() );
        r = http( BASE & "/later" ).withRetry( 3 ).send();
        check( r.statusCode == 429 && r.retryCount == 0, "Retry-After above maxDelay stops retrying" );
        r = http( BASE & "/soon" ).withRetry( 2 ).send();
        check( r.retryCount == 2, "Retry-After of 0 retries" );
        r = http( BASE & "/teapot" ).withRetry( 2 ).withRetryDelay( 0 ).send();
        check( r.retryCount == 0, "418 is not retried by default" );
        r = http( BASE & "/teapot" ).withRetry( 2 ).withRetryDelay( 0 ).withRetryOn( [ 418 ] ).send();
        check( r.retryCount == 2, "withRetryOn array" );
        r = http( BASE & "/teapot" ).withRetry( 1 ).withRetryDelay( 0 ).withRetryOn( "500, 418" ).send();
        check( r.retryCount == 1, "withRetryOn list" );
        r = http( BASE & "/teapot" ).withRetry( 1 ).withRetryDelay( 0 ).withRetryWhen( ( res ) => res.fileContent contains "again" ).send();
        check( r.retryCount == 1, "withRetryWhen" );
        waits = [];
        http( BASE & "/teapot" ).withRetry( { times : 3, delay : 0.01, backoff : "exponential", maxDelay : 0.03, on : 418 } )
            .onRetry( ( a, res, w ) => waits.append( w ) ).send();
        check( waits.toList() == "0.01,0.02,0.03", "exponential backoff capped " & waits.toList() );
        fixed = [];
        http( BASE & "/teapot" ).withRetry( 2 ).withRetryOn( 418 ).withRetryDelay( 0.01 ).withRetryBackoff( "fixed" ).withRetryMaxDelay( 5 )
            .onRetry( ( a, res, w ) => fixed.append( w ) ).send();
        check( fixed.toList() == "0.01,0.01", "fixed backoff" );
        function fails( f ) { try { f(); return ""; } catch ( any e ) { return e.message; } }
        check( fails( () => http( BASE ).withRetry( { bogus : 1 } ) ) contains "Unknown withRetry() option [bogus]", "unknown option" );
        check( fails( () => http( BASE ).withRetry( 1.5 ) ) == "The retry times [1.5] must be a whole number", "whole times" );
        check( fails( () => http( BASE ).withRetryDelay( -1 ) ) == "The retry delay [-1] must be zero or greater", "delay" );
        check( fails( () => http( BASE ).withRetryOn( [ 700 ] ) ) == "The retry on status code [700] must be a number from 100 to 599", "codes" );
        check( fails( () => http( BASE ).withRetryBackoff( "linear" ) ) == "The retry backoff [linear] must be one of: fixed, exponential", "backoff" );
        check( fails( () => http( BASE ).withRetryWhen( "x" ) ) == "The retry when value must be a function", "when" );
        println( "ok" );
    "#,
    );
}

#[test]
fn streaming_delivers_lines_events_and_binary_chunks() {
    let server = Server::start(|request, socket| {
        let path = request.target.as_str();
        let answer = if path.starts_with("/lines") {
            response("200 OK", &[("Content-Type", "text/plain")], b"one\ntwo\r\nthree")
        } else if path.starts_with("/sse") {
            response(
                "200 OK",
                &[("Content-Type", "text/event-stream")],
                b": hello\nevent: tick\nid: 7\ndata: a\ndata: b\n\ndata: second\n\ndata: [DONE]\n\ndata: after\n\n",
            )
        } else if path.starts_with("/bin") {
            response("200 OK", &[("Content-Type", "application/octet-stream")], &vec![7u8; 20000])
        } else if path.starts_with("/denied") {
            response("401 Unauthorized", &[("Content-Type", "text/plain")], b"no key")
        } else if path.starts_with("/stall") {
            let _ = socket.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 100\r\n\r\nabc",
            );
            let _ = socket.flush();
            thread::sleep(Duration::from_millis(2500));
            return;
        } else {
            response("200 OK", &[], b"")
        };
        let _ = socket.write_all(&answer);
    });
    check(
        &server,
        r#"
        lines = [];
        r = http( BASE & "/lines" ).onChunk( ( n, line, total, res, client, raw ) => lines.append( n & ":" & line & ":" & total ) )
            .onComplete( ( res, raw, client, count ) => lines.append( "done" & count ) ).send();
        check( lines.toList() == "1:one:4,2:two:8,3:three:14,done3", "lines " & lines.toList() );
        check( r.stream && !r.sse && r.fileContent == "one#chr(10)#two#chr(10)#three#chr(10)#" && !r.streamContentTruncated, "line result" );
        r = http( BASE & "/lines" ).maxStreamingContentLength( 5 ).onChunk( ( n, line ) => {} ).send();
        check( r.fileContent == "one#chr(10)#t" && r.streamContentTruncated, "truncated " & r.fileContent );
        events = [];
        r = http( BASE & "/sse" ).onChunk( ( ev, lastId, res, client, raw ) => {
            events.append( ev.data & "/" & ( ev.event ?: "-" ) & "/" & ( lastId ?: "-" ) );
            return ev.data != "[DONE]";
        } ).send();
        check( events.toList() == "a#chr(10)#b/tick/7,second/-/7,[DONE]/-/7", "events " & events.toList() );
        check( r.sse && !r.streamCompleted && r.totalEvents == 3, "sse result" );
        r = http( BASE & "/lines" ).sse( true ).onChunk( ( ev ) => {} ).send();
        check( r.sse, "sse( true ) forces event mode" );
        chunks = [];
        r = http( BASE & "/bin" ).onBinaryChunk( ( bytes, info ) => {
            chunks.append( len( bytes ) & "@" & info.totalBytes & ( structKeyExists( info, "headers" ) ? "h" : "" ) );
        } ).send();
        check( r.chunkCount == chunks.len() && r.totalBytes == 20000 && r.streamCompleted && r.fileContent == "", "binary result" );
        check( chunks[ 1 ] contains "h" && !( chunks[ 2 ] contains "h" ), "headers on the first chunk only" );
        r = http( BASE & "/bin" ).onBinaryChunk( ( bytes, info ) => false ).send();
        check( r.chunkCount == 1 && !r.streamCompleted && r.statusCode == 200, "stop on false" );
        errors = [];
        r = http( BASE & "/denied" ).onBinaryChunk( ( bytes, info ) => errors.append( "chunk" ) ).onError( ( e, res ) => errors.append( e.message ) ).send();
        check( errors.toList() == "HTTP 401: no key" && r.errorDetail == "HTTP 401: no key" && r.fileContent == "no key", "non 2xx " & errors.toList() );
        failed = [];
        r = http( BASE & "/bin" ).onBinaryChunk( ( bytes, info ) => { throw( message = "boom" ); } ).onError( ( e, res ) => failed.append( e.message ) ).send();
        check( failed.toList() == "boom" && r.errorDetail == "Streaming callback error: boom" && !r.streamCompleted, "callback failure " & r.errorDetail );
        r = http( BASE & "/stall" ).timeout( 1 ).onBinaryChunk( ( bytes, info ) => {} ).send();
        check( r.statusCode == 408 && r.errorDetail == "The stream was idle for more than 1 second(s) without receiving data", "idle " & r.errorDetail );
        println( "ok" );
    "#,
    );
}

#[test]
fn callbacks_get_the_client_request_and_response_views() {
    let server = echo_server();
    check(
        &server,
        r#"
        log = [];
        r = http( BASE & "/v?x=1" ).header( "X-H", "1" )
            .onRequestStart( ( result, httpClient, httpRequest ) => {
                log.append( httpRequest.method() & " " & httpRequest.uri() & " " & httpRequest.headers()[ "X-H" ][ 1 ] );
                log.append( httpClient.getTotalRequests() > 0 );
                log.append( structKeyExists( result, "requestID" ) );
            } )
            .onComplete( ( result, response, httpClient, count ) => {
                log.append( response.statusCode() & " " & response.version() & " " & count );
                log.append( response.headers()[ "content-type" ][ 1 ] );
                log.append( len( response.body() ) > 0 && response.request().method() == "GET" );
            } ).send();
        check( log.toList() == "GET #BASE#/v?x=1 1,true,true,200 HTTP/1.1 0,application/json,true", "views " & log.toList() );
        holder = {};
        http( BASE ).onRequestStart( ( result, httpClient ) => { holder.stats = httpClient.getStatistics(); } ).send();
        for ( k in [ "clientKey", "httpVersion", "followRedirects", "totalRequests", "successfulRequests", "failedRequests",
                     "bytesReceived", "bytesSent", "averageExecutionTimeMs", "observedHosts", "createdAt" ] ) {
            check( structKeyExists( holder.stats, k ), "statistics " & k );
        }
        check( left( holder.stats.clientKey, 7 ) == "bxHttp-" && holder.stats.followRedirects, "client key" );
        when = [];
        req = http( BASE ).when( true, ( q ) => q.header( "X-When", "y" ) ).when( false, ( q ) => q.header( "X-Not", "n" ) )
            .ifNull( javaCast( "null", "" ), ( q ) => q.header( "X-Null", "y" ) ).ifNull( 1, ( q ) => q.header( "X-Bad", "n" ) )
            .ifNotNull( 1, ( q ) => q.header( "X-Set", "y" ) ).ifNotNull( javaCast( "null", "" ), ( q ) => q.header( "X-Bad2", "n" ) );
        e = jsonDeserialize( req.send().fileContent );
        check( e.headers[ "x-when" ] == "y" && e.headers[ "x-null" ] == "y" && e.headers[ "x-set" ] == "y", "conditionals" );
        check( !structKeyExists( e.headers, "x-not" ) && !structKeyExists( e.headers, "x-bad" ) && !structKeyExists( e.headers, "x-bad2" ), "skipped" );
        future = http( BASE ).sendAsync();
        check( future.get().statusCode == 200, "sendAsync" );
        check( http( BASE ).asText().sendAsync().get() contains "GET", "sendAsync transforms" );
        println( "ok" );
    "#,
    );
}

#[test]
fn interceptors_hear_the_http_events() {
    let server = Server::start(|request, socket| {
        let _ = socket.write_all(&response(
            if request.target.starts_with("/bad") { "500 Oops" } else { "200 OK" },
            &[],
            b"x",
        ));
    });
    check(
        &server,
        r#"
        heard = [];
        boxRegisterInterceptor( ( data ) => heard.append( "request:" & structKeyExists( data, "httpRequest" ) ), "onHTTPRequest" );
        boxRegisterInterceptor( ( data ) => heard.append( "raw:" & data.response.statusCode() ), "onHTTPRawResponse" );
        boxRegisterInterceptor( ( data ) => heard.append( "response:" & data.result.statusCode & ":" & data.chunkCount ), "onHTTPResponse" );
        boxRegisterInterceptor( ( data ) => heard.append( "error:" & data.result.statusCode ), "onHTTPError" );
        http( BASE & "/ok" ).send();
        check( heard.toList() == "request:true,raw:200,response:200:0", "success events " & heard.toList() );
        heard.clear();
        http( "http://127.0.0.1:1/" ).send();
        check( heard.toList() == "request:true,error:502", "error events " & heard.toList() );
        println( "ok" );
    "#,
    );
}

#[test]
fn connection_settings_of_http_apply() {
    let server = Server::start(|request, socket| {
        let answer = if request.target.starts_with("/redirect") {
            response("302 Found", &[("Location", "/final")], b"moved")
        } else {
            response("200 OK", &[], b"final")
        };
        let _ = socket.write_all(&answer);
    });
    check(
        &server,
        r#"
        r = http( BASE & "/redirect" ).send();
        check( r.statusCode == 200 && r.fileContent == "final", "redirects are followed" );
        r = http( BASE & "/redirect", 15, false ).send();
        check( r.statusCode == 302 && r.responseHeader.location == "/final", "redirect = false" );
        r = http( url = BASE & "/redirect", redirect = false, httpVersion = "HTTP/1.1", connectionTimeout = 5 ).send();
        check( r.statusCode == 302 && r.request.httpVersion == "HTTP/1.1", "named arguments" );
        function fails( f ) { try { f(); return ""; } catch ( any e ) { return e.type & ": " & e.message; } }
        check( fails( () => http( url = BASE, proxyServer = "127.0.0.1" ) ) == "BoxValidationException: Input [proxyServer] for component [http] requires the following records to be present: proxyPort", "proxy pair" );
        check( fails( () => http( url = BASE, proxyUser = "u" ) ) contains "requires the following records to be present: proxyPassword", "proxy user pair" );
        println( "ok" );
    "#,
    );
}

#[test]
fn a_missing_client_certificate_fails_with_boxlang_s_message() {
    let out = assert_success(run(
        r#"
        try { http( url = "https://127.0.0.1:1/", clientCert = "/no/such/cert.p12" ).send(); println( "no error" ); }
        catch ( any e ) { println( e.message ); }
    "#,
        &[],
    ));
    assert!(out.contains("Client certificate file not found: /no/such/cert.p12"), "{out}");
}

#[test]
fn proxy_settings_route_requests_through_the_proxy() {
    let proxy = Server::start(|_, socket| {
        let _ = socket.write_all(&response("200 OK", &[], b"via proxy"));
    });
    let port = proxy.address.port();
    let out = assert_success(run(
        &format!(
            r#"
        r = http( url = "http://example.invalid/path", proxyServer = "127.0.0.1", proxyPort = {port}, proxyUser = "pu", proxyPassword = "pp" ).send();
        println( r.fileContent );
    "#
        ),
        &[],
    ));
    assert!(out.contains("via proxy"), "{out}");
    let requests = proxy.requests();
    assert_eq!(requests[0].target, "http://example.invalid/path");
    assert_eq!(requests[0].header("proxy-authorization"), Some("Basic cHU6cHA="));
}

#[test]
fn no_proxy_bypasses_environment_proxies_per_request() {
    let direct = Server::start(|_, socket| {
        let _ = socket.write_all(&response("200 OK", &[], b"direct"));
    });
    let proxy = Server::start(|_, socket| {
        let _ = socket.write_all(&response("407 Proxy Authentication Required", &[], b"proxy"));
    });
    let environment: Vec<_> = ["HTTP_PROXY", "http_proxy"].map(|key| (key, format!("http://{}", proxy.address))).into();
    assert_success(run(
        &format!(
            r#"
        if ( http( "http://{address}/" ).send().statusCode != 407 ) throw( "default must honor proxy settings" );
        if ( http( "http://{address}/" ).noProxy().send().fileContent != "direct" ) throw( "noProxy must connect directly" );
        if ( http( "http://{address}/" ).send().statusCode != 407 ) throw( "noProxy is per request" );
    "#,
            address = direct.address
        ),
        &environment,
    ));
    assert_eq!(direct.requests().len(), 1);
    assert_eq!(proxy.requests().len(), 2);
}

#[test]
fn ipv4_only_refuses_ipv6() {
    let listener = match TcpListener::bind("[::1]:0") {
        Ok(listener) => listener,
        Err(_) => {
            eprintln!("skipped: no IPv6 loopback");
            return;
        }
    };
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let out = assert_success(run(
        &format!(
            r#"
        r = http( "http://[::1]:{port}/" ).ipv4Only().send();
        println( r.statusCode );
    "#
        ),
        &[],
    ));
    assert!(out.trim().ends_with("502") || out.trim().ends_with("500"), "{out}");
}

/// A Type 2 NTLM challenge with Unicode and NTLM negotiated and minimal target information.
fn ntlm_challenge() -> String {
    use base64::Engine;
    let info = [2u8, 0, 2, 0, b'D', 0, 0, 0, 0, 0];
    let mut message = b"NTLMSSP\0".to_vec();
    message.extend_from_slice(&2u32.to_le_bytes());
    message.extend_from_slice(&[0u8; 8]);
    message.extend_from_slice(&0x0000_0201u32.to_le_bytes());
    message.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    message.extend_from_slice(&[0u8; 8]);
    message.extend_from_slice(&(info.len() as u16).to_le_bytes());
    message.extend_from_slice(&(info.len() as u16).to_le_bytes());
    message.extend_from_slice(&48u32.to_le_bytes());
    message.extend_from_slice(&info);
    base64::engine::general_purpose::STANDARD.encode(message)
}

#[test]
fn ntlm_authentication_runs_the_handshake() {
    let challenge = ntlm_challenge();
    let server = Server::start(move |request, socket| {
        let authorization = request.header("authorization").unwrap_or("");
        let answer = if authorization.starts_with("NTLM TlRMTVNTUAAB") {
            response("401 Unauthorized", &[("WWW-Authenticate", &format!("NTLM {challenge}"))], b"")
        } else if authorization.starts_with("NTLM TlRMTVNTUAAD") {
            response("200 OK", &[], b"authenticated")
        } else {
            response("401 Unauthorized", &[("WWW-Authenticate", "NTLM")], b"")
        };
        let _ = socket.write_all(&answer);
    });
    check(
        &server,
        r#"
        r = http( BASE & "/secure" ).withNTLMAuth( "user", "pass", "DOMAIN", "WS" ).send();
        check( r.statusCode == 200 && r.fileContent == "authenticated", "ntlm " & r.statusCode );
        println( "ok" );
    "#,
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].header("authorization").unwrap().starts_with("NTLM TlRMTVNTUAAD"));
    assert!(requests.iter().all(|request| request.headers_named("authorization").len() == 1));
}

#[test]
fn ntlm_without_a_challenge_throws_as_boxlang_does() {
    let server = Server::start(|_, socket| {
        let _ = socket.write_all(&response("401 Unauthorized", &[("WWW-Authenticate", "Basic realm=x")], b""));
    });
    let out = check(
        &server,
        r#"
        try { http( BASE ).withNTLMAuth( "u", "p", "", "" ).send(); println( "no error" ); }
        catch ( any e ) { println( e.message ); }
    "#,
    );
    assert!(out.contains("NTLM login failed: No challenge received from server."), "{out}");
}

#[test]
fn http_works_in_a_standalone_native_binary() {
    let server = Server::start(|_, socket| {
        let _ = socket.write_all(&response("302 Found", &[("Location", "/not-followed")], b"native"));
    });
    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("probe.bxs");
    let executable = directory.path().join(format!("probe{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &script,
        format!(
            r#"
        r = http( "http://localhost:{port}/", 1, false ).timeout( 2 ).noProxy().ipv4Only().send();
        if ( r.statusCode != 302 || r.fileContent != "native" ) throw( "native HTTP failed" );
    "#,
            port = server.address.port()
        ),
    )
    .unwrap();
    assert_success(
        Command::new(env!("CARGO_BIN_EXE_matchbox"))
            .args(["--target", "native", "--output"])
            .arg(&executable)
            .arg(script)
            .output()
            .unwrap(),
    );
    let mut command = Command::new(executable);
    clear_proxies(&mut command);
    assert_success(command.env("HTTP_PROXY", "http://127.0.0.1:0").output().unwrap());
    assert_eq!(server.requests().len(), 1);
}

/// Starts a TLS server with a freshly made self signed certificate for 127.0.0.1 using openssl and python.
/// Returns None when either tool is missing, so the test is skipped there.
fn self_signed_server() -> Option<(tempfile::TempDir, std::process::Child, u16)> {
    let directory = tempfile::tempdir().ok()?;
    let key = directory.path().join("key.pem");
    let cert = directory.path().join("cert.pem");
    let made = Command::new("openssl")
        .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=127.0.0.1"])
        .args(["-addext", "subjectAltName=IP:127.0.0.1"])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .ok()?;
    if !made.status.success() {
        return None;
    }
    let port = TcpListener::bind("127.0.0.1:0").ok()?.local_addr().ok()?.port();
    let program = r#"
import http.server, ssl, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"secure"
        self.send_response(200); self.send_header("Content-Length", str(len(body))); self.end_headers(); self.wfile.write(body)
    def log_message(self, *a): pass
s = http.server.HTTPServer(("127.0.0.1", int(sys.argv[3])), H)
c = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); c.load_cert_chain(sys.argv[1], sys.argv[2])
s.socket = c.wrap_socket(s.socket, server_side=True); s.serve_forever()
"#;
    let child =
        Command::new("python3").args(["-c", program]).arg(&cert).arg(&key).arg(port.to_string()).spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        if Instant::now() > deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(50));
    }
    Some((directory, child, port))
}

#[test]
fn a_self_signed_certificate_is_trusted_only_when_asked_to() {
    let Some((_directory, mut server, port)) = self_signed_server() else {
        eprintln!("skipped: openssl or python3 is missing");
        return;
    };
    let output = run(
        &format!(
            r#"
        url = "https://127.0.0.1:{port}/";
        r = http( url ).timeout( 5 ).send();
        if ( r.statusCode != 500 || !( r.errorDetail contains "SSLHandshakeException" ) ) throw( "an untrusted certificate must be refused: " & r.errorDetail );
        info = http( url ).certInfo().timeout( 5 ).send();
        if ( info.statusCode != 200 || len( info.certificate.sha256 ) != 64 ) throw( "certInfo should return a sha256 fingerprint" );
        ok = http( url ).trustCertificate( info.certificate.sha256 ).timeout( 5 ).send();
        if ( ok.statusCode != 200 || ok.fileContent != "secure" ) throw( "a trusted certificate should connect" );
        if ( structKeyExists( ok, "certificate" ) ) throw( "certificate is only returned for certInfo" );
    "#
        ),
        &[],
    );
    let _ = server.kill();
    assert_success(output);
}

#[test]
fn trusting_one_certificate_does_not_trust_another() {
    let (Some((_a, mut first, first_port)), Some((_b, mut second, second_port))) =
        (self_signed_server(), self_signed_server())
    else {
        eprintln!("skipped: openssl or python3 is missing");
        return;
    };
    let output = run(
        &format!(
            r#"
        info = http( "https://127.0.0.1:{first_port}/" ).certInfo().timeout( 5 ).send();
        r = http( "https://127.0.0.1:{second_port}/" ).trustCertificate( info.certificate.sha256 ).timeout( 5 ).send();
        if ( r.statusCode != 500 ) throw( "trusting one certificate must not trust another server" );
    "#
        ),
        &[],
    );
    let _ = first.kill();
    let _ = second.kill();
    assert_success(output);
}

#[test]
fn certificate_options_are_validated_before_any_request() {
    assert_success(run(
        r#"
        function fails( f ) { try { f(); return ""; } catch ( any e ) { return e.message; } }
        if ( !( fails( () => http( "http://127.0.0.1:1/" ).certInfo().send() ) contains "https" ) ) throw( "certInfo needs https" );
        if ( fails( () => http( "https://127.0.0.1:1/" ).certInfo().header( "Authorization", "x" ).send() ) == "" ) throw( "certInfo must refuse headers" );
        if ( fails( () => http( "https://127.0.0.1:1/" ).certInfo().body( "password=x" ).send() ) == "" ) throw( "certInfo must refuse a body" );
        if ( fails( () => http( "https://127.0.0.1:1/" ).certInfo().trustCertificate( repeatString( "ab", 32 ) ).send() ) == "" ) throw( "certInfo and trust" );
        if ( fails( () => http( url = "http://127.0.0.1:1/", proxyServer = "127.0.0.1", proxyPort = 9 ).noProxy().send() ) == "" ) throw( "noProxy and a proxy" );
    "#,
        &[],
    ));
}

#[test]
fn review_fixes_hold() {
    let server = Server::start(|request, socket| {
        let answer = if request.target.starts_with("/bogus-charset") {
            response("200 OK", &[("Content-Type", "text/plain; charset=no-such-charset")], b"text")
        } else {
            response(
                "200 OK",
                &[
                    ("Content-Type", "text/plain"),
                    ("Content-Disposition", "attachment; filename=\"../../escaped.txt\""),
                ],
                b"kept",
            )
        };
        let _ = socket.write_all(&answer);
    });
    check(
        &server,
        r#"
        r = http( BASE & "/bogus-charset" ).onChunk( ( n, line ) => {} ).send();
        check( r.statusCode == 500 && r.errorDetail contains "UnsupportedCharsetException", "unknown charset ends the stream " & r.errorDetail );
        directoryCreate( "inside/deeper", true, true );
        http( BASE & "/escape" ).outputDirectory( "inside/deeper" ).send();
        check( fileExists( "inside/deeper/escaped.txt" ) && !fileExists( "escaped.txt" ), "server file names stay in the output directory" );
        function fails( f ) { try { f(); return ""; } catch ( any e ) { return e.message; } }
        check( fails( () => http( "https://127.0.0.1:1/" ).certInfo().withBasicAuth( "u", "p" ).send() ) contains "credentials", "certInfo refuses basic auth" );
        check( fails( () => http( "https://u:p@127.0.0.1:1/" ).certInfo().send() ) contains "credentials", "certInfo refuses URL credentials" );
        check( isQuery( queryNew( "a" ) ), "isQuery" );
        println( "ok" );
    "#,
    );
}

#[test]
fn a_failed_scheduled_url_task_fails_the_task() {
    // The tasks file lives in the MatchBox home, so the test gets a home of its own.
    let home = tempfile::tempdir().unwrap();
    let out = assert_success(run(
        r#"
        bx:schedule action="create" task="t1" url="http://127.0.0.1:1/job" interval="3600" startDate="2099-01-01" onException="pause" scheduler="s1";
        bx:schedule action="run" task="t1" scheduler="s1";
        sleep( 1500 );
        bx:schedule action="list" result="all" scheduler="s1";
        for ( t in all ) { println( t.name & " disabled=" & t.disabled ); }
    "#,
        &[("MATCHBOX_HOME", home.path().display().to_string())],
    ));
    assert!(out.contains("t1 disabled=true"), "a refused connection must pause the task: {out}");
}
