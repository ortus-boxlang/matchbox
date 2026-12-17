//! The web session against what BoxLang 1.20.1's MiniServer does for the same application (recorded with `curl`):
//! the id, the keys, the cookie, the reuse of a session by its cookie, `sessionRotate()` and `sessionInvalidate()`.

use matchbox_server::webroot_core::{EmbeddedAssetStore, WebrootConfig, WebrootEngine, WebrootRequest, WebrootResponse, WebrootRuntime};
use std::collections::HashMap;

/// The application BoxLang was probed with.
const APPLICATION: &str = "class { this.name = 'webapp'; this.sessionManagement = true; this.sessionTimeout = createTimeSpan( 0, 0, 0, 1 ); }";

/// A page that shows the session and counts the visits.
const INDEX: &str = "writeOutput( 'id=' & session.sessionId & chr(10) );\
    writeOutput( 'jsessionID=' & session.jsessionID & chr(10) );\
    writeOutput( 'keys=' & structKeyList( session ) & chr(10) );\
    session.hits = ( session.hits ?: 0 ) + 1;\
    writeOutput( 'hits=' & session.hits & chr(10) );\
    writeOutput( 'cookie keys=' & structKeyList( cookie ) );";

/// A page that rotates the session.
const ROTATE: &str = "before = session.sessionId; sessionRotate(); writeOutput( 'rotated=' & ( before != session.sessionId ) & ' hits=' & ( session.hits ?: 'none' ) );";

/// A page that invalidates the session.
const INVALIDATE: &str = "before = session.sessionId; sessionInvalidate(); writeOutput( 'invalidated=' & ( before != session.sessionId ) & ' hits=' & ( session.hits ?: 'none' ) );";

/// An engine serving the application with the pages above.
fn engine() -> WebrootEngine<EmbeddedAssetStore> {
    let files = [("Application.bx", APPLICATION), ("index.bxs", INDEX), ("rotate.bxs", ROTATE), ("invalidate.bxs", INVALIDATE)];
    WebrootEngine::with_runtime(
        EmbeddedAssetStore::new(files.iter().map(|(path, source)| (path.to_string(), source.as_bytes().to_vec())).collect()),
        WebrootConfig::default(),
        WebrootRuntime::default(),
    )
}

/// A GET of `path`, with the cookie header `cookie` when there is one.
fn get(engine: &WebrootEngine<EmbeddedAssetStore>, path: &str, cookie: Option<&str>) -> WebrootResponse {
    engine
        .handle(WebrootRequest {
            method: "GET".into(),
            path: path.into(),
            headers: cookie.map(|value| HashMap::from([("cookie".into(), value.into())])).unwrap_or_default(),
            ..Default::default()
        })
        .unwrap()
}

/// The value of the `Set-Cookie` header of a response.
fn set_cookie(response: &WebrootResponse) -> String {
    response.headers.iter().find(|(name, _)| name == "set-cookie").map(|(_, value)| value.clone()).expect("a Set-Cookie header")
}

/// The `name=value` part of a `Set-Cookie` header.
fn cookie_pair(header: &str) -> String {
    header.split(';').next().unwrap().to_string()
}

/// The text of a response body.
fn text(response: &WebrootResponse) -> String {
    String::from_utf8_lossy(&response.body).into_owned()
}

#[test]
fn a_new_session_has_the_keys_the_id_and_the_cookie_of_boxlang() {
    let engine = engine();
    let first = get(&engine, "/index.bxs", None);
    let header = set_cookie(&first);
    let uuid = header.strip_prefix("jsessionid=").and_then(|rest| rest.split(';').next()).expect("a jsessionid cookie");
    assert_eq!(uuid.len(), 36, "{header}");
    // BoxLang: `jsessionid=<uuid>; Path=/; HttpOnly; Expires=<30 years on>; SameSite=Lax`.
    for attribute in ["Path=/", "HttpOnly", "SameSite=Lax"] {
        assert!(header.contains(attribute), "{header}");
    }
    assert!(header.contains("Expires="), "{header}");
    let body = text(&first);
    assert!(body.contains(&format!("id=webapp:{uuid}\n")), "{body}");
    assert!(body.contains(&format!("jsessionID={uuid}\n")), "{body}");
    assert!(body.contains("keys=lastVisit,sessionId,jsessionID,timeCreated\n"), "{body}");
    // The cookie scope holds what the request brought: nothing on the first request.
    assert!(body.ends_with("cookie keys="), "{body}");
}

#[test]
fn the_cookie_brings_the_session_back() {
    let engine = engine();
    let cookie = cookie_pair(&set_cookie(&get(&engine, "/index.bxs", None)));
    let second = text(&get(&engine, "/index.bxs", Some(&cookie)));
    assert!(second.contains("hits=2\n"), "{second}");
    assert!(second.contains("keys=lastVisit,sessionId,jsessionID,hits,timeCreated\n"), "{second}");
    assert!(second.ends_with("cookie keys=jsessionid"), "{second}");
}

#[test]
fn rotating_keeps_the_data_under_a_new_id() {
    let engine = engine();
    let cookie = cookie_pair(&set_cookie(&get(&engine, "/index.bxs", None)));
    let rotated = get(&engine, "/rotate.bxs", Some(&cookie));
    assert_eq!(text(&rotated), "rotated=true hits=1");
    let new_cookie = cookie_pair(&set_cookie(&rotated));
    assert_ne!(new_cookie, cookie);
    assert!(text(&get(&engine, "/index.bxs", Some(&new_cookie))).contains("hits=2\n"));
}

#[test]
fn invalidating_drops_the_data() {
    let engine = engine();
    let cookie = cookie_pair(&set_cookie(&get(&engine, "/index.bxs", None)));
    let invalidated = get(&engine, "/invalidate.bxs", Some(&cookie));
    assert_eq!(text(&invalidated), "invalidated=true hits=none");
    assert_ne!(cookie_pair(&set_cookie(&invalidated)), cookie);
}

#[test]
fn an_expired_session_comes_back_new_under_the_same_id() {
    let engine = engine();
    let cookie = cookie_pair(&set_cookie(&get(&engine, "/index.bxs", None)));
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let again = get(&engine, "/index.bxs", Some(&cookie));
    // BoxLang: the cookie's id is kept, the data is gone.
    assert_eq!(cookie_pair(&set_cookie(&again)), cookie);
    assert!(text(&again).contains("hits=1\n"));
}
