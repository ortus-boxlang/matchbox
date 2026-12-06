//! The server shares one cache between every application and worker VM, and the cache holds copies.

use matchbox_server::webroot_core::{
    EmbeddedAssetStore, WebrootConfig, WebrootEngine, WebrootRequest, WebrootRuntime,
};
use std::{sync::Arc, thread};

fn request(path: &str) -> WebrootRequest {
    WebrootRequest { method: "GET".into(), path: path.into(), ..Default::default() }
}

fn engine(source: &str) -> Arc<WebrootEngine<EmbeddedAssetStore>> {
    Arc::new(WebrootEngine::with_runtime(
        EmbeddedAssetStore::new([("index.bxs".to_string(), source.as_bytes().to_vec())].into()),
        WebrootConfig::default(),
        WebrootRuntime::default(),
    ))
}

/// A webroot with an `Application.bx` and an index page.
fn app_engine(application: &str, index: &str) -> Arc<WebrootEngine<EmbeddedAssetStore>> {
    Arc::new(WebrootEngine::with_runtime(
        EmbeddedAssetStore::new(
            [
                ("Application.bx".to_string(), application.as_bytes().to_vec()),
                ("index.bxs".to_string(), index.as_bytes().to_vec()),
            ]
            .into(),
        ),
        WebrootConfig::default(),
        WebrootRuntime::default(),
    ))
}

fn body(engine: &WebrootEngine<EmbeddedAssetStore>) -> String {
    String::from_utf8(engine.handle(request("/index.bxs")).unwrap().body).unwrap()
}

#[test]
fn applications_on_different_threads_share_one_cache_of_copies() {
    matchbox_vm::bifs::cache::share_caches_between_vms();
    let writer = engine("s = { n: 1 }; cache().set( 'shared_key', s ); s.n = 2; writeOutput( 'set' );");
    let reader = engine("writeOutput( cache().get( 'shared_key' ).get().n );");
    let rejecter = engine(
        "try { cache().set( 'bad', () => 1 ); writeOutput( 'stored' ); } catch ( any e ) { writeOutput( 'rejected' ); }",
    );

    // The writer runs on its own thread, so its VM is not the reader's VM.
    let w = writer.clone();
    assert_eq!(thread::spawn(move || body(&w)).join().unwrap(), "set");

    // Another thread, another VM: it sees the copy made at set time, not the later change.
    let r = reader.clone();
    assert_eq!(thread::spawn(move || body(&r)).join().unwrap(), "1");
    assert_eq!(body(&reader), "1");

    // A value that cannot be copied is rejected loudly.
    assert_eq!(body(&rejecter), "rejected");
}

#[test]
fn many_threads_write_and_read_the_same_cache() {
    matchbox_vm::bifs::cache::share_caches_between_vms();
    let counter = engine("cache().set( 'k' & url.n, url.n ); writeOutput( cache().get( 'k' & url.n ).get() );");
    let mut workers = Vec::new();
    for n in 0..8 {
        let e = counter.clone();
        workers.push(thread::spawn(move || {
            let mut req = request("/index.bxs");
            req.query.insert("n".into(), n.to_string());
            String::from_utf8(e.handle(req).unwrap().body).unwrap()
        }));
    }
    let mut seen: Vec<String> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    seen.sort();
    assert_eq!(seen, ["0", "1", "2", "3", "4", "5", "6", "7"]);
}

#[test]
fn an_application_finds_its_own_declared_caches() {
    matchbox_vm::bifs::cache::share_caches_between_vms();
    let page = "writeOutput( cache().getName() & '|' & cache().getConfig().properties.maxObjects );";
    let named = app_engine(
        "class { this.name = 'cachesrv'; this.caches = { default: { properties: { maxObjects: 9 } } }; }",
        page,
    );
    let plain = app_engine("class { this.name = 'cachesrvother'; }", page);
    let unnamed = engine(page);
    // The first request creates the application's caches, the next ones find them.
    assert_eq!(body(&named), "cachesrv:default|9");
    assert_eq!(body(&named), "cachesrv:default|9");
    // Another application, and a program with none, get the global default cache.
    assert_eq!(body(&plain), "default|1000");
    assert_eq!(body(&unnamed), "default|1000");
    assert_eq!(body(&named), "cachesrv:default|9");
}
