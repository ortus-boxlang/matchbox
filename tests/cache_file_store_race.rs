//! Two processes share a `FileSystemStore` directory: one only reads a key, the other sets and clears it.
//!
//! A read must never write. When MatchBox wrote the access counters back on every `get` (read the file, then
//! rename a temp file over it), a reader that had read the entry just before the other process cleared it wrote
//! it again, and a cleared record came back (12 of 4000 clears in the stress run behind the cluster fix of
//! `docs/design/scheduler-parity.md`). BoxLang's `FileSystemStore.get` counts on the copy it read and writes
//! nothing, and so does MatchBox now, which this test holds it to.

use std::{fs, path::Path, process::Command};

/// How many times the writer sets and clears the key.
const ROUNDS: u32 = 4000;

/// The script of the reader: it reads `k` until the writer says it is done.
fn reader_script(dir: &str, signals: &str) -> String {
    format!(
        r#"
        c = cacheService().createCache( "race_reader", "BoxCacheProvider", {{ objectStore: "FileSystemStore", directory: "{dir}" }} );
        fileWrite( "{signals}/reader_ready", "1" );
        reads = 0;
        while ( !fileExists( "{signals}/done" ) ) {{ c.get( "k" ); reads++; }}
        println( "reads=" & ( reads > 0 ) );
        "#
    )
}

/// The script of the writer: it sets and clears `k` and counts the clears that did not stick.
fn writer_script(dir: &str, signals: &str) -> String {
    format!(
        r#"
        c = cacheService().createCache( "race_writer", "BoxCacheProvider", {{ objectStore: "FileSystemStore", directory: "{dir}" }} );
        while ( !fileExists( "{signals}/reader_ready" ) ) {{ sleep( 1 ); }}
        resurrected = 0;
        for ( i = 1; i <= {ROUNDS}; i++ ) {{
            c.set( "k", i );
            c.clear( "k" );
            if ( fileExists( "{dir}/k.cache" ) ) {{ resurrected++; c.clear( "k" ); }}
        }}
        fileWrite( "{signals}/done", "1" );
        println( "resurrected=" & resurrected );
        "#
    )
}

/// Starts MatchBox on a script file.
fn start(script: &Path) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_matchbox"))
        .arg(script)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start matchbox")
}

#[test]
fn a_reader_cannot_bring_back_a_record_another_process_cleared() {
    let root = std::env::temp_dir().join(format!("matchbox-fs-race-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let (cache, signals) = (root.join("cache"), root.join("signals"));
    fs::create_dir_all(&signals).unwrap();
    let text = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let (cache_dir, signal_dir) = (text(&cache), text(&signals));
    fs::write(root.join("reader.bxs"), reader_script(&cache_dir, &signal_dir)).unwrap();
    fs::write(root.join("writer.bxs"), writer_script(&cache_dir, &signal_dir)).unwrap();

    let reader = start(&root.join("reader.bxs"));
    let writer = start(&root.join("writer.bxs"));
    let writer = writer.wait_with_output().unwrap();
    let reader = reader.wait_with_output().unwrap();
    let (writer_out, reader_out) = (String::from_utf8_lossy(&writer.stdout), String::from_utf8_lossy(&reader.stdout));
    let _ = fs::remove_dir_all(&root);

    assert!(writer.status.success(), "writer: {}", String::from_utf8_lossy(&writer.stderr));
    assert!(reader.status.success(), "reader: {}", String::from_utf8_lossy(&reader.stderr));
    assert!(reader_out.contains("reads=true"), "the reader never read: {reader_out}");
    assert!(writer_out.contains("resurrected=0"), "a read brought a cleared record back: {writer_out}");
}
