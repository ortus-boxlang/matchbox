use super::application_runtime::RenderJob;
pub use super::application_runtime::WebrootRuntime;
use anyhow::{Context, Result, bail, ensure};
use matchbox_compiler::{compiler::Compiler, parser};
use matchbox_vm::types::{BxVM, BxValue};
use matchbox_vm::vm::VM;
use matchbox_vm::vm::chunk::Chunk;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WebrootConfig {
    pub rewrites: bool,
    pub rewrite_file_name: String,
}

impl Default for WebrootConfig {
    fn default() -> Self {
        Self {
            rewrites: false,
            rewrite_file_name: "index.bxm".to_string(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct WebrootRequest {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub form: HashMap<String, String>,
    pub form_arrays: HashMap<String, Vec<String>>,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    #[cfg(not(target_family = "wasm"))]
    pub uploads: Vec<crate::multipart::UploadedFile>,
}

/// Transport metadata supplied by an HTTP host, separate from the resolved asset path.
#[derive(Clone, Debug)]
pub struct WebrootContext {
    pub debug: bool,
    pub uri: String,
    pub script_name: String,
    pub query_string: String,
    pub protocol: String,
    pub scheme: String,
    pub remote_addr: String,
    pub remote_port: u16,
    pub server_port: u16,
}

impl Default for WebrootContext {
    fn default() -> Self {
        Self {
            debug: false,
            uri: String::new(),
            script_name: String::new(),
            query_string: String::new(),
            protocol: "HTTP/1.1".into(),
            scheme: "http".into(),
            remote_addr: String::new(),
            remote_port: 0,
            server_port: 8080,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebrootResponse {
    pub status: u16,
    /// Repeated fields (including Set-Cookie) remain separate and ordered.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

pub trait AssetStore {
    fn metadata(&self, relative_path: &str) -> Result<Option<AssetMetadata>>;
    fn read(&self, relative_path: &str) -> Result<Option<Vec<u8>>>;

    fn compiled_template(&self, _relative_path: &str) -> Result<Option<Chunk>> {
        Ok(None)
    }

    fn source_path(&self, relative_path: &str) -> Result<String> {
        Ok(relative_path.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetMetadata {
    pub is_dir: bool,
}

#[derive(Clone, Debug)]
pub struct FileSystemAssetStore {
    root: PathBuf,
    private_paths: Vec<PathBuf>,
}

impl FileSystemAssetStore {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            private_paths: Vec::new(),
        }
    }

    pub(crate) fn with_private_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.private_paths = paths;
        self
    }

    fn full_path(&self, relative_path: &str) -> std::io::Result<PathBuf> {
        let mut full = self.root.clone();
        if !relative_path.is_empty() {
            for component in Path::new(relative_path).components() {
                match component {
                    Component::Normal(part) => full.push(part),
                    Component::CurDir => {}
                    _ => return Err(std::io::ErrorKind::InvalidInput.into()),
                }
            }
        }
        if !self.private_paths.is_empty() {
            let resolved = full.canonicalize()?;
            if self.private_paths.iter().any(|path| resolved.starts_with(path)) {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            return Ok(resolved);
        }
        Ok(full)
    }
}

impl AssetStore for FileSystemAssetStore {
    fn source_path(&self, relative_path: &str) -> Result<String> {
        Ok(self
            .full_path(relative_path)?
            .to_string_lossy()
            .into_owned())
    }

    fn metadata(&self, relative_path: &str) -> Result<Option<AssetMetadata>> {
        match self.full_path(relative_path).and_then(std::fs::metadata) {
            Ok(metadata) => Ok(Some(AssetMetadata {
                is_dir: metadata.is_dir(),
            })),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn read(&self, relative_path: &str) -> Result<Option<Vec<u8>>> {
        match self.full_path(relative_path).and_then(std::fs::read) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct EmbeddedAssetStore {
    files: HashMap<String, Vec<u8>>,
    compiled_templates: HashMap<String, Chunk>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct EmbeddedAssetPackage {
    pub files: HashMap<String, Vec<u8>>,
    pub compiled_templates: HashMap<String, Chunk>,
}

impl EmbeddedAssetStore {
    pub fn new(files: HashMap<String, Vec<u8>>) -> Self {
        Self {
            files: files
                .into_iter()
                .map(|(path, bytes)| (normalize_embedded_asset_path(&path), bytes))
                .collect(),
            compiled_templates: HashMap::new(),
        }
    }

    pub fn from_directory(root: &Path) -> Result<Self> {
        let mut files = HashMap::new();
        collect_embedded_files(root, root, &mut files)?;
        let mut compiled_templates = HashMap::new();
        for (path, bytes) in &files {
            if is_template_path(path) {
                let source = String::from_utf8(bytes.clone())?;
                compiled_templates.insert(
                    path.clone(),
                    compile_template(path, &source)
                        .with_context(|| format!("Failed to compile embedded template {path}"))?,
                );
            }
        }

        Ok(Self {
            files,
            compiled_templates,
        })
    }

    pub fn into_package(self) -> EmbeddedAssetPackage {
        EmbeddedAssetPackage {
            files: self.files,
            compiled_templates: self.compiled_templates,
        }
    }

    pub fn from_package(package: EmbeddedAssetPackage) -> Self {
        Self {
            files: package
                .files
                .into_iter()
                .map(|(path, bytes)| (normalize_embedded_asset_path(&path), bytes))
                .collect(),
            compiled_templates: package
                .compiled_templates
                .into_iter()
                .map(|(path, chunk)| (normalize_embedded_asset_path(&path), chunk))
                .collect(),
        }
    }
}

impl AssetStore for EmbeddedAssetStore {
    fn metadata(&self, relative_path: &str) -> Result<Option<AssetMetadata>> {
        let path = normalize_embedded_asset_path(relative_path);
        if self.files.contains_key(&path) {
            return Ok(Some(AssetMetadata { is_dir: false }));
        }

        let prefix = if path.is_empty() {
            String::new()
        } else {
            format!("{}/", path)
        };
        if self.files.keys().any(|key| key.starts_with(&prefix)) {
            return Ok(Some(AssetMetadata { is_dir: true }));
        }

        Ok(None)
    }

    fn read(&self, relative_path: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .files
            .get(&normalize_embedded_asset_path(relative_path))
            .cloned())
    }

    fn compiled_template(&self, relative_path: &str) -> Result<Option<Chunk>> {
        Ok(self
            .compiled_templates
            .get(&normalize_embedded_asset_path(relative_path))
            .cloned())
    }
}

pub struct WebrootEngine<S> {
    store: Arc<S>,
    config: WebrootConfig,
    runtime: WebrootRuntime,
    scope_id: String,
}

impl<S: AssetStore + Send + Sync + 'static> WebrootEngine<S> {
    pub fn new(store: S, config: WebrootConfig) -> Self {
        Self::with_runtime(store, config, WebrootRuntime::default())
    }

    pub fn with_runtime(store: S, config: WebrootConfig, runtime: WebrootRuntime) -> Self {
        Self {
            store: Arc::new(store),
            config,
            runtime,
            scope_id: uuid::Uuid::new_v4().to_string(),
        }
    }

    pub fn handle(&self, request: WebrootRequest) -> Result<WebrootResponse> {
        self.handle_with_context(request, WebrootContext::default())
    }

    pub fn handle_with_context(
        &self,
        request: WebrootRequest,
        context: WebrootContext,
    ) -> Result<WebrootResponse> {
        #[cfg(not(target_family = "wasm"))]
        let _uploads = crate::multipart::Cleanup(request.uploads.clone());
        let method = request.method.to_ascii_uppercase();
        if matches!(method.as_str(), "TRACE" | "TRACK") {
            return Ok(text_response(405, "Method Not Allowed"));
        }

        let relative_path = match normalize_request_path(&request.path) {
            Ok(path) => path,
            Err(_) => {
                return Ok(text_response(
                    403,
                    "Forbidden: Directory traversal attempt.",
                ));
            }
        };
        if contains_hidden_segment(&relative_path) {
            return Ok(text_response(
                403,
                "Forbidden: Access to hidden files is denied.",
            ));
        }

        let mut asset_path = relative_path;
        if self
            .store
            .metadata(&asset_path)?
            .map(|metadata| metadata.is_dir)
            .unwrap_or(false)
        {
            asset_path =
                first_existing_index(self.store.as_ref(), &asset_path)?.unwrap_or(asset_path);
        }

        let extension = Path::new(&asset_path)
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(extension.as_str(), "bx" | "cfm" | "cfc" | "cfs" | "cfml") {
            return Ok(text_response(501, "Unsupported executable source type"));
        }
        let bytes = self.read_or_rewrite(&mut asset_path)?;
        let mut response = if is_template_path(&asset_path) {
            self.render_template(&asset_path, request, context)?
        } else {
            let Some(bytes) = bytes else {
                return Ok(text_response(404, "Not Found"));
            };
            if !matches!(method.as_str(), "GET" | "HEAD" | "POST") {
                return Ok(text_response(405, "Method Not Allowed"));
            }
            let etag = matches!(method.as_str(), "GET" | "HEAD").then(|| content_etag(&bytes));
            if let Some(etag) = &etag {
                let matched = request
                    .headers
                    .get("if-none-match")
                    .is_some_and(|value| if_none_match_matches(value, etag));
                if matched {
                    // 304: no body, no Content-Type and no Content-Length, only the validator
                    return Ok(WebrootResponse {
                        status: 304,
                        headers: vec![("etag".to_string(), etag.clone())],
                        body: Vec::new(),
                    });
                }
            }
            let mut headers = vec![(
                "content-type".to_string(),
                mime_guess::from_path(&asset_path)
                    .first_or_octet_stream()
                    .to_string(),
            )];
            if let Some(etag) = etag {
                headers.push(("etag".to_string(), etag));
            }
            WebrootResponse {
                status: 200,
                headers,
                body: bytes,
            }
        };

        if !response
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        {
            response
                .headers
                .push(("content-length".into(), response.body.len().to_string()));
        }
        if response.status == 204 {
            response
                .headers
                .retain(|(name, _)| !name.eq_ignore_ascii_case("content-length"));
        }
        if method == "HEAD" || response.status == 204 || response.status == 304 {
            response.body.clear();
        }
        Ok(response)
    }

    fn read_or_rewrite(&self, asset_path: &mut String) -> Result<Option<Vec<u8>>> {
        if let Some(bytes) = self.store.read(asset_path)? {
            return Ok(Some(bytes));
        }

        if self.config.rewrites {
            let rewrite_path = normalize_request_path(&self.config.rewrite_file_name)?;
            *asset_path = rewrite_path;
            return self.store.read(asset_path);
        }

        Ok(None)
    }

    fn render_template(
        &self,
        asset_path: &str,
        request: WebrootRequest,
        context: WebrootContext,
    ) -> Result<WebrootResponse> {
        let result = self.runtime.render(RenderJob {
            store: self.store.clone(),
            asset_path: asset_path.into(),
            scope_id: self.scope_id.clone(),
            request,
            context,
        })?;
        Ok(result.response)
    }
}

pub(crate) fn insert_scope(vm: &mut VM, name: &str, values: &HashMap<String, String>) -> usize {
    let scope_id = vm.struct_new();
    vm.struct_set_scope(scope_id, name);
    vm.insert_global(name.to_string(), BxValue::new_ptr(scope_id));
    let mut entries: Vec<_> = values.iter().collect();
    if name == "cgi" {
        // A CGI variable the request does not have reads as an empty string.
        vm.struct_set_empty_missing(scope_id);
        // Reuse shape transitions for identical CGI field sets across requests.
        entries.sort_unstable_by_key(|(key, _)| *key);
    }
    for (key, value) in entries {
        let value_id = vm.string_new(value.clone());
        vm.struct_set(scope_id, key, BxValue::new_ptr(value_id));
    }
    scope_id
}

pub(crate) fn parse_cookie_header(raw: &str) -> HashMap<String, String> {
    let mut cookies = HashMap::new();
    for part in raw.split(';') {
        let mut kv = part.splitn(2, '=');
        if let (Some(key), Some(value)) = (kv.next(), kv.next()) {
            let value = value.trim();
            let bytes = value.as_bytes();
            let valid = bytes.iter().enumerate().all(|(index, byte)| {
                *byte != b'%'
                    || (bytes.get(index + 1).is_some_and(u8::is_ascii_hexdigit)
                        && bytes.get(index + 2).is_some_and(u8::is_ascii_hexdigit))
            });
            let value = if valid {
                percent_encoding::percent_decode_str(&value.replace('+', " "))
                    .decode_utf8_lossy()
                    .into_owned()
            } else {
                value.to_owned()
            };
            cookies.insert(key.trim().to_string(), value);
        }
    }
    cookies
}

pub(crate) type ParameterValues = (HashMap<String, String>, HashMap<String, Vec<String>>);
pub(crate) fn parameter_values(raw: &[u8], keep_empty: bool) -> ParameterValues {
    let mut values = HashMap::<String, String>::new();
    let mut arrays = HashMap::<String, Vec<String>>::new();
    for (name, value) in url::form_urlencoded::parse(raw) {
        if let Some(name) = name.strip_suffix("[]") {
            arrays
                .entry(name.into())
                .or_default()
                .push(value.into_owned());
        } else {
            values
                .entry(name.into_owned())
                .and_modify(|previous| {
                    if keep_empty || !value.is_empty() {
                        if keep_empty || !previous.is_empty() {
                            previous.push(',');
                        }
                        previous.push_str(&value);
                    }
                })
                .or_insert(value.into_owned());
        }
    }
    (values, arrays)
}
pub(crate) fn insert_parameter_scope(vm: &mut VM, name: &str, parameters: ParameterValues) {
    let scope = insert_scope(vm, name, &parameters.0);
    for (name, values) in parameters.1 {
        let array = vm.array_new();
        vm.struct_set(scope, &name, BxValue::new_ptr(array));
        for value in values {
            let value = vm.string_new(value);
            vm.array_push(array, BxValue::new_ptr(value));
        }
    }
}
pub(crate) fn form_scope_from_request(request: &WebrootRequest) -> ParameterValues {
    let (mut values, arrays) = if !request.form.is_empty() || !request.form_arrays.is_empty() {
        (request.form.clone(), request.form_arrays.clone())
    } else if request.headers.get("content-type").is_some_and(|value| {
        value
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/x-www-form-urlencoded")
    }) {
        parameter_values(&request.body, false)
    } else {
        (HashMap::new(), HashMap::new())
    };
    if request.method.eq_ignore_ascii_case("POST") {
        let keys = values
            .keys()
            .chain(arrays.keys())
            .cloned()
            .collect::<Vec<_>>()
            .join(",");
        values.insert("fieldnames".into(), keys);
    }
    (values, arrays)
}

pub(crate) fn compile_template(asset_path: &str, source: &str) -> Result<Chunk> {
    let ast = if asset_path.ends_with(".bxm") {
        parser::parse_bxm(source, Some(asset_path))?
    } else {
        parser::parse(source, Some(asset_path))?
    };
    let mut compiler = Compiler::new(asset_path);
    compiler.compile(&ast, source)
}

/// Opt-in trust of the first X-Forwarded-* values, matching MiniServer's proxy handler.
/// Enable only behind a proxy that overwrites these headers; never infer trust from their presence.
pub fn apply_proxy_headers(
    request: &mut WebrootRequest,
    context: &mut WebrootContext,
) -> Result<()> {
    let first = |name: &str| {
        request
            .headers
            .get(name)
            .map(|value| value.split(',').next().unwrap_or("").trim().to_string())
    };
    let remote = first("x-forwarded-for");
    let scheme = first("x-forwarded-proto");
    let host = first("x-forwarded-host");
    let port = first("x-forwarded-port");
    if let Some(remote) = remote {
        ensure!(
            !remote.is_empty()
                && (remote.parse::<std::net::IpAddr>().is_ok()
                    || remote
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))),
            "Invalid forwarded client address"
        );
        context.remote_addr = remote;
        context.remote_port = 0;
    }
    if let Some(scheme) = scheme {
        ensure!(
            !scheme.is_empty()
                && scheme
                    .bytes()
                    .enumerate()
                    .all(|(index, byte)| byte.is_ascii_alphabetic()
                        || (index > 0 && (byte.is_ascii_digit() || b"+-.".contains(&byte)))),
            "Invalid forwarded scheme"
        );
        context.scheme = scheme.to_ascii_lowercase();
    }
    if let Some(host) = host {
        ensure!(
            !host.is_empty() && !host.contains('@'),
            "Invalid forwarded host"
        );
        let authority = host
            .parse::<http::uri::Authority>()
            .context("Invalid forwarded host")?;
        ensure!(
            authority.port().is_none() || authority.port_u16().is_some(),
            "Invalid forwarded host port"
        );
        let port = if let Some(value) = authority.port_u16() {
            Some(value)
        } else {
            port.map(|value| value.parse::<u16>())
                .transpose()
                .context("Invalid forwarded port")?
        };
        ensure!(port != Some(0), "Invalid forwarded port");
        let default = if context.scheme == "https" { 443 } else { 80 };
        context.server_port = port.unwrap_or(default);
        let host = authority.host();
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        let host = if let Some(port) = port.filter(|port| *port != default) {
            format!("{host}:{port}")
        } else {
            host
        };
        request.headers.insert("host".into(), host);
    }
    Ok(())
}

pub(crate) fn cgi_scope_from_request(
    request: &WebrootRequest,
    asset_path: &str,
    context: &WebrootContext,
) -> HashMap<String, String> {
    let host = request
        .headers
        .get("host")
        .cloned()
        .unwrap_or_else(|| "localhost:8080".to_string());
    let authority = host.parse::<http::uri::Authority>().ok();
    let server_name = authority
        .as_ref()
        .map(|a| a.host().trim_matches(['[', ']']).to_string())
        .unwrap_or_else(|| host.clone());
    let server_port = authority
        .as_ref()
        .and_then(|a| a.port_u16())
        .unwrap_or(context.server_port)
        .to_string();
    let uri = if context.uri.is_empty() {
        &request.path
    } else {
        &context.uri
    };
    let script_name = if context.script_name.is_empty() {
        format!("/{asset_path}")
    } else {
        context.script_name.clone()
    };
    let mut cgi = HashMap::from([
        (
            "request_method".to_string(),
            request.method.to_ascii_uppercase(),
        ),
        ("script_name".to_string(), script_name),
        ("path_info".to_string(), String::new()),
        ("query_string".to_string(), context.query_string.clone()),
        (
            "request_url".to_string(),
            format!("{}://{}{}", context.scheme, host, uri),
        ),
        ("server_protocol".to_string(), context.protocol.clone()),
        ("remote_addr".to_string(), context.remote_addr.clone()),
        ("remote_host".to_string(), context.remote_addr.clone()),
        ("remote_port".to_string(), context.remote_port.to_string()),
        (
            "https".to_string(),
            if context.scheme == "https" {
                "on"
            } else {
                "off"
            }
            .into(),
        ),
        ("server_name".to_string(), server_name),
        ("server_port".to_string(), server_port),
        ("http_host".to_string(), host),
        (
            "content_type".to_string(),
            request
                .headers
                .get("content-type")
                .cloned()
                .unwrap_or_default(),
        ),
        ("content_length".to_string(), request.body.len().to_string()),
    ]);
    for (name, value) in &request.headers {
        cgi.insert(
            format!("http_{}", name.to_ascii_lowercase().replace('-', "_")),
            value.clone(),
        );
    }
    cgi
}

fn normalize_request_path(path: &str) -> Result<String> {
    let path = path
        .split('?')
        .next()
        .unwrap_or(path)
        .trim_start_matches('/');
    let mut parts = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().to_string()),
            Component::CurDir => {}
            Component::RootDir => {}
            _ => bail!("Invalid webroot path"),
        }
    }
    Ok(parts.join("/"))
}

fn normalize_embedded_asset_path(path: &str) -> String {
    path.trim_start_matches('/').to_string()
}

fn collect_embedded_files(
    root: &Path,
    current: &Path,
    files: &mut HashMap<String, Vec<u8>>,
) -> Result<()> {
    for entry in std::fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_embedded_files(root, &path, files)?;
            continue;
        }
        if path.is_file() {
            let relative = path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            files.insert(relative, std::fs::read(&path)?);
        }
    }
    Ok(())
}

fn contains_hidden_segment(path: &str) -> bool {
    path.split('/')
        .any(|part| part.starts_with('.') && !part.is_empty())
}

fn first_existing_index<S: AssetStore>(store: &S, dir: &str) -> Result<Option<String>> {
    for index in ["index.bxm", "index.bxs"] {
        let candidate = if dir.is_empty() {
            index.to_string()
        } else {
            format!("{}/{}", dir, index)
        };
        if store.metadata(&candidate)?.is_some() {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn is_template_path(path: &str) -> bool {
    path.ends_with(".bxm") || path.ends_with(".bxs")
}

fn content_etag(bytes: &[u8]) -> String {
    let hex: String = Sha256::digest(bytes).iter().map(|b| format!("{:02x}", b)).collect();
    format!("\"{}\"", hex)
}
fn if_none_match_matches(header: &str, etag: &str) -> bool {
    let header = header.trim();
    if header == "*" {
        return true;
    }
    let current = etag.strip_prefix("W/").unwrap_or(etag);
    header
        .split(',')
        .map(str::trim)
        .filter(|candidate| !candidate.is_empty())
        .any(|candidate| candidate.strip_prefix("W/").unwrap_or(candidate) == current)
}
pub(crate) fn text_response(status: u16, body: &str) -> WebrootResponse {
    WebrootResponse {
        status,
        headers: if status == 405 {
            vec![("allow".into(), "GET, HEAD, POST".into())]
        } else {
            Vec::new()
        },
        body: body.as_bytes().to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_is_quoted_sha256_and_stable() {
        let a = content_etag(b"body {color: red;}");
        assert!(a.starts_with('"') && a.ends_with('"'));
        assert_eq!(a.len(), 66);
        assert_eq!(a, content_etag(b"body {color: red;}"));
        assert_ne!(a, content_etag(b"body {color: blue;}"));
    }
    #[test]
    fn if_none_match_matches_works() {
        let tag = "\"abc\"";
        assert!(if_none_match_matches("\"abc\"", tag));
        assert!(if_none_match_matches("W/\"abc\"", tag));
        assert!(if_none_match_matches("\"x\", \"abc\"", tag));
        assert!(if_none_match_matches("\"x\",W/\"abc\"", tag));
        assert!(if_none_match_matches("*", tag));
        assert!(if_none_match_matches("  *  ", tag));
        assert!(!if_none_match_matches("\"abd\"", tag));
        assert!(!if_none_match_matches("abc", tag));
        assert!(!if_none_match_matches("", tag));
        assert!(!if_none_match_matches("w/\"abc\"", tag));
        assert!(if_none_match_matches("\t\"abc\"\t", tag));
        assert!(if_none_match_matches("\"abc\",", tag));
        assert!(if_none_match_matches("\"abc\", \"abc\"", tag));
        assert!(if_none_match_matches("\"abc\"", "W/\"abc\""));
    }

    const CSS: &str = "body {color: red;}";

    /// Value of the first response header named `name` (names are stored lowercase).
    fn header<'a>(response: &'a WebrootResponse, name: &str) -> Option<&'a String> {
        response
            .headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    fn req(method: &str, path: &str, if_none_match: Option<&str>) -> WebrootRequest {
        let mut headers = HashMap::new();
        if let Some(value) = if_none_match {
            headers.insert("if-none-match".to_string(), value.to_string());
        }
        WebrootRequest {
            method: method.to_string(),
            path: path.to_string(),
            headers,
            ..Default::default()
        }
    }

    fn fs_engine(
        files: &[(&str, &str)],) -> (tempfile::TempDir, WebrootEngine<FileSystemAssetStore>) {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        for (name, body) in files {
            std::fs::write(webroot.join(name), body).unwrap();
        }
        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        (temp, engine) // keep `temp` alive or the folder is deleted
    }

    fn embedded_engine(files: &[(&str, &str)]) -> WebrootEngine<EmbeddedAssetStore> {
        let map = files
            .iter()
            .map(|(name, body)| (name.to_string(), body.as_bytes().to_vec()))
            .collect();
        WebrootEngine::new(EmbeddedAssetStore::new(map), WebrootConfig::default())
    }

    fn etag_of<S: AssetStore + Send + Sync + 'static>(engine: &WebrootEngine<S>, path: &str) -> String {
        let response = engine.handle(req("GET", path, None)).unwrap();
        header(&response, "etag")
            .expect("static asset has an etag")
            .clone()
    }

    fn assert_not_modified(response: &WebrootResponse, tag: &str) {
        assert_eq!(response.status, 304);
        assert!(response.body.is_empty());
        assert_eq!(header(&response, "etag").map(String::as_str), Some(tag));
        assert!(header(&response, "content-type").is_none());
        // A 304 may only carry the full representation's length, so send none.
        assert!(header(&response, "content-length").is_none());
    }

    #[test]
    fn static_get_has_quoted_etag_on_both_stores() {
        let (_temp, fs) = fs_engine(&[("styles.css", CSS)]);
        let emb = embedded_engine(&[("styles.css", CSS)]);

        for response in [
            fs.handle(req("GET", "/styles.css", None)).unwrap(),
            emb.handle(req("GET", "/styles.css", None)).unwrap(),
        ] {
            assert_eq!(response.status, 200);
            let tag = header(&response, "etag").expect("static asset has an etag");
            assert!(tag.starts_with('"') && tag.ends_with('"'));
            assert_eq!(
                header(&response, "content-type").map(String::as_str),
                Some("text/css")
            );
            assert_eq!(response.body, CSS.as_bytes());
        }
    }

    #[test]
    fn same_bytes_same_tag_across_stores() {
        let (_temp, fs) = fs_engine(&[("styles.css", CSS)]);
        let emb = embedded_engine(&[("styles.css", CSS)]);

        let tag = etag_of(&fs, "/styles.css");
        assert_eq!(tag, etag_of(&emb, "/styles.css"));
        assert_eq!(tag, content_etag(CSS.as_bytes()));
    }

    #[test]
    fn edited_file_gets_new_tag_and_old_tag_gets_200() {
        let (temp, fs) = fs_engine(&[("styles.css", CSS)]);
        let old_tag = etag_of(&fs, "/styles.css");

        std::fs::write(temp.path().join("styles.css"), "body { color: blue; }").unwrap();
        let response = fs
            .handle(req("GET", "/styles.css", Some(old_tag.as_str())))
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"body { color: blue; }");
        assert_ne!(header(&response, "etag"), Some(&old_tag));
    }

    #[test]
    fn changed_embedded_bytes_get_new_tag() {
        let before = embedded_engine(&[("styles.css", CSS)]);
        let after = embedded_engine(&[("styles.css", "body { color: blue; }")]);
        let old_tag = etag_of(&before, "/styles.css");

        assert_ne!(old_tag, etag_of(&after, "/styles.css"));
        let response = after
            .handle(req("GET", "/styles.css", Some(old_tag.as_str())))
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"body { color: blue; }");
    }

    #[test]
    fn matching_if_none_match_returns_304_for_get_and_head_on_both_stores() {
        let (_temp, fs) = fs_engine(&[("styles.css", CSS)]);
        let emb = embedded_engine(&[("styles.css", CSS)]);
        let tag = etag_of(&fs, "/styles.css");

        for method in ["GET", "HEAD"] {
            for response in [
                fs.handle(req(method, "/styles.css", Some(tag.as_str()))).unwrap(),
                emb.handle(req(method, "/styles.css", Some(tag.as_str()))).unwrap(),
            ] {
                assert_not_modified(&response, &tag);
            }
        }
    }

    #[test]
    fn head_without_header_returns_200_with_etag_and_no_body() {
        let (_temp, fs) = fs_engine(&[("styles.css", CSS)]);
        let emb = embedded_engine(&[("styles.css", CSS)]);

        for response in [
            fs.handle(req("HEAD", "/styles.css", None)).unwrap(),
            emb.handle(req("HEAD", "/styles.css", None)).unwrap(),
        ] {
            assert_eq!(response.status, 200);
            assert!(header(&response, "etag").is_some());
            assert_eq!(
                header(&response, "content-type").map(String::as_str),
                Some("text/css")
            );
            assert!(response.body.is_empty());
        }
    }

    #[test]
    fn list_weak_and_wildcard_match_on_both_stores() {
        let (_temp, fs) = fs_engine(&[("styles.css", CSS)]);
        let emb = embedded_engine(&[("styles.css", CSS)]);
        let tag = etag_of(&fs, "/styles.css");

        for header in [format!("\"nope\", {tag}"), format!("W/{tag}"), "*".to_string()] {
            for response in [
                fs.handle(req("GET", "/styles.css", Some(header.as_str()))).unwrap(),
                emb.handle(req("GET", "/styles.css", Some(header.as_str()))).unwrap(),
            ] {
                assert_not_modified(&response, &tag);
            }
        }
    }

    #[test]
    fn non_matching_tag_returns_normal_200() {
        let (_temp, fs) = fs_engine(&[("styles.css", CSS)]);
        let emb = embedded_engine(&[("styles.css", CSS)]);

        for response in [
            fs.handle(req("GET", "/styles.css", Some("\"other\""))).unwrap(),
            emb.handle(req("GET", "/styles.css", Some("\"other\""))).unwrap(),
        ] {
            assert_eq!(response.status, 200);
            assert!(header(&response, "etag").is_some());
            assert_eq!(
                header(&response, "content-type").map(String::as_str),
                Some("text/css")
            );
            assert_eq!(response.body, CSS.as_bytes());
        }
    }

    #[test]
    fn missing_file_with_wildcard_is_404() {
        let (_temp, fs) = fs_engine(&[("styles.css", CSS)]);
        let emb = embedded_engine(&[("styles.css", CSS)]);

        for response in [
            fs.handle(req("GET", "/missing.css", Some("*"))).unwrap(),
            emb.handle(req("GET", "/missing.css", Some("*"))).unwrap(),
        ] {
            assert_eq!(response.status, 404);
            assert!(header(&response, "etag").is_none());
        }
    }

    #[test]
    fn templates_never_get_an_etag_even_with_wildcard() {
        let files = [("index.bxm", "<h1>Hi</h1>"), ("page.bxm", "<h1>Page</h1>")];
        let (_temp, fs) = fs_engine(&files);
        let emb = embedded_engine(&files);

        for path in ["/", "/page.bxm"] {
            for response in [
                fs.handle(req("GET", path, Some("*"))).unwrap(),
                emb.handle(req("GET", path, Some("*"))).unwrap(),
            ] {
                assert_eq!(response.status, 200);
                assert!(header(&response, "etag").is_none());
            }
        }
    }

    #[test]
    fn rewrite_target_template_never_gets_an_etag() {
        let engine = WebrootEngine::new(
            EmbeddedAssetStore::new(HashMap::from([(
                "index.bxm".to_string(),
                b"<h1>Rewrite</h1>".to_vec(),
            )])),
            WebrootConfig {
                rewrites: true,
                rewrite_file_name: "index.bxm".to_string(),
            },
        );

        let response = engine
            .handle(req("GET", "/no/such/path", Some("*")))
            .unwrap();
        assert_eq!(response.status, 200);
        assert!(header(&response, "etag").is_none());
    }

    #[test]
    fn hidden_and_traversal_still_403_with_wildcard() {
        let files = [(".env", "SECRET=value"), ("styles.css", CSS)];
        let (_temp, fs) = fs_engine(&files);
        let emb = embedded_engine(&files);

        for path in ["/.env", "/../outside.txt"] {
            for response in [
                fs.handle(req("GET", path, Some("*"))).unwrap(),
                emb.handle(req("GET", path, Some("*"))).unwrap(),
            ] {
                assert_eq!(response.status, 403);
                assert!(header(&response, "etag").is_none());
            }
        }
    }

    #[test]
    fn get_static_asset_returns_content_type_and_body() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(webroot.join("styles.css"), "body { color: red; }").unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/styles.css".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(
            response
                .headers
                .iter()
                .find(|(name, _)| name == "content-type")
                .map(|(_, value)| value.as_str()),
            Some("text/css")
        );
        assert_eq!(response.body, b"body { color: red; }");
    }

    #[test]
    fn get_root_renders_index_template() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(webroot.join("index.bxm"), "<h1>Index</h1>").unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/".to_string(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
                ..Default::default()
            })
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(
            response
                .headers
                .iter()
                .find(|(name, _)| name == "content-type")
                .map(|(_, value)| value.as_str()),
            Some("text/html")
        );
        assert_eq!(String::from_utf8(response.body).unwrap(), "<h1>Index</h1>");
    }

