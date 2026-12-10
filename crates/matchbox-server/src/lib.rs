mod app_server;
mod application;
mod application_runtime;
mod cookies;
#[cfg(not(target_family = "wasm"))]
pub mod multipart;
#[cfg(not(target_family = "wasm"))]
mod scheduler_host;
mod sessions;
#[cfg(not(target_family = "wasm"))]
pub mod static_files;
mod template_cache;
#[cfg(not(target_family = "wasm"))]
mod uploads;
mod web_context;
pub mod webroot_core;
mod websocket;
#[cfg(test)]
mod websocket_tests;

use axum::{
    body::{to_bytes, Body},
    extract::{ConnectInfo, State},
    http::{header, HeaderMap, Method, Request, StatusCode},
    response::IntoResponse,
    routing::{any, get},
    Router,
};
use clap::Parser as ClapParser;
use matchbox_compiler::{compiler::Compiler, parser};
use matchbox_vm::types::{BxVM, BxValue};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::thread;
use tokio::fs;
use webroot_core::{
    EmbeddedAssetPackage, EmbeddedAssetStore, FileSystemAssetStore, WebrootConfig, WebrootContext,
    WebrootEngine, WebrootRequest, WebrootResponse,
};
use websocket::{websocket_handler, websocket_runtime_main, WebSocketRuntimeHandle};

// Installed-module compilation needs the CLI main-thread stack budget, not Rust's 2 MiB thread default.
pub(crate) const VM_THREAD_STACK_SIZE: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct RequestData {
    pub method: String,
    pub path: String,
    pub matched_route: Option<String>,
    pub route_params: HashMap<String, String>,
    pub raw_query: Option<String>,
    pub query: HashMap<String, String>,
    pub cookies: HashMap<String, String>,
    pub headers: HashMap<String, String>,
    pub header_counts: HashMap<String, usize>,
    pub body: Vec<u8>,
    pub full_url: String,
    pub remote_addr: String,
}

pub fn request_data_from_parts(
    method: Method,
    path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Vec<u8>,
) -> RequestData {
    let mut header_map = HashMap::new();
    for (name, value) in headers.iter() {
        if let Ok(value) = value.to_str() {
            header_map
                .entry(name.as_str().to_lowercase())
                .or_insert_with(|| value.to_string());
        }
    }
    let cookie_map = header_map
        .get("cookie")
        .map(|raw| parse_cookie_header(raw))
        .unwrap_or_default();
    let query_map = query
        .map(|raw| {
            url::form_urlencoded::parse(raw.as_bytes())
                .into_owned()
                .collect::<HashMap<String, String>>()
        })
        .unwrap_or_default();
    let host = header_map
        .get("host")
        .cloned()
        .unwrap_or_else(|| "localhost".to_string());
    let full_url = if let Some(raw) = query {
        format!("http://{}{}?{}", host, path, raw)
    } else {
        format!("http://{}{}", host, path)
    };

    RequestData {
        method: method.to_string(),
        path: path.to_string(),
        remote_addr: String::new(),
        matched_route: None,
        route_params: HashMap::new(),
        raw_query: query.map(|s| s.to_string()),
        query: query_map,
        cookies: cookie_map,
        headers: header_map,
        header_counts: headers
            .keys()
            .map(|name| {
                (
                    name.as_str().to_lowercase(),
                    headers.get_all(name).iter().count(),
                )
            })
            .collect(),
        body,
        full_url,
    }
}

pub fn parse_cookie_header(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for (key, value) in webroot_core::parse_cookie_header(raw) {
        map.insert(key.clone(), value.clone());
        map.insert(key.to_lowercase(), value);
    }
    map
}

