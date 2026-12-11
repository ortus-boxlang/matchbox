//! The caches of a running server: they exist while it serves, and the scheduler service does not tear them down.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};

/// Kills the server when the test ends, whatever happened.
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Fetches `path` from the server on `port` and returns the whole response.
fn get(port: u16, path: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(stream, "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

/// With no scheduler work the scheduler service starts and has nothing to run. It must not shut the
/// services down while the server is still serving: that removed every cache, `default` included, so
/// `cache()` failed on every request.
#[cfg(unix)]
#[test]
fn the_default_cache_exists_while_the_server_serves() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let webroot = dir.path().join("web");
    std::fs::create_dir_all(&webroot).unwrap();
    std::fs::write(
        webroot.join("index.bxs"),
        "cache().set( 'k', 'v' ); writeOutput( 'ok:' & cache().get( 'k' ).orElse( 'none' ) & ' names=' & cacheNames().toList() );",
    )
    .unwrap();
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_matchbox_server"))
            .args(["--port", "0", "--host", "127.0.0.1", "--webroot"])
            .arg(&webroot)
            .env("MATCHBOX_HOME", &home)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdout = BufReader::new(server.0.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let port: u16 = line.trim().rsplit(':').next().unwrap().parse().unwrap_or_else(|_| panic!("no port in {line:?}"));

    // Give the scheduler thread time to start and, wrongly, to end.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    for _ in 0..2 {
        let response = get(port, "/index.bxs");
        assert!(response.contains("ok:v"), "the cache must work in a request: {response}");
        assert!(response.contains("default"), "the default cache must be listed: {response}");
    }
}