    #[test]
    fn embedded_asset_store_serves_same_root_template_behavior() {
        let engine = WebrootEngine::new(
            EmbeddedAssetStore::new(HashMap::from([(
                "index.bxm".to_string(),
                b"<bx:output>Embedded</bx:output>".to_vec(),
            )])),
            WebrootConfig::default(),
        );

        let response = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/".to_string(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
                ..Default::default()
            })
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(String::from_utf8(response.body).unwrap(), "Embedded");
    }

    #[test]
    fn embedded_asset_store_can_be_built_from_filesystem_webroot() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path();
        std::fs::create_dir(webroot.join("assets")).unwrap();
        std::fs::write(webroot.join("index.bxm"), "<bx:output>Home</bx:output>").unwrap();
        std::fs::write(webroot.join("assets").join("styles.css"), "body {}").unwrap();

        let store = EmbeddedAssetStore::from_directory(webroot).unwrap();
        let engine = WebrootEngine::new(store, WebrootConfig::default());

        let response = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/assets/styles.css".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"body {}");
    }

    #[test]
    fn embedded_asset_store_rejects_invalid_templates_during_packaging() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path();
        std::fs::write(webroot.join("broken.bxs"), "if (").unwrap();

        let err = EmbeddedAssetStore::from_directory(webroot).unwrap_err();

        assert!(err.to_string().contains("broken.bxs"));
    }

    #[test]
    fn template_can_read_query_params_from_url_scope() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(
            webroot.join("hello.bxm"),
            "<bx:output>Hello #url.name#</bx:output>",
        )
        .unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/hello.bxm".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: HashMap::from([("name".to_string(), "MatchBox".to_string())]),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(String::from_utf8(response.body).unwrap(), "Hello MatchBox");
    }

    #[test]
    fn template_can_read_posted_form_scope() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(
            webroot.join("submit.bxm"),
            "<bx:output>Posted #form.name#</bx:output>",
        )
        .unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "POST".to_string(),
                path: "/submit.bxm".to_string(),
                query: Default::default(),
                form: HashMap::from([("name".to_string(), "FormValue".to_string())]),
                headers: Default::default(),
                body: b"name=FormValue".to_vec(),
                ..Default::default()
            })
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(
            String::from_utf8(response.body).unwrap(),
            "Posted FormValue"
        );
    }

    #[test]
    fn urlencoded_post_body_populates_form_scope() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(
            webroot.join("submit.bxm"),
            "<bx:output>#form.name#/#form.city#</bx:output>",
        )
        .unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "POST".to_string(),
                path: "/submit.bxm".to_string(),
                query: Default::default(),
                form: Default::default(),
                headers: HashMap::from([(
                    "content-type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                )]),
                body: b"name=Encoded+Value&city=San%20Antonio".to_vec(),
                ..Default::default()
            })
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(
            String::from_utf8(response.body).unwrap(),
            "Encoded Value/San Antonio"
        );
    }

    #[test]
    fn trace_method_returns_405() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(webroot.join("index.bxm"), "<h1>Index</h1>").unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "TRACE".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                path: "/".to_string(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 405);
        assert_eq!(
            String::from_utf8(response.body).unwrap(),
            "Method Not Allowed"
        );
    }

    #[test]
    fn head_returns_headers_without_body() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(webroot.join("styles.css"), "body { color: red; }").unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "HEAD".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                path: "/styles.css".to_string(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(
            response
                .headers
                .iter()
                .find(|(name, _)| name == "content-type")
                .map(|(_, value)| value.as_str()),
            Some("text/css")
        );
        assert!(response.body.is_empty());
    }

    #[test]
    fn hidden_paths_are_rejected_by_core() {
        let engine = WebrootEngine::new(
            EmbeddedAssetStore::new(HashMap::from([(
                ".env".to_string(),
                b"SECRET=value".to_vec(),
            )])),
            WebrootConfig::default(),
        );

        let response = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/.env".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 403);
    }

    #[test]
    fn traversal_paths_are_rejected_by_core() {
        let engine = WebrootEngine::new(EmbeddedAssetStore::default(), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/../outside.txt".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 403);
    }

    #[test]
    fn rewrites_render_configured_template_for_missing_path() {
        let engine = WebrootEngine::new(
            EmbeddedAssetStore::new(HashMap::from([(
                "index.bxm".to_string(),
                b"<bx:output>rewrite</bx:output>".to_vec(),
            )])),
            WebrootConfig {
                rewrites: true,
                rewrite_file_name: "index.bxm".to_string(),
            },
        );

        let response = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/missing/route".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(String::from_utf8(response.body).unwrap(), "rewrite");
    }

    #[test]
    fn template_can_read_cookies_from_cookie_scope() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(
            webroot.join("cookie.bxm"),
            "<bx:output>#cookie.theme#</bx:output>",
        )
        .unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/cookie.bxm".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: HashMap::from([("cookie".to_string(), "theme=dark".to_string())]),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(String::from_utf8(response.body).unwrap(), "dark");
    }

    #[test]
    fn template_can_read_synthesized_cgi_scope() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(
            webroot.join("cgi.bxm"),
            "<bx:output>#cgi.request_method# #cgi.script_name# #cgi.server_name#:#cgi.server_port#</bx:output>",
        )
        .unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "POST".to_string(),
                path: "/cgi.bxm".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: HashMap::from([("host".to_string(), "example.test:9090".to_string())]),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(
            String::from_utf8(response.body).unwrap(),
            "POST /cgi.bxm example.test:9090"
        );
    }

    /// Every web scope is a struct, so each answers the struct member functions through the one scope member table.
    #[test]
    fn web_scopes_answer_the_struct_member_functions() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(
            webroot.join("members.bxm"),
            "<bx:set request.marker = 1><bx:output>#url.keyExists( \"a\" )# #url.count()# #form.keyExists( \"b\" )# #form.count()# #cookie.keyExists( \"theme\" )# #cgi.keyExists( \"request_method\" )# #request.keyExists( \"marker\" )# #url.keyArray().len()#</bx:output>",
        )
        .unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "POST".to_string(),
                path: "/members.bxm".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: HashMap::from([("a".to_string(), "1".to_string())]),
                form: HashMap::from([("b".to_string(), "2".to_string())]),
                headers: HashMap::from([("cookie".to_string(), "theme=dark".to_string())]),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(
            String::from_utf8(response.body).unwrap(),
            "true 1 true 2 true true true 1"
        );
    }

    /// The application and session scopes answer the struct member functions, and name their lock after their scope.
    /// BoxLang 1.20 prints the same values for these calls on the CLI scopes of the same names; the application lock name is the one
    /// `ApplicationScope` takes from `BaseScope`, which the CLI runtime does not exercise.
    #[test]
    fn application_and_session_scopes_answer_the_struct_member_functions() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(
            webroot.join("Application.bx"),
            "class {this.name='scope-members-fixture';this.sessionManagement=true;}",
        )
        .unwrap();
        std::fs::write(
            webroot.join("members.bxm"),
            "<bx:set application.alpha = 1><bx:set application.Beta = 2><bx:set session.alpha = 1><bx:output>#application.keyExists( \"ALPHA\" )# #application.get( \"beta\" )# #application.keyList().listSort( \"text\" )# <bx:set application.delete( \"beta\" )>#application.keyExists( \"beta\" )# #session.keyExists( \"alpha\" )# #session.find( \"alpha\" )# #session.get( \"alpha\" )# #left( application.getLockName(), 11 )# #left( session.getLockName(), 7 )# #application.getLockName() EQ application.getLockName()#</bx:output>",
        )
        .unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/members.bxm".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
        assert_eq!(
            String::from_utf8(response.body).unwrap(),
            "true 2 Beta,alpha false true 1 1 application session true"
        );
    }

    /// A lock on a web scope runs its body and gives the lock back: the second lock on the same scope in one
    /// request would wait forever if the first did not. The scope names are the ones `getScopeNearby` finds.
    #[test]
    fn lock_takes_the_application_session_and_request_scopes() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(
            webroot.join("Application.bx"),
            "class {this.name='lock-scope-fixture';this.sessionManagement=true;}",
        )
        .unwrap();
        std::fs::write(
            webroot.join("locks.bxm"),
            "<bx:lock scope=\"application\" type=\"exclusive\" timeout=\"2\">a</bx:lock><bx:lock scope=\"application\" type=\"exclusive\" timeout=\"2\">b</bx:lock><bx:lock scope=\"session\" timeout=\"2\">c</bx:lock><bx:lock scope=\"request\" type=\"readonly\">d</bx:lock><bx:lock scope=\"url\">e</bx:lock>",
        )
        .unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/locks.bxm".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
        assert_eq!(String::from_utf8(response.body).unwrap(), "abcde");
    }

    /// Without an `Application.bx` the web runtime still has a default application scope (one per webroot), so
    /// `lock scope="application"` takes its lock; the name is `scope_lock_` plus `application.getLockName()`.
    #[test]
    fn lock_takes_the_default_application_scope_without_an_application_bx() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(
            webroot.join("locks.bxm"),
            "<bx:lock scope=\"application\" type=\"exclusive\" timeout=\"2\">a</bx:lock><bx:lock name=\"scope_lock_#application.getLockName()#\" timeout=\"2\">b</bx:lock>",
        )
        .unwrap();
        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let response = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/locks.bxm".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();
        assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
        assert_eq!(String::from_utf8(response.body).unwrap(), "ab");
    }

    #[test]
    fn session_scope_persists_for_subsequent_request_with_session_cookie() {
        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().canonicalize().unwrap();
        std::fs::write(
            webroot.join("Application.bx"),
            "class {this.name='session-fixture';this.sessionManagement=true;}",
        )
        .unwrap();
        std::fs::write(
            webroot.join("set.bxm"),
            "<bx:set session.favorite = \"blue\"><bx:output>set</bx:output>",
        )
        .unwrap();
        std::fs::write(
            webroot.join("read.bxm"),
            "<bx:output>#session.favorite#</bx:output>",
        )
        .unwrap();

        let engine =
            WebrootEngine::new(FileSystemAssetStore::new(webroot), WebrootConfig::default());
        let first = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/set.bxm".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
            })
            .unwrap();
        let session_cookie = first
            .headers
            .iter()
            .find(|(name, _)| name == "set-cookie")
            .map(|(_, value)| value)
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        let second = engine
            .handle(WebrootRequest {
                method: "GET".to_string(),
                path: "/read.bxm".to_string(),
                form_arrays: Default::default(),
                uploads: Default::default(),
                query: Default::default(),
                form: Default::default(),
                headers: HashMap::from([("cookie".to_string(), session_cookie)]),
                body: Vec::new(),
            })
            .unwrap();

        assert_eq!(String::from_utf8(second.body).unwrap(), "blue");
    }
}