pub fn bx_to_json(vm: &dyn BxVM, value: BxValue) -> Result<JsonValue, String> {
    if value.is_null() {
        return Ok(JsonValue::Null);
    }
    if value.is_bool() {
        return Ok(JsonValue::Bool(value.as_bool()));
    }
    if value.is_int() {
        return Ok(JsonValue::from(value.as_int()));
    }
    if value.is_number() {
        return Ok(JsonValue::from(value.as_number()));
    }
    if vm.is_string_value(value) {
        return Ok(JsonValue::String(vm.to_string(value)));
    }
    if vm.is_bytes(value) {
        return Ok(JsonValue::Array(
            vm.to_bytes(value)?
                .into_iter()
                .map(JsonValue::from)
                .collect(),
        ));
    }
    if vm.is_array_value(value) {
        let id = value.as_gc_id().unwrap();
        let mut items = Vec::new();
        for index in 0..vm.array_len(id) {
            items.push(bx_to_json(vm, vm.array_get(id, index))?);
        }
        return Ok(JsonValue::Array(items));
    }
    if vm.is_struct_value(value) {
        let id = value.as_gc_id().unwrap();
        let mut object = serde_json::Map::new();
        for key in vm.struct_key_array(id) {
            object.insert(key.clone(), bx_to_json(vm, vm.struct_get(id, &key))?);
        }
        return Ok(JsonValue::Object(object));
    }
    Ok(JsonValue::String(vm.to_string(value)))
}

pub fn json_to_bx(vm: &mut dyn BxVM, value: &JsonValue) -> Result<BxValue, String> {
    json_to_bx_with_keys(vm, value, false)
}
pub(crate) fn json_to_bx_with_keys(
    vm: &mut dyn BxVM,
    value: &JsonValue,
    preserve_keys: bool,
) -> Result<BxValue, String> {
    match value {
        JsonValue::Null => Ok(BxValue::new_null()),
        JsonValue::Bool(val) => Ok(BxValue::new_bool(*val)),
        JsonValue::Number(val) => {
            if let Some(i) = val.as_i64() {
                Ok(BxValue::new_number(i as f64))
            } else {
                Ok(BxValue::new_number(
                    val.as_f64()
                        .ok_or_else(|| "Unsupported JSON number".to_string())?,
                ))
            }
        }
        JsonValue::String(val) => Ok(BxValue::new_ptr(vm.string_new(val.clone()))),
        JsonValue::Array(values) => {
            let id = vm.array_new();
            let _root = vm.retain_value(BxValue::new_ptr(id))?;
            for value in values {
                let bx = json_to_bx_with_keys(vm, value, preserve_keys)?;
                vm.array_push(id, bx);
            }
            Ok(BxValue::new_ptr(id))
        }
        JsonValue::Object(values) => {
            let id = if preserve_keys {
                vm.struct_new_with_options(&["casesensitive".into()])
            } else {
                vm.struct_new()
            };
            let _root = vm.retain_value(BxValue::new_ptr(id))?;
            for (key, value) in values {
                let bx = json_to_bx_with_keys(vm, value, preserve_keys)?;
                vm.struct_set(id, key, bx);
            }
            Ok(BxValue::new_ptr(id))
        }
    }
}

#[derive(ClapParser, Debug, Clone)]
#[command(author, version, about, long_about = None)]
pub struct Args {
    /// Port to listen on
    #[arg(short, long, default_value_t = 8080)]
    pub port: u16,

    /// Host to bind to
    #[arg(short = 'H', long, default_value = "127.0.0.1")]
    pub host: String,

    /// Web root directory
    #[arg(short, long, default_value = ".")]
    pub webroot: String,

    /// Config file path (defaults to boxlang.json in webroot)
    #[arg(short, long)]
    pub config: Option<String>,

    /// BoxLang app script to run in routed app-server mode
    #[arg(long)]
    pub app: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    #[serde(default = "default_rewrites")]
    pub rewrites: bool,
    #[serde(default = "default_rewrite_file_name")]
    pub rewrite_file_name: String,
    pub websocket: Option<websocket::WebSocketConfig>,
}

fn default_rewrites() -> bool {
    false
}
fn default_rewrite_file_name() -> String {
    "index.bxm".to_string()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            rewrites: default_rewrites(),
            rewrite_file_name: default_rewrite_file_name(),
            websocket: None,
        }
    }
}

pub struct WasiHttpWebrootPackage {
    pub engine: WebrootEngine<EmbeddedAssetStore>,
    pub config: WebrootConfig,
    pub assets: EmbeddedAssetPackage,
    pub warnings: Vec<String>,
}

pub fn prepare_wasi_http_webroot(
    webroot: impl AsRef<Path>,
    config_path: Option<&Path>,
) -> anyhow::Result<WasiHttpWebrootPackage> {
    let webroot = webroot.as_ref();
    let config_path = config_path
        .map(PathBuf::from)
        .unwrap_or_else(|| webroot.join("boxlang.json"));
    let config = read_webroot_config_sync(&config_path)?;
    let webroot_config = WebrootConfig {
        rewrites: config.rewrites,
        rewrite_file_name: config.rewrite_file_name.clone(),
    };
    let mut warnings = Vec::new();
    if config.websocket.is_some() {
        warnings.push(
            "WASI HTTP v1 does not support websocket configuration; websocket settings were ignored."
                .to_string(),
        );
    }

    validate_wasi_http_webroot(webroot)?;
    let store = EmbeddedAssetStore::from_directory(webroot)?;
    let assets = store.clone().into_package();
    Ok(WasiHttpWebrootPackage {
        engine: WebrootEngine::new(store, webroot_config.clone()),
        config: webroot_config,
        assets,
        warnings,
    })
}

fn read_webroot_config_sync(config_path: &Path) -> anyhow::Result<Config> {
    if !config_path.exists() {
        return Ok(Config::default());
    }

    let content = std::fs::read_to_string(config_path)?;
    let mut config: Config = serde_json::from_str(&content).unwrap_or_default();
    if config.rewrite_file_name.contains("..") || config.rewrite_file_name.starts_with('/') {
        config.rewrite_file_name = default_rewrite_file_name();
    }
    Ok(config)
}

fn validate_wasi_http_webroot(webroot: &Path) -> anyhow::Result<()> {
    let native_dir = webroot.join("native");
    if native_dir.is_dir() {
        anyhow::bail!(
            "WASI HTTP webroot builds do not support native fusion directories: {}",
            native_dir.display()
        );
    }
    validate_wasi_http_native_module_dirs(webroot)?;
    validate_wasi_http_sources(webroot, webroot)?;
    Ok(())
}

fn validate_wasi_http_native_module_dirs(webroot: &Path) -> anyhow::Result<()> {
    let modules_dir = webroot.join("boxlang_modules");
    if !modules_dir.is_dir() {
        return Ok(());
    }

    for entry in std::fs::read_dir(&modules_dir)? {
        let entry = entry?;
        let native_dir = entry.path().join("native");
        if native_dir.is_dir() {
            anyhow::bail!(
                "WASI HTTP webroot builds do not support native module directories: {}",
                native_dir.display()
            );
        }
    }

    Ok(())
}

fn validate_wasi_http_sources(webroot: &Path, current: &Path) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            validate_wasi_http_sources(webroot, &path)?;
            continue;
        }

        if !is_boxlang_source_path(&path) {
            continue;
        }

        let source = std::fs::read_to_string(&path)?;
        let lower = source.to_ascii_lowercase();
        let unsupported = if lower.contains("java:") {
            Some("java:")
        } else if lower.contains("rust:") {
            Some("rust:")
        } else {
            None
        };

        if let Some(feature) = unsupported {
            let relative = path.strip_prefix(webroot).unwrap_or(&path);
            anyhow::bail!(
                "WASI HTTP webroot builds do not support native interop reference '{}' in {}",
                feature,
                relative.display()
            );
        }
    }
    Ok(())
}

fn is_boxlang_source_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("bx") | Some("bxm") | Some("bxs")
    )
}

struct AppState {
    port: u16,
    engine: WebrootEngine<FileSystemAssetStore>,
    websocket: Option<Arc<WebSocketRuntimeHandle>>,
}

pub fn find_file_case_insensitive(
    parent: &std::path::Path,
    target_name: &str,
) -> Option<std::path::PathBuf> {
    if let Ok(entries) = std::fs::read_dir(parent) {
        let target_lower = target_name.to_lowercase();
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if name.to_lowercase() == target_lower {
                    return Some(entry.path());
                }
            }
        }
    }
    None
}

pub async fn run_server(args: Args) -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    // Every worker VM and application shares one cache, which holds copies of plain data.
    matchbox_vm::bifs::cache::share_caches_between_vms();
    // The scheduler service has a VM and a thread of its own, and ends with the server.
    #[cfg(not(target_family = "wasm"))]
    let scheduler = scheduler_host::SchedulerHost::start()?;
    let served = serve(args).await;
    #[cfg(not(target_family = "wasm"))]
    scheduler.stop();
    served
}

/// Serves the application or the webroot of `args` until the server is stopped.
async fn serve(args: Args) -> anyhow::Result<()> {

    if let Some(app_path) = &args.app {
        if let Err(err) = app_server::run_script_server_with_options(
            Path::new(app_path),
            None,
            args.config.as_ref().map(PathBuf::from),
        )
        .await
        {
            eprintln!("Error: {}", err);
        }
        return Ok(());
    }

    let webroot = PathBuf::from(&args.webroot)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(&args.webroot));

    let config_path = args
        .config
        .map(PathBuf::from)
        .unwrap_or_else(|| webroot.join("boxlang.json"));
    let config = if config_path.exists() {
        match fs::read_to_string(&config_path).await {
            Ok(content) => {
                let mut c: Config = serde_json::from_str(&content).unwrap_or_default();
                // Sanitize rewrite_file_name
                if c.rewrite_file_name.contains("..") || c.rewrite_file_name.starts_with('/') {
                    c.rewrite_file_name = default_rewrite_file_name();
                }
                c
            }
            Err(_) => Config::default(),
        }
    } else {
        Config::default()
    };

    let store = FileSystemAssetStore::new(webroot.clone());
    #[cfg(not(target_family = "wasm"))]
    let (runtime, store) = {
        // --config is this host's HTTP configuration. Discover module settings
        // from the webroot's boxlang.json, as for other webroot runtimes.
        let runtime = application_runtime::WebrootRuntime::from_project(webroot.clone(), None, None)?;
        let paths = runtime.module_paths()?;
        (runtime, store.with_private_paths(paths))
    };
    #[cfg(target_family = "wasm")]
    let runtime = application_runtime::WebrootRuntime::default();
    let websocket = if let Some(ws_config) = &config.websocket {
        if let Some(ws_script_path) = find_file_case_insensitive(&webroot, &ws_config.handler) {
            match std::fs::read_to_string(&ws_script_path) {
                Ok(source) => {
                    let ast = parser::parse(&source, Some(&ws_config.handler))
                        .map_err(|e| {
                            anyhow::anyhow!("Failed to parse {}: {}", ws_config.handler, e)
                        })
                        .ok();
                    let chunk = ast.and_then(|ast| {
                        let mut compiler = Compiler::new(&ws_config.handler);
                        compiler
                            .compile(&ast, &source)
                            .map_err(|e| {
                                eprintln!("Failed to compile {}: {}", ws_config.handler, e)
                            })
                            .ok()
                    });

                    if let Some(chunk) = chunk {
                        let (commands_tx, commands_rx) = mpsc::sync_channel(32);
                        let runtime = Arc::new(WebSocketRuntimeHandle::new(
                            ws_config.uri.clone(),
                            move |command| {
                                commands_tx
                                    .send(command)
                                    .map_err(|_| "WebSocket runtime stopped".to_string())
                            },
                        ));
                        let config_clone = ws_config.clone();
                        thread::Builder::new()
                            .name("matchbox-websocket-runtime".to_string())
                            .spawn(move || {
                                if let Err(err) =
                                    websocket_runtime_main(chunk, config_clone, commands_rx, None)
                                {
                                    eprintln!("WebSocket runtime stopped: {}", err);
                                }
                            })
                            .expect("Failed to spawn websocket runtime thread");
                        Some(runtime)
                    } else {
                        None
                    }
                }
                Err(e) => {
                    eprintln!("Failed to read {}: {}", ws_config.handler, e);
                    None
                }
            }
        } else {
            None
        }
    } else {
        None
    };

    let listener = tokio::net::TcpListener::bind((args.host.as_str(), args.port))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(AppState {
        port: addr.port(),
        engine: WebrootEngine::with_runtime(
            store,
            WebrootConfig {
                rewrites: config.rewrites,
                rewrite_file_name: config.rewrite_file_name.clone(),
            },
            runtime,
        ),
        websocket,
    });

    let mut router = Router::new()
        .route("/", any(handler))
        .route("/*path", any(handler));

    if let Some(runtime) = &state.websocket {
        router = router.route(
            &runtime.uri,
            get(websocket_handler).with_state(runtime.clone()),
        );
    }

    let app = router.with_state(state.clone());

    println!("MatchBox Server listening on http://{}", addr);
    println!("Web root: {}", webroot.display());
    println!(
        "Rewrites: {}",
        if config.rewrites {
            "Enabled"
        } else {
            "Disabled"
        }
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .tcp_nodelay(true)
    .with_graceful_shutdown(app_server::shutdown_signal())
    .await?;
    Ok(())
}

async fn handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request<Body>,
) -> axum::response::Response {
    let (parts, body) = request.into_parts();
    let path = match percent_encoding::percent_decode_str(parts.uri.path()).decode_utf8() {
        Ok(path) => path.into_owned(),
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let body = match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        to_bytes(body, 25 * 1024 * 1024),
    )
    .await
    {
        Ok(Ok(body)) => body.to_vec(),
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    let context = WebrootContext {
        uri: parts.uri.path().into(),
        query_string: parts.uri.query().unwrap_or_default().into(),
        protocol: format!("{:?}", parts.version),
        remote_addr: peer.ip().to_string(),
        remote_port: peer.port(),
        server_port: state.port,
        ..Default::default()
    };
    let mut request = WebrootRequest {
        method: parts.method.to_string(),
        path,
        query: url::form_urlencoded::parse(context.query_string.as_bytes())
            .into_owned()
            .collect(),
        form: HashMap::new(),
        headers: parts
            .headers
            .keys()
            .filter_map(|k| {
                parts
                    .headers
                    .get(k)?
                    .to_str()
                    .ok()
                    .map(|v| (k.as_str().into(), v.into()))
            })
            .collect(),
        body,
        ..Default::default()
    };
    // If-None-Match is a list: repeated fields mean the same as one
    // comma-separated field, so the engine must see every tag.
    let if_none_match: Vec<&str> = parts
        .headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    if if_none_match.len() > 1 {
        request
            .headers
            .insert("if-none-match".into(), if_none_match.join(", "));
    }
    if multipart::parse(&mut request).await.is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match tokio::task::spawn_blocking(move || state.engine.handle_with_context(request, context))
        .await
    {
        Ok(Ok(response)) => webroot_response_to_axum(response),
        error => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Error: {error:?}"),
        )
            .into_response(),
    }
}

fn webroot_response_to_axum(response: WebrootResponse) -> axum::response::Response {
    let status = StatusCode::from_u16(response.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut axum_response = axum::response::Response::builder()
        .status(status)
        .body(Body::from(response.body))
        .unwrap();
    for (name, value) in response.headers {
        if let (Ok(name), Ok(value)) = (
            header::HeaderName::from_bytes(name.as_bytes()),
            header::HeaderValue::from_str(&value),
        ) {
            axum_response.headers_mut().append(name, value);
        }
    }
    axum_response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_test_state(webroot: PathBuf) -> Arc<AppState> {
        Arc::new(AppState {
            port: 8080,
            engine: WebrootEngine::new(
                FileSystemAssetStore::new(webroot),
                WebrootConfig::default(),
            ),
            websocket: None,
        })
    }

    #[tokio::test]
    async fn test_not_found() {
        let temp = tempfile::tempdir().unwrap();
        let state = setup_test_state(temp.path().to_path_buf());

        let res = handler(
            State(state),
            ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            Request::builder()
                .uri("/non-existent.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .into_response();

        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_directory_index() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().to_path_buf();
        // Canonicalize the temp path to match what run_server does
        let webroot = webroot.canonicalize().unwrap();
        std::fs::write(webroot.join("index.bxm"), "<h1>Index</h1>").unwrap();

        let state = setup_test_state(webroot);

        let res = handler(
            State(state),
            ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            Request::builder().uri("/").body(Body::empty()).unwrap(),
        )
        .await
        .into_response();

        // This SHOULD be OK (Green)
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_hidden_files() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().to_path_buf().canonicalize().unwrap();
        std::fs::write(webroot.join(".env"), "SECRET=123").unwrap();

        let state = setup_test_state(webroot);

        let res = handler(
            State(state),
            ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            Request::builder().uri("/.env").body(Body::empty()).unwrap(),
        )
        .await
        .into_response();

        // Should be 403 Forbidden
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn test_directory_traversal() {
        let temp_root = tempfile::tempdir().unwrap();
        let webroot = temp_root.path().join("webroot");
        std::fs::create_dir(&webroot).unwrap();
        let webroot = webroot.canonicalize().unwrap();

        // File outside webroot
        std::fs::write(temp_root.path().join("outside.txt"), "outside").unwrap();

        let state = setup_test_state(webroot);

        let res = handler(
            State(state),
            ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            Request::builder()
                .uri("/../outside.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .into_response();

        // Should be 403 Forbidden
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn test_url_rewrites() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().to_path_buf().canonicalize().unwrap();
        std::fs::write(webroot.join("index.bxm"), "<h1>Index</h1>").unwrap();

        let state = Arc::new(AppState {
            port: 8080,
            engine: WebrootEngine::new(
                FileSystemAssetStore::new(webroot),
                WebrootConfig {
                    rewrites: true,
                    rewrite_file_name: "index.bxm".to_string(),
                },
            ),
            websocket: None,
        });

        let res = handler(
            State(state),
            ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            Request::builder()
                .uri("/non-existent")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .into_response();

        // Should be 200 OK because of rewrite
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_encode_for_html_renders_markup_as_text() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().to_path_buf().canonicalize().unwrap();
        std::fs::write(
            webroot.join("index.bxm"),
            r#"<bx:script>payload = "<script>alert('xss')</script> & <b>bold</b>";</bx:script>
<bx:output><p>#encodeForHTML( payload )#</p><p>#htmlEditFormat( payload )#</p></bx:output>"#,
        )
        .unwrap();

        let state = setup_test_state(webroot);

        let res = handler(
            State(state),
            ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            Request::builder().uri("/").body(Body::empty()).unwrap(),
        )
        .await
        .into_response();

        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();

        let encoded = "&lt;script&gt;alert('xss')&lt;/script&gt; &amp; &lt;b&gt;bold&lt;/b&gt;";
        assert_eq!(
            body.matches(encoded).count(),
            2,
            "both names should encode: {body}"
        );
        assert!(
            !body.contains("<script>"),
            "raw markup leaked into the page: {body}"
        );
        assert!(
            !body.contains("<b>bold"),
            "raw markup leaked into the page: {body}"
        );
    }

    #[test]
    fn test_prepare_wasi_http_webroot_warns_and_ignores_websocket_config() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().to_path_buf().canonicalize().unwrap();
        std::fs::write(webroot.join("index.bxm"), "<bx:output>wasi</bx:output>").unwrap();
        std::fs::write(
            webroot.join("boxlang.json"),
            r#"{
                "rewrites": true,
                "rewriteFileName": "index.bxm",
                "websocket": {
                    "uri": "/ws",
                    "handler": "WebSocket.bx",
                    "listenerClass": "EchoListener",
                    "listenerState": {}
                }
            }"#,
        )
        .unwrap();

        let package = prepare_wasi_http_webroot(&webroot, None).unwrap();
        let response = package
            .engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/missing".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();

        assert!(package.config.rewrites);
        assert_eq!(package.warnings.len(), 1);
        assert!(package.warnings[0].contains("websocket"));
        assert_eq!(String::from_utf8(response.body).unwrap(), "wasi");
    }

    #[test]
    fn test_prepare_wasi_http_webroot_rejects_native_directory() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().to_path_buf().canonicalize().unwrap();
        std::fs::write(webroot.join("index.bxm"), "<bx:output>wasi</bx:output>").unwrap();
        std::fs::create_dir(webroot.join("native")).unwrap();

        let err = match prepare_wasi_http_webroot(&webroot, None) {
            Ok(_) => panic!("expected native directory to be rejected"),
            Err(err) => err,
        };

        assert!(err.to_string().contains("native"));
        assert!(err.to_string().contains("WASI HTTP"));
    }

    #[test]
    fn test_prepare_wasi_http_webroot_rejects_native_module_directory() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().to_path_buf().canonicalize().unwrap();
        std::fs::write(webroot.join("index.bxm"), "<bx:output>wasi</bx:output>").unwrap();
        let module_native = webroot
            .join("boxlang_modules")
            .join("crypto")
            .join("native");
        std::fs::create_dir_all(&module_native).unwrap();

        let err = match prepare_wasi_http_webroot(&webroot, None) {
            Ok(_) => panic!("expected native module directory to be rejected"),
            Err(err) => err,
        };

        assert!(err.to_string().contains("native module"));
        assert!(err.to_string().contains("WASI HTTP"));
    }

    #[test]
    fn test_prepare_wasi_http_webroot_rejects_java_interop_imports() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().to_path_buf().canonicalize().unwrap();
        std::fs::write(
            webroot.join("index.bxs"),
            "import java:java.util.ArrayList as List;\nwriteOutput(\"bad\");",
        )
        .unwrap();

        let err = match prepare_wasi_http_webroot(&webroot, None) {
            Ok(_) => panic!("expected Java interop import to be rejected"),
            Err(err) => err,
        };

        assert!(err.to_string().contains("java:"));
        assert!(err.to_string().contains("WASI HTTP"));
        assert!(err.to_string().contains("index.bxs"));
    }

    #[test]
    fn test_prepare_wasi_http_webroot_rejects_rust_interop_imports() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().to_path_buf().canonicalize().unwrap();
        std::fs::write(
            webroot.join("index.bxs"),
            "import rust:crypto.Vault;\nwriteOutput(\"bad\");",
        )
        .unwrap();

        let err = match prepare_wasi_http_webroot(&webroot, None) {
            Ok(_) => panic!("expected Rust interop import to be rejected"),
            Err(err) => err,
        };

        assert!(err.to_string().contains("rust:"));
        assert!(err.to_string().contains("WASI HTTP"));
        assert!(err.to_string().contains("index.bxs"));
    }

    #[tokio::test]
    async fn adapter_matches_if_none_match_across_repeated_header_fields() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(webroot.join("app.js"), "console.log(1);").unwrap();
        let state = setup_test_state(webroot);

        let initial = handler(
            State(state.clone()),
            ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            Request::builder()
                .uri("/app.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(initial.status(), StatusCode::OK);
        let etag = initial.headers().get("etag").unwrap().clone();

        // Repeated list-valued fields are equivalent to one comma-separated field.
        // The current tag is in the second field, not the first one.
        let request = Request::builder()
            .uri("/app.js")
            .header("if-none-match", "\"outdated\"")
            .header("if-none-match", etag.clone())
            .body(Body::empty())
            .unwrap();
        assert_eq!(request.headers().get_all("if-none-match").iter().count(), 2);

        let response = handler(
            State(state),
            ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            request,
        )
        .await;

        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(response.headers().get("etag"), Some(&etag));
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn adapter_returns_304_with_etag_and_empty_body() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().to_path_buf().canonicalize().unwrap();
        std::fs::write(webroot.join("app.js"), "console.log(1);").unwrap();
        let state = setup_test_state(webroot);

        // 1st request: 200 + ETag
        let res = handler(
            State(state.clone()),
            ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            Request::builder()
                .uri("/app.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .into_response();
        assert_eq!(res.status(), StatusCode::OK);
        let etag = res
            .headers()
            .get("etag")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        // 2nd request with If-None-Match (any casing; the adapter lowercases names)
        let res = handler(
            State(state.clone()),
            ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            Request::builder()
                .uri("/app.js")
                .header("If-None-Match", etag.as_str())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .into_response();
        assert_eq!(res.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(res.headers().get("etag").unwrap().to_str().unwrap(), etag);
        assert!(
            res.headers().get("content-type").is_none(),
            "304 must not claim a content type"
        );
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(body.is_empty());
    }
}
