use matchbox_compiler::{ast, compiler, parser};

#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
mod app_descriptor;
#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
mod schedule_report;
use matchbox_utility::enable_logging;
use matchbox_vm::{Chunk, types, vm};

use anyhow::{Context, Result, bail};
use colored::*;
use std::collections::HashMap;
use std::env as std_env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(target_arch = "wasm32")]
use js_sys::{Array, Error, Function, Promise};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsValue;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen_futures::JsFuture;
#[cfg(target_arch = "wasm32")]
use web_sys::window;

const MAGIC_FOOTER: &[u8; 8] = b"BOXLANG\x03"; // \x03: no source text, typed annotations; \x02: classes and interfaces are stored once (types::shared)
const WASI_HTTP_EMBED_MAGIC: &[u8; 8] = b"MBWH\0\0\0\x01";
const WASI_HTTP_EMBED_CAPACITY: usize = 4 * 1024 * 1024;
const WASI_HTTP_EMBED_DATA_CAPACITY: usize = WASI_HTTP_EMBED_CAPACITY - 12;
const ESP32_PARTITIONS_CSV: &str = include_str!("../crates/matchbox-esp32-runner/partitions.csv");
const ESP32_STORAGE_OFFSET: &str = "0x310000";
static FUSION_BUILD_COUNTER: AtomicUsize = AtomicUsize::new(0);
/// The `--modules-home` of this build, read where an app envelope is written. A build is one command, so a
/// process-wide value (like the compiler's mappings) avoids passing it through every build function.
static MODULES_HOME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The folder of `.bxb` module bundles the app being built loads at startup, when `--modules-home` was given.
fn modules_home() -> Option<String> {
    MODULES_HOME.get().cloned()
}

mod browser;
mod embedded;
mod fusion_sdk;
use matchbox_modules::discovery as modules;
#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
use matchbox_modules::programs as module_programs;
mod stubs;
#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
mod payload_check;
#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
mod runners;

use postcard;

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Esp32BoxConfig {
    board: Option<String>,
    psram: Option<bool>,
    web_port: Option<u16>,
    wifi: Option<Esp32WifiConfig>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Esp32WifiConfig {
    ssid: Option<String>,
    password: Option<String>,
    hostname: Option<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoxProjectConfig {
    esp32: Option<Esp32BoxConfig>,
}

fn read_esp32_box_config(project_dir: &Path) -> Result<Option<Esp32BoxConfig>> {
    let box_json_path = project_dir.join("box.json");
    if !box_json_path.exists() {
        return Ok(None);
    }

    let text = fs::read_to_string(&box_json_path)?;
    let config: BoxProjectConfig = serde_json::from_str(&text)?;
    Ok(config.esp32)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Esp32UnsupportedFeature {
    line: u32,
    feature: &'static str,
    guidance: &'static str,
}

fn validate_esp32_target(ast: &[ast::Statement], embedded_web_enabled: bool) -> Result<()> {
    let mut findings = Vec::new();
    for stmt in ast {
        collect_esp32_unsupported_features_in_stmt(stmt, &mut findings, embedded_web_enabled);
    }

    if findings.is_empty() {
        return Ok(());
    }

    findings.sort_by_key(|finding| finding.line);
    findings.dedup();

    let mut message = String::from(
        "ESP32 currently supports only the lean routed subset of `web.server()`.\n\
Unsupported features were found:\n",
    );
    for finding in findings {
        message.push_str(&format!(
            "  line {}: {}. {}\n",
            finding.line, finding.feature, finding.guidance
        ));
    }
    message.push_str(
        "Allowed direction for now: route registration, lean middleware definitions, and in-handler request/response helpers such as `event.renderJson()` and `event.renderHtml()`. \
The embedded HTTP transport for `listen()` and heavier server features is not implemented yet.",
    );
    bail!(message)
}

pub use matchbox_compiler::include::{include_bif, include_disk_template_bif};

/// `__bxLoadClassFile( path )`: compiles a class file and defines its class in the VM, naming a
/// nameless class after the file like classes loaded through `new`, and returns the class name. The
/// scheduler service uses it for the scheduler classes of `scheduler.schedulers`.
///
/// # Errors
///
/// Fails when the file cannot be read, parsed or compiled, or has no class.
pub fn load_class_file_bif(
    vm: &mut dyn types::BxVM,
    args: &[types::BxValue],
) -> Result<types::BxValue, String> {
    let path = args.first().map(|a| vm.to_string(*a)).ok_or("__bxLoadClassFile() expects 1 argument")?;
    let source = fs::read_to_string(&path).map_err(|e| format!("Failed to read class file {path}: {e}"))?;
    let mut ast = parser::parse(&source, Some(&path)).map_err(|e| format!("Parse error in class file {path}: {e}"))?;
    let stem = Path::new(&path).file_stem().and_then(|s| s.to_str()).unwrap_or("Scheduler").to_string();
    let mut class_name = None;
    for statement in ast.iter_mut() {
        if let ast::StatementKind::ClassDecl { name, .. } = &mut statement.kind {
            if name.is_empty() {
                *name = stem.clone();
            }
            class_name = Some(name.clone());
            break;
        }
    }
    let class_name = class_name.ok_or_else(|| format!("The file {path} does not define a class"))?;
    let chunk = compiler::Compiler::new(&path)
        .compile(&ast, &source)
        .map_err(|e| format!("Compile error in class file {path}: {e}"))?;
    vm.interpret_chunk_with_receiver(chunk, None)?;
    let name = vm.string_new(class_name);
    Ok(types::BxValue::new_ptr(name))
}

/// Compiles the scheduler's script code: the boot and shutdown functions the scheduler service calls, and
/// what they need from the prelude. A native binary carries this chunk, because it cannot compile it.
///
/// # Errors
///
/// Fails when the code does not compile.
fn scheduler_boot_chunk() -> Result<Chunk> {
    let keep = matchbox_vm::services::SCRIPT_ROOTS.iter().map(|root| (*root).to_string()).collect();
    matchbox_compiler::compile_with_treeshaking("scheduler-boot", &[], "", keep, false, false, false, &[])
}

/// Loads the scheduler's script code into `vm`. The scheduler service calls it when the runtime starts
/// with work to do.
///
/// # Errors
///
/// Fails when the code does not compile or run.
fn load_scheduler_boot(vm: &mut dyn types::BxVM) -> Result<(), String> {
    let chunk = scheduler_boot_chunk().map_err(|e| format!("Cannot compile the scheduler: {e}"))?;
    vm.interpret_chunk(chunk).map(|_| ())
}

fn collect_esp32_unsupported_features_in_stmt(
    stmt: &ast::Statement,
    findings: &mut Vec<Esp32UnsupportedFeature>,
    embedded_web_enabled: bool,
) {
    use ast::StatementKind;

    match &stmt.kind {
        StatementKind::Import { .. }
        | StatementKind::Continue(_)
        | StatementKind::Break(_)
        | StatementKind::Rethrow
        | StatementKind::Not(_)
        | StatementKind::Include(_)
        | StatementKind::BufferOutput(_) => {}
        StatementKind::ClassDecl { members, .. } => {
            for member in members {
                if let ast::ClassMember::Statement(statement) = member {
                    collect_esp32_unsupported_features_in_stmt(
                        statement,
                        findings,
                        embedded_web_enabled,
                    );
                }
            }
        }
        StatementKind::InterfaceDecl { members, .. } => {
            for member in members {
                collect_esp32_unsupported_features_in_stmt(member, findings, embedded_web_enabled);
            }
        }
        StatementKind::FunctionDecl { body, .. } => {
            collect_esp32_unsupported_features_in_function_body(
                body,
                findings,
                embedded_web_enabled,
            );
        }
        StatementKind::ForLoop {
            collection, body, ..
        } => {
            collect_esp32_unsupported_features_in_expr(collection, findings, embedded_web_enabled);
            for statement in body {
                collect_esp32_unsupported_features_in_stmt(
                    statement,
                    findings,
                    embedded_web_enabled,
                );
            }
        }
        StatementKind::ForClassic {
            init,
            condition,
            update,
            body,
        } => {
            if let Some(init) = init {
                collect_esp32_unsupported_features_in_stmt(init, findings, embedded_web_enabled);
            }
            if let Some(condition) = condition {
                collect_esp32_unsupported_features_in_expr(
                    condition,
                    findings,
                    embedded_web_enabled,
                );
            }
            if let Some(update) = update {
                collect_esp32_unsupported_features_in_expr(update, findings, embedded_web_enabled);
            }
            for statement in body {
                collect_esp32_unsupported_features_in_stmt(
                    statement,
                    findings,
                    embedded_web_enabled,
                );
            }
        }
        StatementKind::Labeled { body, .. } | StatementKind::Block(body) | StatementKind::StaticInitializer(body) => {
            for statement in body {
                collect_esp32_unsupported_features_in_stmt(
                    statement,
                    findings,
                    embedded_web_enabled,
                );
            }
        }
        StatementKind::WhileLoop { condition, body }
        | StatementKind::DoWhile { condition, body } => {
            collect_esp32_unsupported_features_in_expr(condition, findings, embedded_web_enabled);
            for statement in body {
                collect_esp32_unsupported_features_in_stmt(
                    statement,
                    findings,
                    embedded_web_enabled,
                );
            }
        }
        StatementKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            collect_esp32_unsupported_features_in_expr(condition, findings, embedded_web_enabled);
            for statement in then_branch {
                collect_esp32_unsupported_features_in_stmt(
                    statement,
                    findings,
                    embedded_web_enabled,
                );
            }
            if let Some(else_branch) = else_branch {
                for statement in else_branch {
                    collect_esp32_unsupported_features_in_stmt(
                        statement,
                        findings,
                        embedded_web_enabled,
                    );
                }
            }
        }
        StatementKind::Switch {
            value,
            cases,
            default_case,
        } => {
            collect_esp32_unsupported_features_in_expr(value, findings, embedded_web_enabled);
            for case in cases {
                collect_esp32_unsupported_features_in_expr(
                    &case.value,
                    findings,
                    embedded_web_enabled,
                );
                for statement in &case.body {
                    collect_esp32_unsupported_features_in_stmt(
                        statement,
                        findings,
                        embedded_web_enabled,
                    );
                }
            }
            if let Some(default_case) = default_case {
                for statement in default_case {
                    collect_esp32_unsupported_features_in_stmt(
                        statement,
                        findings,
                        embedded_web_enabled,
                    );
                }
            }
        }
        StatementKind::Return(expr) | StatementKind::Throw(expr) => {
            if let Some(expr) = expr {
                collect_esp32_unsupported_features_in_expr(expr, findings, embedded_web_enabled);
            }
        }
        StatementKind::TryCatch {
            try_branch,
            catches,
            finally_branch,
        } => {
            for statement in try_branch {
                collect_esp32_unsupported_features_in_stmt(
                    statement,
                    findings,
                    embedded_web_enabled,
                );
            }
            for catch in catches {
                for statement in &catch.body {
                    collect_esp32_unsupported_features_in_stmt(
                        statement,
                        findings,
                        embedded_web_enabled,
                    );
                }
            }
            if let Some(finally_branch) = finally_branch {
                for statement in finally_branch {
                    collect_esp32_unsupported_features_in_stmt(
                        statement,
                        findings,
                        embedded_web_enabled,
                    );
                }
            }
        }
        StatementKind::Component { attributes, body, .. } => {
            for (key, value) in attributes {
                collect_esp32_unsupported_features_in_expr(key, findings, embedded_web_enabled);
                collect_esp32_unsupported_features_in_expr(value, findings, embedded_web_enabled);
            }
            if let Some(body) = body {
                for statement in body {
                    collect_esp32_unsupported_features_in_stmt(statement, findings, embedded_web_enabled);
                }
            }
        }
        StatementKind::FinalDecl { value, .. } | StatementKind::VariableDecl { value, .. } | StatementKind::Expression(value) => {
            collect_esp32_unsupported_features_in_expr(value, findings, embedded_web_enabled);
        }
        StatementKind::Assert { condition, message } => {
            collect_esp32_unsupported_features_in_expr(condition, findings, embedded_web_enabled);
            if let Some(m) = message {
                collect_esp32_unsupported_features_in_expr(m, findings, embedded_web_enabled);
            }
        }
        StatementKind::Param { default, .. } => {
            if let Some(d) = default {
                collect_esp32_unsupported_features_in_expr(d, findings, embedded_web_enabled);
            }
        }
        StatementKind::Destructure { source, .. } => {
            collect_esp32_unsupported_features_in_expr(source, findings, embedded_web_enabled);
        }
        StatementKind::DoWhile { condition, body } => {
            collect_esp32_unsupported_features_in_expr(condition, findings, embedded_web_enabled);
            for statement in body {
                collect_esp32_unsupported_features_in_stmt(
                    statement,
                    findings,
                    embedded_web_enabled,
                );
            }
        }
    }
}

fn collect_esp32_unsupported_features_in_function_body(
    body: &ast::FunctionBody,
    findings: &mut Vec<Esp32UnsupportedFeature>,
    embedded_web_enabled: bool,
) {
    match body {
        ast::FunctionBody::Block(statements) | ast::FunctionBody::Component(statements) => {
            for statement in statements {
                collect_esp32_unsupported_features_in_stmt(
                    statement,
                    findings,
                    embedded_web_enabled,
                );
            }
        }
        ast::FunctionBody::Expression(expr) => {
            collect_esp32_unsupported_features_in_expr(expr, findings, embedded_web_enabled);
        }
        ast::FunctionBody::Abstract => {}
    }
}

fn collect_esp32_unsupported_features_in_expr(
    expr: &ast::Expression,
    findings: &mut Vec<Esp32UnsupportedFeature>,
    embedded_web_enabled: bool,
) {
    use ast::{ExpressionKind, Literal, StringPart};

    match &expr.kind {
        ExpressionKind::New { args, .. } | ExpressionKind::DynamicNew { args, .. } => {
            if let ExpressionKind::DynamicNew { class_name, .. } = &expr.kind {
                collect_esp32_unsupported_features_in_expr(class_name, findings, embedded_web_enabled);
            }
            for arg in args {
                collect_esp32_unsupported_features_in_expr(
                    &arg.value,
                    findings,
                    embedded_web_enabled,
                );
            }
        }
        ExpressionKind::Assignment { target, value } => {
            collect_esp32_unsupported_features_in_target(target, findings, embedded_web_enabled);
            collect_esp32_unsupported_features_in_expr(value, findings, embedded_web_enabled);
        }
        ExpressionKind::Binary { left, right, .. } | ExpressionKind::Elvis { left, right } => {
            collect_esp32_unsupported_features_in_expr(left, findings, embedded_web_enabled);
            collect_esp32_unsupported_features_in_expr(right, findings, embedded_web_enabled);
        }
        ExpressionKind::UnaryNot(inner)
        | ExpressionKind::UnaryBitwiseNot(inner)
        | ExpressionKind::Postfix { base: inner, .. } => {
            collect_esp32_unsupported_features_in_expr(inner, findings, embedded_web_enabled);
        }
        ExpressionKind::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            collect_esp32_unsupported_features_in_expr(condition, findings, embedded_web_enabled);
            collect_esp32_unsupported_features_in_expr(then_expr, findings, embedded_web_enabled);
            collect_esp32_unsupported_features_in_expr(else_expr, findings, embedded_web_enabled);
        }
        ExpressionKind::FunctionCall { base, args } => {
            if let Some(feature) = classify_esp32_unsupported_call(base, embedded_web_enabled) {
                findings.push(Esp32UnsupportedFeature {
                    line: expr.line,
                    feature: feature.0,
                    guidance: feature.1,
                });
            }
            collect_esp32_unsupported_features_in_expr(base, findings, embedded_web_enabled);
            for arg in args {
                collect_esp32_unsupported_features_in_expr(
                    &arg.value,
                    findings,
                    embedded_web_enabled,
                );
            }
        }
        ExpressionKind::ArrayAccess { base, index } => {
            collect_esp32_unsupported_features_in_expr(base, findings, embedded_web_enabled);
            collect_esp32_unsupported_features_in_expr(index, findings, embedded_web_enabled);
        }
        ExpressionKind::MemberAccess { base, .. }
        | ExpressionKind::SafeMemberAccess { base, .. } => {
            collect_esp32_unsupported_features_in_expr(base, findings, embedded_web_enabled);
        }
        ExpressionKind::Prefix { target, .. } => {
            collect_esp32_unsupported_features_in_target(target, findings, embedded_web_enabled);
        }
        ExpressionKind::Identifier(_) | ExpressionKind::QualifiedClass(_) => {}
        ExpressionKind::Spread(expr) => {
            collect_esp32_unsupported_features_in_expr(expr, findings, embedded_web_enabled);
        }
        ExpressionKind::Literal(literal) => match literal {
            Literal::String(parts) => {
                for part in parts {
                    if let StringPart::Expression(inner) = part {
                        collect_esp32_unsupported_features_in_expr(
                            inner,
                            findings,
                            embedded_web_enabled,
                        );
                    }
                }
            }
            Literal::Array(items) => {
                for item in items {
                    collect_esp32_unsupported_features_in_expr(
                        item,
                        findings,
                        embedded_web_enabled,
                    );
                }
            }
            Literal::Struct(entries) | Literal::OrderedStruct(entries) => {
                for (key, value) in entries {
                    collect_esp32_unsupported_features_in_expr(key, findings, embedded_web_enabled);
                    collect_esp32_unsupported_features_in_expr(
                        value,
                        findings,
                        embedded_web_enabled,
                    );
                }
            }
            Literal::Function { body, .. } => {
                collect_esp32_unsupported_features_in_function_body(
                    body,
                    findings,
                    embedded_web_enabled,
                );
            }
            Literal::Number(_) | Literal::Boolean(_) | Literal::Null => {}
        },
    }
}

fn collect_esp32_unsupported_features_in_target(
    target: &ast::AssignmentTarget,
    findings: &mut Vec<Esp32UnsupportedFeature>,
    embedded_web_enabled: bool,
) {
    match target {
        ast::AssignmentTarget::Identifier(_) => {}
        ast::AssignmentTarget::Member { base, .. } => {
            collect_esp32_unsupported_features_in_expr(base, findings, embedded_web_enabled);
        }
        ast::AssignmentTarget::Index { base, index } => {
            collect_esp32_unsupported_features_in_expr(base, findings, embedded_web_enabled);
            collect_esp32_unsupported_features_in_expr(index, findings, embedded_web_enabled);
        }
    }
}

fn classify_esp32_unsupported_call(
    base: &ast::Expression,
    embedded_web_enabled: bool,
) -> Option<(&'static str, &'static str)> {
    let chain = member_call_chain(base)?;
    if !embedded_web_enabled
        && chain.len() == 2
        && chain[0].eq_ignore_ascii_case("web")
        && chain[1].eq_ignore_ascii_case("server")
    {
        return Some((
            "`web.server()`",
            "ESP32 routed web support is behind `--esp32-web`. Rebuild with that flag to opt into the embedded web runtime.",
        ));
    }
    let method = chain.last()?.to_ascii_lowercase();

    match method.as_str() {
        "listen" => Some((
            "`app.listen()`",
            "Embedded HTTP transport is not implemented yet, so ESP32 builds cannot start the app server listener.",
        )),
        "setview" | "rendertemplate" => Some((
            "`event.setView()` / `event.renderTemplate()`",
            "ESP32 builds do not support filesystem-backed template rendering.",
        )),
        "buildstaticfiles" => Some((
            "`app.middleware.buildStaticFiles()`",
            "ESP32 builds do not support filesystem-backed static asset mounts.",
        )),
        "buildwebhook" | "webhook" => Some((
            "webhook registration",
            "Webhook helpers are native-server only right now and depend on the full HTTP server runtime.",
        )),
        "gethttpcookie" | "getcookie" | "sethttpcookie" | "setcookie" => Some((
            "cookie helpers",
            "Cookie helpers are not supported in the lean ESP32 app-server subset yet.",
        )),
        "getsession" | "getsessionvalue" | "paramsessionvalue" | "setsessionvalue"
        | "sessionexists" | "clearsession" | "invalidatesession" => Some((
            "session helpers",
            "Sessions are not supported in the lean ESP32 app-server subset yet.",
        )),
        _ => None,
    }
}

fn member_call_chain(expr: &ast::Expression) -> Option<Vec<&str>> {
    use ast::ExpressionKind;

    match &expr.kind {
        ExpressionKind::Identifier(name) => Some(vec![name.as_str()]),
        ExpressionKind::MemberAccess { base, member }
        | ExpressionKind::SafeMemberAccess { base, member } => {
            let mut chain = member_call_chain(base)?;
            chain.push(member.as_str());
            Some(chain)
        }
        _ => None,
    }
}

fn render_esp32_fusion_runner_source(registration_calls: &str) -> String {
    include_str!("esp32_fusion_runner_template.rs.txt")
        .replace("{{registration_calls}}", registration_calls)
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
pub fn run_boxlang_bytecode(bytes: &[u8]) -> String {
    let res = (|| -> Result<String> {
        let mut chunk: Chunk = matchbox_vm::types::shared::decode(bytes)?;
        chunk.reconstruct_functions();
        let mut vm = vm::VM::new();
        let val = vm.interpret(chunk)?;
        Ok(val.to_string())
    })();

    match res {
        Ok(s) => s,
        Err(e) => format!("Error: {}", e),
    }
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
pub fn run_boxlang(source: &str) -> String {
    let res = (|| -> Result<String> {
        let ast = parser::parse(source, Some("wasm_input"))?;
        let mut compiler = compiler::Compiler::new("wasm_input");
        let chunk = compiler.compile(&ast, source)?;
        let mut vm = vm::VM::new();
        let val = vm.interpret(chunk)?;
        Ok(val.to_string())
    })();

    match res {
        Ok(s) => s,
        Err(e) => format!("Error: {}", e),
    }
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
pub struct BoxLangVM {
    vm: vm::VM,
    chunk: Option<Rc<RefCell<Chunk>>>,
}

#[cfg(target_arch = "wasm32")]
fn as_wasm_js_error(message: impl Into<String>) -> JsValue {
    Error::new(&message.into()).into()
}

#[cfg(target_arch = "wasm32")]
async fn yield_to_browser_host() -> Result<(), JsValue> {
    let promise = Promise::new(&mut |resolve: Function, reject: Function| {
        let win = match window() {
            Some(win) => win,
            None => {
                let _ = reject.call1(&JsValue::NULL, &JsValue::from_str("window is unavailable"));
                return;
            }
        };

        if let Err(err) = win.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, 0) {
            let _ = reject.call1(&JsValue::NULL, &err);
        }
    });

    let _ = JsFuture::from(promise).await?;
    Ok(())
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
impl BoxLangVM {
    #[wasm_bindgen(constructor)]
    pub fn new() -> BoxLangVM {
        BoxLangVM {
            vm: vm::VM::new(),
            chunk: None,
        }
    }

    pub fn load_bytecode(&mut self, bytes: &[u8]) -> Result<(), JsValue> {
        let res = (|| -> Result<()> {
            let mut chunk: Chunk = matchbox_vm::types::shared::decode(bytes)?;
            chunk.reconstruct_functions();
            let chunk_rc = Rc::new(RefCell::new(chunk.clone()));
            self.chunk = Some(chunk_rc.clone());
            self.vm.interpret(chunk)?;
            Ok(())
        })();

        res.map_err(|e| js_sys::Error::new(&format!("Error: {}", e)).into())
    }

    pub fn vm_ptr(&self) -> usize {
        &self.vm as *const vm::VM as usize
    }

    pub fn pump(&mut self) -> Result<(), JsValue> {
        self.vm
            .pump_until_blocked()
            .map_err(|e| as_wasm_js_error(format!("Error: {}", e)))
    }

    pub async fn call(&mut self, name: &str, args: Array) -> Result<JsValue, JsValue> {
        let mut bx_args = Vec::new();
        for i in 0..args.length() {
            bx_args.push(self.vm.js_to_bx(args.get(i)));
        }

        let func = self
            .vm
            .get_global(name)
            .ok_or_else(|| as_wasm_js_error(format!("Function {} not found", name)))?;

        let future = self
            .vm
            .start_call_function_value(func, bx_args)
            .map_err(|e| as_wasm_js_error(format!("Error: {}", e)))?;

        loop {
            self.vm
                .pump_until_blocked()
                .map_err(|e| as_wasm_js_error(format!("Error: {}", e)))?;

            match self
                .vm
                .future_state(future)
                .map_err(|e| as_wasm_js_error(format!("Error: {}", e)))?
            {
                vm::HostFutureState::Pending => yield_to_browser_host().await?,
                vm::HostFutureState::Completed(value) => return Ok(self.vm.bx_to_js(&value)),
                vm::HostFutureState::Failed(error) => {
                    let msg = self.vm.format_error_value(error);
                    return Err(as_wasm_js_error(msg));
                }
            }
        }
    }
}

/// Text printed to stderr for a panic: an `internal error` line with the message and location, then the
/// backtrace when one was captured.
fn panic_report(message: &str, location: &str, backtrace: Option<&str>) -> String {
    match backtrace {
        Some(trace) => format!("matchbox: internal error: {message}\n  at {location}\n{trace}\n"),
        None => format!(
            "matchbox: internal error: {message}\n  at {location}\nSet RUST_BACKTRACE=1 for a backtrace and please report this at https://github.com/ortus-boxlang/matchbox/issues\n"
        ),
    }
}

/// Makes a panic visible: the message and location go to stderr (with a backtrace when `RUST_BACKTRACE` is
/// set), and the process still ends with the usual panic exit code 101. It used to write the details to a
/// `panic_debug.txt` file in the current directory and print nothing, so a crash looked like a silent exit.
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .map(|text| text.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".to_string());
        let location = info
            .location()
            .map(|place| format!("{}:{}:{}", place.file(), place.line(), place.column()))
            .unwrap_or_else(|| "(unknown location)".to_string());
        let trace = std::env::var_os("RUST_BACKTRACE")
            .filter(|value| value != "0")
            .map(|_| std::backtrace::Backtrace::force_capture().to_string());
        eprint!("{}", panic_report(&message, &location, trace.as_deref()));
    }));
}

pub fn run() -> Result<()> {
    install_panic_hook();
    // 1. Check for WASM custom section first
    #[cfg(target_arch = "wasm32")]
    if let Ok(chunk) = load_wasm_custom_section() {
        return run_chunk(chunk, &[]);
    }

    // 2. Check for embedded bytecode at end of binary (Native)
    #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
    {
        let bytes = fs::read(std_env::current_exe()?)?;
        if matchbox_vm::payload::locate(&bytes).is_ok() {
            init_runtime(None, None, false)?;
            let application = matchbox_vm::bundle::Application::from_executable(&bytes)?;
            let mut vm = vm::VM::new_with_args(std_env::args().collect());
            #[cfg(feature = "jit")]
            vm.enable_jit();
            // The application starts the services once its modules are loaded, and shuts them down.
            application.run(&mut vm, &matchbox_vm::bundle::cache_root())?;
            return Ok(());
        }
    }
    if let Ok(embedded_chunk) = load_embedded_bytecode() {
        init_runtime(None, None, false)?;
        return run_chunk(embedded_chunk, &[]);
    }

    let all_args: Vec<String> = std_env::args().collect();
    if all_args.get(1).map(|s| s.as_str()) == Some("esp32-doctor") {
        run_esp32_doctor()?;
        return Ok(());
    }
    if all_args.get(1).map(|s| s.as_str()) == Some("schedule") {
        run_schedule(&all_args[2..])?;
        return Ok(());
    }
    if all_args.get(1).map(|s| s.as_str()) == Some("lambda") {
        run_lambda_command(&all_args[2..])?;
        return Ok(());
    }
    let cli = match parse_cli(&all_args) {
        Ok(cli) => cli,
        Err(message) => {
            eprint!("{}", usage_text());
            bail!("{message}");
        }
    };
    if cli.help {
        print!("{}", usage_text());
        return Ok(());
    }

    if cli.version {
        print_version();
        return Ok(());
    }

    if cli.verbose || cli.bx_debug {
        enable_logging();
    }
    // ~/.matchbox.env, ./.env, the MatchBox home, its layered boxlang.json config and logs. Explicit --bx-home or
    // --bx-config values must work, so their failures are fatal.
    init_runtime(cli.bx_home.as_deref(), cli.bx_config.as_deref(), cli.bx_home.is_some() || cli.bx_config.is_some())?;
    if cli.bx_transpile {
        bail!("--bx-transpile is not supported by MatchBox (BoxLang uses it to transpile to Java)");
    }
    if run_platform_commands(&cli)? {
        return Ok(());
    }
    check_native_options(&cli)?;
    if cli.bx_print_ast {
        return print_ast(&cli);
    }
    if let Some(code) = &cli.bx_code {
        if cli.build || cli.target.is_some() || cli.serve {
            bail!("--bx-code runs inline code and cannot be combined with --build, --target or --serve");
        }
        let script_args = vec![all_args[0].clone()];
        #[cfg(not(target_arch = "wasm32"))]
        let started = std::time::Instant::now();
        let result = run_inline_code("inline", code, cli.no_shaking, cli.no_std_lib, script_args);
        #[cfg(not(target_arch = "wasm32"))]
        if cli.bx_debug {
            eprintln!("[matchbox] executed in {:?}", started.elapsed());
        }
        return result;
    }

    if let Some(code) = &cli.eval {
        return run_inline_code("<eval>", code, cli.no_shaking, cli.no_std_lib, vec![all_args[0].clone()]);
    }

    let is_build = cli.build;
    let mut is_flash = cli.flash;
    let is_full_flash = cli.full_flash;
    let is_watch = cli.watch;
    let esp32_web = cli.esp32_web;
    if is_full_flash || is_watch {
        is_flash = true;
    }
    let mut is_fast_deploy = cli.fast_deploy;
    let chip = cli.chip.as_deref();
    let target = cli.target.as_deref();

    // For ESP32, --flash defaults to fast deploy unless --full-flash is present.
    if target == Some("esp32") && is_flash && !is_full_flash {
        is_fast_deploy = true;
    }

    let no_shaking = cli.no_shaking;
    let no_std_lib = cli.no_std_lib;
    let keep_documentation = cli.keep_documentation;
    let is_serve = cli.serve;
    let webroot = cli.webroot.clone().unwrap_or_else(|| ".".to_string());

    if let Some(dir) = &cli.build_module {
        return build_module(dir, cli.target.as_deref(), cli.output.as_deref(), cli.keep_documentation, cli.no_resources);
    }
    if let Some(home) = &cli.modules_home {
        if !matches!(cli.target.as_deref(), Some("native")) && !cli.build {
            bail!("--modules-home applies to native builds: use it with --target native or --build");
        }
        let _ = MODULES_HOME.set(home.clone());
    }

    if is_serve {
        #[cfg(feature = "server")]
        {
            // MiniServer parity: <webroot>/.env is loaded before the server starts (cwd .env was loaded at startup).
            match matchbox_utility::env_file::load(None, &Path::new(&webroot).join(".env")) {
                Ok(vars) => matchbox_utility::env_file::apply(&vars),
                Err(e) => eprintln!("[matchbox] cannot read {webroot}/.env: {e}"),
            }
            let port = cli
                .port
                .as_deref()
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(8080);
            let host = cli.host.clone().unwrap_or_else(|| "127.0.0.1".to_string());
            let server_args = matchbox_server::Args {
                port,
                host,
                webroot,
                config: None,
                app: None,
            };

            let rt = tokio::runtime::Runtime::new().unwrap();
            return rt.block_on(matchbox_server::run_server(server_args));
        }
        #[cfg(not(feature = "server"))]
        {
            bail!("Server feature not enabled in this build.");
        }
    }

    let keep_symbols: Vec<String> = cli
        .keep
        .as_deref()
        .map(|val| val.split(',').map(|s| s.trim().to_string()).collect())
        .unwrap_or_default();

    let output: Option<PathBuf> = cli.output.as_ref().map(PathBuf::from);

    if target == Some("wasi-http") {
        let out_path = output
            .clone()
            .unwrap_or_else(|| PathBuf::from(&webroot).with_extension("wasm"));
        produce_wasi_http_webroot_artifact(Path::new(&webroot), &out_path)?;
        return Ok(());
    }

    let extra_module_paths: Vec<PathBuf> = cli.modules.iter().map(PathBuf::from).collect();

    // `cliGetArgs()` skips element 0, which is the executable (as in a native binary).
    let script_args: Vec<String> = std::iter::once(all_args[0].clone())
        .chain(cli.script_args.iter().cloned())
        .collect();
    let filename = cli.file.as_ref();

    // Resources: resources/ next to the program and each --resources folder; read from disk when the
    // program runs from source, packed into a native build.
    let resource_folders: Vec<PathBuf> = cli.resources.iter().map(PathBuf::from).collect();
    for folder in &resource_folders {
        if !folder.is_dir() {
            bail!("--resources {}: not a folder", folder.display());
        }
    }
    matchbox_vm::resources::use_folders(matchbox_vm::resources::folders_for(filename.map(Path::new), &resource_folders));

    let module_entry = match (&cli.module_entry, filename) {
        (Some(name), _) => Some(name.clone()),
        (None, Some(name)) if !is_build => bare_module_name(name, &extra_module_paths),
        _ => None,
    };
    if let Some(name) = module_entry {
        require_module_main(&name, &extra_module_paths, target.is_some())?;
        // The program is generated; this path only names it in messages and is never read.
        let program = PathBuf::from(format!("{name}.module.bxs"));
        return process_file_with_args(
            &program, is_build, target, keep_symbols, no_shaking, no_std_lib, keep_documentation, output.as_deref(),
            &extra_module_paths, is_flash, chip, is_fast_deploy, is_watch, is_full_flash, esp32_web, script_args,
            ClassEntry::Module(name),
        );
    }

    match filename {
        Some(name) => {
            let path = Path::new(name);
            if path.is_dir() {
                process_directory(
                    path,
                    is_build,
                    target,
                    keep_symbols,
                    no_shaking,
                    no_std_lib,
                    keep_documentation,
                    output.as_deref(),
                    &extra_module_paths,
                    is_flash,
                    chip,
                    is_fast_deploy,
                    is_watch,
                    is_full_flash,
                    esp32_web,
                    &script_args,
                )?;
            } else {
                process_file_with_args(
                    path,
                    is_build,
                    target,
                    keep_symbols,
                    no_shaking,
                    no_std_lib,
                    keep_documentation,
                    output.as_deref(),
                    &extra_module_paths,
                    is_flash,
                    chip,
                    is_fast_deploy,
                    is_watch,
                    is_full_flash,
                    esp32_web,
                    script_args,
                    ClassEntry::Main,
                )?;
            }
        }
        None => {
            if is_build || target.is_some() {
                bail!("No filename provided for build/target");
            }
            run_repl()?;
        }
    }

    Ok(())
}

/// Options and script arguments of a `matchbox` invocation, parsed like BoxLang's `BoxRunner`:
/// MatchBox options are consumed in order; the first token that is not one of them is the target
/// (file); everything after it belongs to the script. `-h/--help` and `-v/--version` only mean help
/// and version when they are the sole token left, so `matchbox app.bxs -v` runs `app.bxs` with `-v`.
/// Unknown options are not rejected: like BoxLang they fall through as positionals.
#[derive(Debug, Default, PartialEq)]
struct CliOptions {
    help: bool,
    version: bool,
    verbose: bool,
    build: bool,
    flash: bool,
    full_flash: bool,
    watch: bool,
    esp32_web: bool,
    fast_deploy: bool,
    no_shaking: bool,
    no_std_lib: bool,
    /// `--keep-documentation`: keep the documentation blocks of the classes in the compiled output.
    keep_documentation: bool,
    serve: bool,
    target: Option<String>,
    /// `--platform NAME`: the operating system and processor of a `--target native` build.
    platform: Option<String>,
    /// `--runner FILE`: the runner a `--target native` build starts from, instead of the embedded or downloaded one.
    runner: Option<String>,
    /// `--list-platforms`: show the platforms a native build can target.
    list_platforms: bool,
    /// `--verify-payload FILE`: check that a native program still carries its payload.
    verify_payload: Option<String>,
    chip: Option<String>,
    keep: Option<String>,
    output: Option<String>,
    webroot: Option<String>,
    port: Option<String>,
    host: Option<String>,
    modules: Vec<String>,
    /// `--resources DIR` (repeatable): folders packed with the program besides its `resources/`
    resources: Vec<String>,
    /// `--build-module DIR`: compile the module in DIR (and its nested modules) to a `.bxb` bundle.
    build_module: Option<String>,
    /// `--modules-home PATH`: the folder a native app loads `.bxb` module bundles from at startup.
    modules_home: Option<String>,
    /// `--no-resources`: leave a module's `resources/` folder out of its bundle.
    no_resources: bool,
    file: Option<String>,
    script_args: Vec<String>,
    /// `--bx-*` options (BoxLang's runtime flags).
    bx_debug: bool,
    bx_config: Option<String>,
    bx_home: Option<String>,
    bx_code: Option<String>,
    eval: Option<String>,
    bx_print_ast: bool,
    bx_transpile: bool,
    /// The module whose `ModuleConfig.main( args )` runs, from `module:<name>` or a bare module name.
    module_entry: Option<String>,
}

fn parse_cli(args: &[String]) -> std::result::Result<CliOptions, String> {
    let mut cli = CliOptions::default();
    // Runtime startup flags are honored anywhere in the argument list and never reach the script
    // (BoxLang's pre-parse pass); both `--bx-config path` and `--bx-config=path` are accepted.
    let mut rest: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let arg = args[i].as_str();
        let lower = arg.to_ascii_lowercase();
        let name = lower.split_once('=').map_or(lower.as_str(), |(name, _)| name);
        if lower == "--bx-debug" {
            cli.bx_debug = true;
        } else if name == "--bx-config" || name == "--bx-home" {
            let value = match arg.split_once('=') {
                Some((_, value)) => value.to_string(),
                None => {
                    i += 1;
                    args.get(i)
                        .ok_or_else(|| format!("Missing path for {name}, it must be the next argument. [{name} /path]"))?
                        .clone()
                }
            };
            if name == "--bx-config" {
                cli.bx_config = Some(value);
            } else {
                cli.bx_home = Some(value);
            }
        } else {
            rest.push(arg.to_string());
        }
        i += 1;
    }

    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        match arg.to_ascii_lowercase().as_str() {
            "--bx-printast" => cli.bx_print_ast = true,
            "--bx-transpile" => cli.bx_transpile = true,
            "--bx-code" => {
                i += 1;
                cli.bx_code = Some(
                    rest.get(i)
                        .ok_or_else(|| "Missing inline code to execute with --bx-code flag.".to_string())?
                        .clone(),
                );
                break;
            }
            "--eval" | "-e" => {
                if cli.eval.is_some() { return Err("--eval may only be specified once".into()); }
                i += 1;
                let source = rest.get(i).ok_or("--eval requires inline source")?;
                if source.trim().is_empty() { return Err("--eval was given empty source code".into()); }
                cli.eval = Some(source.clone());
            }
            "--verbose" => cli.verbose = true,
            "--build" => cli.build = true,
            "--flash" => cli.flash = true,
            "--full-flash" => cli.full_flash = true,
            "--watch" => cli.watch = true,
            "--esp32-web" => cli.esp32_web = true,
            "--fast-deploy" => cli.fast_deploy = true,
            "--no-shaking" => cli.no_shaking = true,
            "--no-std-lib" => cli.no_std_lib = true,
            "--keep-documentation" => cli.keep_documentation = true,
            "--no-resources" => cli.no_resources = true,
            "--serve" => cli.serve = true,
            "--list-platforms" => cli.list_platforms = true,
            option @ ("--target" | "--platform" | "--runner" | "--verify-payload" | "--chip" | "--keep" | "--output" | "-o" | "--webroot" | "--port"
            | "--host" | "--module" | "--resources" | "--build-module" | "--modules-home") => {
                i += 1;
                let value = rest
                    .get(i)
                    .ok_or_else(|| format!("Option '{arg}' requires a value"))?
                    .clone();
                match option {
                    "--target" => cli.target = Some(value),
                    "--platform" => cli.platform = Some(value),
                    "--runner" => cli.runner = Some(value),
                    "--verify-payload" => cli.verify_payload = Some(value),
                    "--chip" => cli.chip = Some(value),
                    "--keep" => cli.keep = Some(value),
                    "--output" | "-o" => cli.output = Some(value),
                    "--build-module" => cli.build_module = Some(value),
                    "--modules-home" => cli.modules_home = Some(value),
                    "--webroot" => cli.webroot = Some(value),
                    "--port" => cli.port = Some(value),
                    "--host" => cli.host = Some(value),
                    "--resources" => cli.resources.push(value),
                    _ => cli.modules.push(value),
                }
            }
            lower if lower.starts_with("module:") => {
                cli.module_entry = Some(arg["module:".len()..].to_string());
                cli.script_args = rest[i + 1..].to_vec();
                break;
            }
            _ => {
                cli.file = Some(arg.to_string());
                cli.script_args = rest[i + 1..].to_vec();
                break;
            }
        }
        i += 1;
    }
    if cli.eval.is_some() && (cli.file.is_some() || cli.bx_code.is_some() || cli.bx_print_ast
        || cli.build || cli.target.is_some() || cli.serve || cli.watch || cli.flash
        || cli.full_flash || cli.output.is_some()) {
        return Err("--eval cannot be combined with file arguments, --bx-code, --bx-printAST, --build, --target, --serve, --watch, --flash, --full-flash or --output".into());
    }
    // Help and version are global only when nothing else is left (BoxLang: `cliArgs.size() == 1`).
    if cli.bx_code.is_none() && cli.eval.is_none() && cli.script_args.is_empty() {
        match cli.file.as_deref().map(|f| f.to_ascii_lowercase()).as_deref() {
            Some("-h" | "--help") => {
                cli.help = true;
                cli.file = None;
            }
            Some("-v" | "--version") => {
                cli.version = true;
                cli.file = None;
            }
            _ => {}
        }
    }
    Ok(cli)
}

fn usage_text() -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let _ = writeln!(out, "Usage: matchbox [options] [file.bxs|file.bxb|directory] [script arguments]");
    let _ = writeln!(out, "       matchbox [options] module:<name> [module arguments]");
    let _ = writeln!(out, "       matchbox esp32-doctor");
    let _ = writeln!(out, "\nOptions:");
    let _ = writeln!(out, "  -h, --help          Show this help message (when it is the only argument)");
    let _ = writeln!(out, "  -v, --version       Show version information (when it is the only argument)");
    let _ = writeln!(out, "  --verbose           Emit verbose build logging");
    let _ = writeln!(out, "  --bx-debug          Enable debug mode (verbose logging and timing); honored anywhere, never passed to the script");
    let _ = writeln!(out, "  --bx-code <code>    Execute inline BoxLang code");
    let _ = writeln!(out, "  -e, --eval <source> Execute inline BoxLang source (cannot combine with files or build/server options)");
    let _ = writeln!(out, "  --bx-printAST       Print the AST (JSON) of a file, --bx-code or stdin");
    let _ = writeln!(out, "  --bx-config <path>  Config file layered over <home>/config/boxlang.json and ./boxlang.json");
    let _ = writeln!(out, "  --bx-home <path>    MatchBox home (default: MATCHBOX_HOME, then ~/.matchbox)");
    let _ = writeln!(out, "  --bx-transpile      Accepted for BoxLang compatibility; not supported by MatchBox");
    let _ = writeln!(out, "  --build             Compile to bytecode (.bxb)");
    let _ = writeln!(out, "  --target <native>   Produce a standalone native binary");
    let _ = writeln!(out, "  --platform <name>   With --target native: build for another operating system and processor (see --list-platforms)");
    let _ = writeln!(out, "  --runner <file>     With --target native: start from this runner file instead of the embedded or downloaded one");
    let _ = writeln!(out, "  --list-platforms    List the platforms a native build can target and where each runner comes from");
    let _ = writeln!(out, "  --verify-payload <file> Check that a native program still carries its payload (for example after signing)");
    let _ = writeln!(out, "  --target <wasi>     Produce a standalone WASI container binary");
    let _ = writeln!(out, "  --target <wasi-http> Produce a WASI HTTP component from --webroot");
    let _ = writeln!(out, "  --target <wasm>     Produce a standalone WASM binary (Web)");
    let _ = writeln!(out, "  --target <js>       Produce a JavaScript module wrapper");
    let _ = writeln!(out, "  --target <esp32>    Produce an ESP32 firmware binary");
    let _ = writeln!(out, "  --esp32-web         Enable the embedded routed web runtime build flavor for ESP32");
    let _ = writeln!(out, 
        "  --flash             Flash to device. Defaults to fast bytecode-only flash for ESP32."
    );
    let _ = writeln!(out, "  --full-flash        Force a full firmware flash (includes VM/Runner)");
    let _ = writeln!(out, 
        "  --fast-deploy       (Deprecated) Use --flash instead, which is now fast by default."
    );
    let _ = writeln!(out, "  --chip <name>       The target ESP32 chip (e.g. esp32, esp32s3, esp32c3)");
    let _ = writeln!(out, "  --keep <symbols>    Comma-separated list of BIFs to preserve");
    let _ = writeln!(out, "  --no-shaking        Disable tree-shaking and include all prelude BIFs");
    let _ = writeln!(out, "  --no-std-lib        Exclude the standard library (prelude) entirely");
    let _ = writeln!(out, "  --output <path>     Set the output file path for compiled artifacts");
    let _ = writeln!(out, "  --resources <dir>   Add a folder of resource files (repeatable; resources/ next to the program is always used)");
    let _ = writeln!(out, "                      Read with resourceRead( path ); packed into native binaries");
    let _ = writeln!(out, "  --build-module <dir> Compile the module in <dir> and its nested modules to one .bxb bundle (--output <file>)");
    let _ = writeln!(out, "                      --keep-documentation applies; --no-resources leaves out resources/");
    let _ = writeln!(out, "  --modules-home <path> With --target native: the folder the app loads .bxb module bundles from at startup");
    let _ = writeln!(out, "                      A relative path is taken from the user config folder; MATCHBOX_MODULES_HOME replaces it");
    let _ = writeln!(out, "  --keep-documentation  Keep the documentation blocks of classes in compiled output, for getMetadata()");
    let _ = writeln!(out, "  --serve             Start the built-in web server");
    let _ = writeln!(out, "  --port <number>     Web server port (default: 8080)");
    let _ = writeln!(out, "  --host <address>    Web server host (default: 127.0.0.1)");
    let _ = writeln!(out, "  --webroot <path>    Web server root directory (default: .)");
    let _ = writeln!(out, 
        "  --module <path>     Load a BoxLang module directory (may be specified multiple times)"
    );
    let _ = writeln!(out, "\nCommands:");
    let _ = writeln!(out, "  module:<name>       Run main( args ) of a module's ModuleConfig.bx; a bare module name works too.");
    let _ = writeln!(out, "                      Everything after it goes to main, and the integer it returns is the exit code.");
    let _ = writeln!(out, "                      With --target native the binary runs the module the same way.");
    let _ = writeln!(out, "  esp32-doctor        Check ESP32 build/flash prerequisites and print fixes");
    let _ = writeln!(out, "  lambda invoke <path> --event <event.json>");
    let _ = writeln!(out, 
        "  lambda deploy <path> --function <name> --bootstrap <path> [--role <arn>] [--public] [--url]"
    );
    let _ = writeln!(out, "\nOptions must come before the file name; everything after it is passed to the script");
    let _ = writeln!(out, "and read with cliGetArgs(), exactly like BoxLang.");
    let _ = writeln!(out, "If no file is provided, matchbox starts in REPL mode.");
    out
}

/// Bootstrap the MatchBox runtime home: `.env` files, the home directory, the layered `boxlang.json` config and logging.
///
/// `home` and `config` are the `--bx-home` and `--bx-config` values, when given.
///
/// A failure is a warning unless `strict`, so a read-only home never stops a script from running. `strict` is set
/// when the user passed `--bx-home` or `--bx-config`, because those must work.
///
/// # Errors
///
/// Returns the bootstrap error only when `strict` is true. See [`matchbox_utility::bootstrap::bootstrap_with`].
/// The MatchBox home of this process, set when the runtime starts.
#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
static RUNTIME_HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
fn init_runtime(home: Option<&str>, config: Option<&str>, strict: bool) -> Result<()> {
    match matchbox_utility::bootstrap::bootstrap(home, config) {
        Ok(runtime) => {
            // The services read their settings (`caches`, `cluster`, `scheduler`, `security`) from the layered configuration.
            matchbox_vm::services::configure(&matchbox_vm::services::ServiceConfig { raw: &runtime.config.raw, home: &runtime.home })
                .map_err(anyhow::Error::msg)?;
            let _ = RUNTIME_HOME.set(runtime.home.clone());
            Ok(())
        }
        Err(e) if strict => bail!("{e}"),
        Err(e) => {
            eprintln!("[matchbox] runtime home setup failed: {e}");
            Ok(())
        }
    }
}

#[cfg(any(target_family = "wasm", target_os = "espidf"))]
fn init_runtime(_home: Option<&str>, _config: Option<&str>, _strict: bool) -> Result<()> {
    Ok(())
}

/// `matchbox schedule Scheduler.bx`: runs a scheduler class until Ctrl+C, then shuts it down.
/// Usage mistakes (not a `.bx` file, a missing file) are one line on stderr and exit code 1, like
/// `boxlang schedule`.
///
/// # Errors
///
/// Fails when the class cannot be compiled or the scheduler raises an error while running.
#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
fn run_schedule(args: &[String]) -> Result<()> {
    let flag_value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let (home, config) = (flag_value("--bx-home"), flag_value("--bx-config"));
    if args.first().is_some_and(|a| a == "--help" || a == "-h") {
        schedule_report::print_help();
        return Ok(());
    }
    let file = args
        .iter()
        .enumerate()
        .find(|(i, a)| !a.starts_with('-') && !(*i > 0 && matches!(args[*i - 1].as_str(), "--bx-home" | "--bx-config")))
        .map(|(_, a)| a);
    let Some(file) = file else {
        // No scheduler file: the report of the configuration, the loaded schedulers and tasks.json.
        init_runtime(home.as_deref(), config.as_deref(), home.is_some() || config.is_some())?;
        let landscape = schedule_report::Landscape {
            settings: matchbox_vm::bifs::scheduler::settings(),
            home: RUNTIME_HOME.get().cloned().unwrap_or_default(),
        };
        if args.iter().any(|a| a == "--json") {
            println!("{}", schedule_report::pretty(&schedule_report::report_json(&landscape)));
        } else {
            schedule_report::print_report(&landscape);
        }
        return Ok(());
    };
    if !file.to_ascii_lowercase().ends_with(".bx") {
        eprintln!("Scheduler must be a .bx file, found: {file}");
        std::process::exit(1);
    }
    let path = Path::new(file);
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if !absolute.is_file() {
        eprintln!("Scheduler file not found: {}", absolute.display());
        std::process::exit(1);
    }
    init_runtime(home.as_deref(), config.as_deref(), home.is_some() || config.is_some())?;
    ctrlc::set_handler(matchbox_vm::bifs::scheduler::request_stop)?;
    process_file_with_args(
        path, false, None, Vec::new(), false, false, false, None, &[], false, None, false, false, false, false,
        Vec::new(), ClassEntry::Scheduler,
    )
}

/// The scheduler host needs signals and threads that these targets do not have.
#[cfg(any(target_family = "wasm", target_os = "espidf"))]
fn run_schedule(_args: &[String]) -> Result<()> {
    bail!("matchbox schedule is not available on this target")
}

fn run_lambda_command(args: &[String]) -> Result<()> {
    match args.first().map(|arg| arg.as_str()) {
        Some("invoke") => run_lambda_invoke(&args[1..]),
        Some("deploy") => run_lambda_deploy(&args[1..]),
        Some(command) => bail!(
            "Unknown lambda command '{}'. Expected 'invoke' or 'deploy'.",
            command
        ),
        None => bail!("Missing lambda command. Expected 'invoke' or 'deploy'."),
    }
}

fn run_lambda_invoke(args: &[String]) -> Result<()> {
    let source_path = args
        .iter()
        .find(|arg| !arg.starts_with("--"))
        .ok_or_else(|| {
            anyhow::anyhow!("lambda invoke requires a Lambda.bx file or project path")
        })?;
    let event_path = value_after(args, "--event")
        .ok_or_else(|| anyhow::anyhow!("lambda invoke requires --event <event.json>"))?;

    let event_source = fs::read_to_string(event_path)
        .with_context(|| format!("failed to read event file {}", event_path))?;
    let event: serde_json::Value = serde_json::from_str(&event_source)
        .with_context(|| format!("failed to parse event JSON {}", event_path))?;
    let runtime = matchbox_lambda_runner::LambdaRuntime::discover(Path::new(source_path))?;
    let response = runtime.invoke_json(event)?;
    println!("{}", serde_json::to_string_pretty(&response)?);
    Ok(())
}

fn value_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|idx| args.get(idx + 1))
        .map(String::as_str)
}

fn run_lambda_deploy(args: &[String]) -> Result<()> {
    use matchbox_lambda_runner::{
        deploy::{DeployOptions, FunctionUrlAuth, ProcessAwsCli, deploy_with_cli},
        packaging::{BootstrapStubs, LambdaArchitecture},
    };

    let source_path = args
        .iter()
        .find(|arg| !arg.starts_with("--"))
        .ok_or_else(|| {
            anyhow::anyhow!("lambda deploy requires a Lambda.bx file or project path")
        })?;
    let function_name = value_after(args, "--function")
        .ok_or_else(|| anyhow::anyhow!("lambda deploy requires --function <name>"))?
        .to_string();
    let bootstrap_path = value_after(args, "--bootstrap").ok_or_else(|| {
        anyhow::anyhow!(
            "lambda deploy currently requires --bootstrap <path> until release stubs are embedded"
        )
    })?;
    let bootstrap = fs::read(bootstrap_path)
        .with_context(|| format!("failed to read bootstrap {}", bootstrap_path))?;
    let architecture = match value_after(args, "--arch").unwrap_or("arm64") {
        "arm64" => LambdaArchitecture::Arm64,
        "x86_64" => LambdaArchitecture::X86_64,
        other => bail!("unsupported Lambda architecture '{}'", other),
    };
    let zip_path = value_after(args, "--out")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from("target")
                .join("lambda")
                .join(format!("{function_name}.zip"))
        });
    let function_url = match (
        args.contains(&"--public".to_string()),
        args.contains(&"--url".to_string()),
    ) {
        (true, true) => bail!("Use only one of --public or --url"),
        (true, false) => Some(FunctionUrlAuth::None),
        (false, true) => Some(FunctionUrlAuth::AwsIam),
        (false, false) => None,
    };
    let memory = value_after(args, "--memory")
        .map(|value| value.parse::<u16>())
        .transpose()
        .context("--memory must be a number")?;
    let timeout = value_after(args, "--timeout")
        .map(|value| value.parse::<u16>())
        .transpose()
        .context("--timeout must be a number")?;

    let stubs = match architecture {
        LambdaArchitecture::Arm64 => BootstrapStubs {
            arm64: &bootstrap,
            x86_64: &[],
        },
        LambdaArchitecture::X86_64 => BootstrapStubs {
            arm64: &[],
            x86_64: &bootstrap,
        },
    };
    let options = DeployOptions {
        source_path: PathBuf::from(source_path),
        zip_path,
        function_name,
        role: value_after(args, "--role").map(str::to_string),
        profile: value_after(args, "--profile").map(str::to_string),
        region: value_after(args, "--region").map(str::to_string),
        architecture,
        memory,
        timeout,
        function_url,
    };

    let mut cli = ProcessAwsCli;
    let result = deploy_with_cli(&options, stubs, &mut cli)?;
    println!(
        "{} {}",
        if result.created { "Created" } else { "Updated" },
        options.function_name
    );
    if let Some(url) = result.function_url {
        println!("{}", url);
    }
    Ok(())
}

/// `--bx-printAST`: print the AST as JSON for a file, inline code (`--bx-code`) or stdin.
fn print_ast(cli: &CliOptions) -> Result<()> {
    let (source, name) = match (&cli.file, &cli.bx_code) {
        (Some(file), _) => (fs::read_to_string(file).with_context(|| format!("Cannot read {file}"))?, Some(file.clone())),
        (None, Some(code)) => (code.clone(), None),
        (None, None) => {
            use std::io::Read;
            let mut source = String::new();
            io::stdin().read_to_string(&mut source)?;
            (source, None)
        }
    };
    let ast = matchbox_compiler::inspect::inspect(&source, name.as_deref(), false, false)
        .map_err(|e| anyhow::anyhow!("{} {}", "Parse Error:".red().bold(), e))?;
    println!("{}", serde_json::to_string_pretty(&ast)?);
    Ok(())
}

/// `--bx-code`: compile and run a source string like a script file.
fn run_inline_code(filename: &str, code: &str, no_shaking: bool, no_std_lib: bool, cli_args: Vec<String>) -> Result<()> {
    let ast = parser::parse(code, Some(filename))
        .map_err(|e| anyhow::anyhow!("{} {}", "Parse Error:".red().bold(), e))?;
    let mut chunk = matchbox_compiler::compile_with_treeshaking(
        filename,
        &ast,
        code,
        Vec::new(),
        no_shaking,
        no_std_lib,
        false,
        &[],
    )
    .map_err(|e| anyhow::anyhow!("Compiler Error in {}: {}", filename, e))?;
    chunk.reconstruct_functions();
    run_chunk_with_args(chunk, &[], cli_args)
}

/// The `--platform` and `--runner` of the native build being made, read where the runner is chosen. A build is one
/// command, so a process-wide value avoids passing it through every build function (like [`MODULES_HOME`]).
#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
static RUNNER_REQUEST: std::sync::OnceLock<runners::RunnerRequest> = std::sync::OnceLock::new();

/// The targets `--target` accepts. For another operating system or processor use `--target native --platform`.
const TARGETS: [&str; 6] = ["native", "wasi", "wasi-http", "wasm", "js", "esp32"];

/// Runs `--list-platforms` and `--verify-payload`, which only report. Returns whether one of them ran.
///
/// # Errors
///
/// Fails when `--verify-payload` finds no usable payload, or when either is combined with a build.
#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
fn run_platform_commands(cli: &CliOptions) -> Result<bool> {
    if !cli.list_platforms && cli.verify_payload.is_none() {
        return Ok(false);
    }
    if cli.list_platforms && cli.verify_payload.is_some() {
        bail!("--list-platforms and --verify-payload cannot be combined");
    }
    if cli.build || cli.target.is_some() || cli.file.is_some() || cli.serve {
        bail!("--list-platforms and --verify-payload report only and cannot be combined with a build or a script");
    }
    if cli.list_platforms {
        print!("{}", runners::describe(RUNTIME_HOME.get().map(PathBuf::as_path)));
    } else if let Some(file) = &cli.verify_payload {
        println!("{}", payload_check::verify_file(Path::new(file))?);
    }
    Ok(true)
}

/// `--list-platforms` and `--verify-payload` need a desktop host.
#[cfg(any(target_family = "wasm", target_os = "espidf"))]
fn run_platform_commands(_: &CliOptions) -> Result<bool> {
    Ok(false)
}

/// Checks `--target`, `--platform` and `--runner` against each other and records the runner request.
///
/// # Errors
///
/// Fails on a `--target` that is not one of [`TARGETS`] (`--build-module` takes a Rust target triple instead, since
/// module artifacts are keyed by it), on `--platform` or `--runner` without `--target native`, and on a
/// `--platform` that is not a known platform name.
fn check_native_options(cli: &CliOptions) -> Result<()> {
    if let Some(target) = cli.target.as_deref().filter(|target| cli.build_module.is_none() && !TARGETS.contains(target)) {
        bail!(
            "unknown --target '{target}'; valid targets: {}. To build for another operating system or processor use --target native --platform <name> (see --list-platforms)",
            TARGETS.join(", ")
        );
    }
    if (cli.platform.is_some() || cli.runner.is_some()) && (cli.target.as_deref() != Some("native") || cli.build || cli.build_module.is_some()) {
        bail!("--platform and --runner apply to native builds: use them with --target native");
    }
    #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
    {
        let platform = cli.platform.as_deref().map(str::parse).transpose()?;
        let _ = RUNNER_REQUEST.set(runners::RunnerRequest { platform, file: cli.runner.as_ref().map(PathBuf::from) });
    }
    Ok(())
}

fn print_version() {
    let commit = env!("GIT_COMMIT");
    let date = env!("BUILD_DATE");
    let version = env!("MATCHBOX_BUILD_VERSION");
    println!("matchbox version {}", version);
    println!("commit: {}", commit);
    println!("built on: {}", date);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DoctorLevel {
    Ok,
    Warn,
    Fail,
}

impl DoctorLevel {
    fn label(self) -> &'static str {
        match self {
            DoctorLevel::Ok => "ok",
            DoctorLevel::Warn => "warning",
            DoctorLevel::Fail => "fail",
        }
    }
}

fn run_esp32_doctor() -> Result<()> {
    let mut worst = DoctorLevel::Ok;

    println!("MatchBox ESP32 doctor");
    println!();

    let idf_path = std_env::var("IDF_PATH").ok();
    match &idf_path {
        Some(path) => {
            let toolchain = Path::new(path).join("tools/cmake/toolchain-esp32s3.cmake");
            if toolchain.exists() {
                doctor_report(&mut worst, DoctorLevel::Ok, format!("IDF_PATH={path}"));
            } else {
                doctor_report(
                    &mut worst,
                    DoctorLevel::Fail,
                    format!(
                        "IDF_PATH is set to {path}, but {}/tools/cmake/toolchain-esp32s3.cmake is missing.",
                        path
                    ),
                );
            }
        }
        None => doctor_report(
            &mut worst,
            DoctorLevel::Fail,
            "IDF_PATH is not set. Run `source <esp-idf>/export.sh` before `matchbox --target esp32`.",
        ),
    }

    let idf_version = command_output("idf.py", &["--version"]);
    match idf_version {
        Some(version) => doctor_report(
            &mut worst,
            DoctorLevel::Ok,
            format!("idf.py --version => {version}"),
        ),
        None => doctor_report(
            &mut worst,
            DoctorLevel::Fail,
            "`idf.py` is not runnable in this shell. Activate ESP-IDF first with `source <esp-idf>/export.sh`.",
        ),
    }

    match std_env::var("RUSTUP_TOOLCHAIN") {
        Ok(toolchain) if toolchain == "esp" => {
            doctor_report(&mut worst, DoctorLevel::Ok, "RUSTUP_TOOLCHAIN=esp")
        }
        Ok(toolchain) => doctor_report(
            &mut worst,
            DoctorLevel::Warn,
            format!(
                "RUSTUP_TOOLCHAIN={toolchain}. For `matchbox --target esp32`, use `export RUSTUP_TOOLCHAIN=esp`."
            ),
        ),
        Err(_) => doctor_report(
            &mut worst,
            DoctorLevel::Warn,
            "RUSTUP_TOOLCHAIN is not set. This is fine for rebuilding MatchBox itself, but ESP32 builds should run with `export RUSTUP_TOOLCHAIN=esp`.",
        ),
    }

    for tool in ["cargo", "cmake", "ninja", "ldproxy", "espflash"] {
        match find_in_path(tool) {
            Some(path) => doctor_report(
                &mut worst,
                DoctorLevel::Ok,
                format!("{tool} => {}", path.display()),
            ),
            None => doctor_report(
                &mut worst,
                if tool == "ldproxy" || tool == "espflash" {
                    DoctorLevel::Fail
                } else {
                    DoctorLevel::Warn
                },
                format!("{tool} is not on PATH."),
            ),
        }
    }

    match std_env::var("LIBCLANG_PATH") {
        Ok(value) => doctor_report(
            &mut worst,
            DoctorLevel::Ok,
            format!("LIBCLANG_PATH={value}"),
        ),
        Err(_) => doctor_report(
            &mut worst,
            DoctorLevel::Warn,
            "LIBCLANG_PATH is not set. On Linux, `export LIBCLANG_PATH=/usr/lib64` may be required if bindgen picks the wrong libclang.",
        ),
    }

    match std_env::var("ESP_IDF_ESPUP_CLANG_SYMLINK") {
        Ok(value) if value == "ignore" => doctor_report(
            &mut worst,
            DoctorLevel::Ok,
            "ESP_IDF_ESPUP_CLANG_SYMLINK=ignore",
        ),
        Ok(value) => doctor_report(
            &mut worst,
            DoctorLevel::Warn,
            format!(
                "ESP_IDF_ESPUP_CLANG_SYMLINK={value}. If bindgen/header parsing fails, try `export ESP_IDF_ESPUP_CLANG_SYMLINK=ignore`."
            ),
        ),
        Err(_) => doctor_report(
            &mut worst,
            DoctorLevel::Warn,
            "ESP_IDF_ESPUP_CLANG_SYMLINK is not set. If bindgen/header parsing fails, try `export ESP_IDF_ESPUP_CLANG_SYMLINK=ignore`.",
        ),
    }

    let stubs_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("stubs");
    for (label, filename) in [
        ("ESP32 stub", "runner_stub_esp32.elf"),
        ("ESP32-S3 stub", "runner_stub_esp32s3.elf"),
        ("ESP32-C3 stub", "runner_stub_esp32c3.elf"),
    ] {
        let path = stubs_dir.join(filename);
        match fs::metadata(&path) {
            Ok(meta) if meta.len() > 0 => doctor_report(
                &mut worst,
                DoctorLevel::Ok,
                format!("{label} is present: {} bytes", meta.len()),
            ),
            Ok(_) => doctor_report(
                &mut worst,
                DoctorLevel::Warn,
                format!(
                    "{label} exists but is empty at {}. MatchBox will fall back to a local build.",
                    path.display()
                ),
            ),
            Err(_) => doctor_report(
                &mut worst,
                DoctorLevel::Warn,
                format!(
                    "{label} is missing at {}. MatchBox will fall back to a local build.",
                    path.display()
                ),
            ),
        }
    }

    if let Ok(cwd) = std_env::current_dir() {
        let cargo_config = cwd.join(".cargo/config.toml");
        if cargo_config.exists() {
            match fs::read_to_string(&cargo_config) {
                Ok(contents)
                    if contents.contains("xtensa-esp32")
                        || contents.contains("riscv32imc-esp-espidf")
                        || contents.contains("target = \"esp\"") =>
                {
                    doctor_report(
                        &mut worst,
                        DoctorLevel::Warn,
                        format!(
                            "{} forces an ESP target. Build the MatchBox CLI from a neutral directory or pass `--target x86_64-unknown-linux-gnu`.",
                            cargo_config.display()
                        ),
                    );
                }
                Ok(_) => doctor_report(
                    &mut worst,
                    DoctorLevel::Ok,
                    format!(
                        "{} found, but it does not force an ESP target.",
                        cargo_config.display()
                    ),
                ),
                Err(error) => doctor_report(
                    &mut worst,
                    DoctorLevel::Warn,
                    format!("Could not read {}: {}", cargo_config.display(), error),
                ),
            }
        }
    }

    report_serial_devices(&mut |level, message| doctor_report(&mut worst, level, message));

    println!();
    match worst {
        DoctorLevel::Ok => println!("ESP32 doctor found no blocking issues."),
        DoctorLevel::Warn => println!(
            "ESP32 doctor found warnings. Builds may still work, but the shell setup is not ideal."
        ),
        DoctorLevel::Fail => println!(
            "ESP32 doctor found blocking issues. Fix the failing items above before using `--target esp32`."
        ),
    }

    Ok(())
}

fn doctor_report(worst: &mut DoctorLevel, level: DoctorLevel, message: impl AsRef<str>) {
    if matches!(level, DoctorLevel::Fail)
        || (matches!(level, DoctorLevel::Warn) && matches!(*worst, DoctorLevel::Ok))
    {
        *worst = level;
    }
    println!("[{}] {}", level.label(), message.as_ref());
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path = std_env::var_os("PATH")?;
    for dir in std_env::split_paths(&path) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let candidate_exe = dir.join(format!("{binary}.exe"));
            if candidate_exe.is_file() {
                return Some(candidate_exe);
            }
        }
    }
    None
}

fn command_output(binary: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(binary).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            None
        } else {
            Some(stderr)
        }
    } else {
        Some(stdout)
    }
}

fn report_serial_devices(report: &mut impl FnMut(DoctorLevel, String)) {
    let devices = serial_devices();
    if devices.is_empty() {
        report(
            DoctorLevel::Warn,
            "No common serial devices were found under /dev (ttyACM*, ttyUSB*, cu.usb*)."
                .to_string(),
        );
        return;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let current_uid = command_output("id", &["-u"]).and_then(|s| s.parse::<u32>().ok());
        let groups = command_output("id", &["-G"])
            .map(|s| {
                s.split_whitespace()
                    .filter_map(|part| part.parse::<u32>().ok())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        for device in devices {
            match fs::metadata(&device) {
                Ok(meta) => {
                    let mode = meta.mode();
                    let uid = meta.uid();
                    let gid = meta.gid();
                    let has_access = current_uid
                        .map(|user| {
                            if user == uid {
                                mode & 0o600 == 0o600
                            } else if groups.contains(&gid) {
                                mode & 0o060 == 0o060
                            } else {
                                mode & 0o006 == 0o006
                            }
                        })
                        .unwrap_or(false);
                    if has_access {
                        report(
                            DoctorLevel::Ok,
                            format!(
                                "Serial device {} is readable/writable in this shell.",
                                device.display()
                            ),
                        );
                    } else {
                        report(
                            DoctorLevel::Warn,
                            format!(
                                "Serial device {} exists but this shell probably cannot open it. Add your user to the owning serial group or flash with `sudo espflash ...` as a fallback.",
                                device.display()
                            ),
                        );
                    }
                }
                Err(error) => report(
                    DoctorLevel::Warn,
                    format!(
                        "Could not inspect serial device {}: {}",
                        device.display(),
                        error
                    ),
                ),
            }
        }
    }

    #[cfg(not(unix))]
    for device in devices {
        report(
            DoctorLevel::Ok,
            format!("Detected serial device {}", device.display()),
        );
    }
}

fn serial_devices() -> Vec<PathBuf> {
    let mut devices = Vec::new();
    #[cfg(unix)]
    if let Ok(entries) = fs::read_dir("/dev") {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                if name.starts_with("ttyACM")
                    || name.starts_with("ttyUSB")
                    || name.starts_with("cu.usb")
                {
                    devices.push(path);
                }
            }
        }
    }
    devices.sort();
    devices
}

pub fn process_file(
    source_path: &Path,
    is_build: bool,
    orig_target: Option<&str>,
    keep_symbols: Vec<String>,
    no_shaking: bool,
    no_std_lib: bool,
    keep_documentation: bool,
    output: Option<&Path>,
    extra_module_paths: &[PathBuf],
    is_flash: bool,
    orig_chip: Option<&str>,
    is_fast_deploy: bool,
    is_watch: bool,
    is_full_flash: bool,
    esp32_web: bool,
) -> Result<()> {
    process_file_with_args(
        source_path,
        is_build,
        orig_target,
        keep_symbols,
        no_shaking,
        no_std_lib,
        keep_documentation,
        output,
        extra_module_paths,
        is_flash,
        orig_chip,
        is_fast_deploy,
        is_watch,
        is_full_flash,
        esp32_web,
        Vec::new(),
        ClassEntry::Main,
    )
}

/// The module a bare command word names, as in `boxlang sampleapp a b`: the module wins over a file or
/// folder of the same name, like on the JVM. Words that are paths or script files are never looked up.
fn bare_module_name(word: &str, extra_module_paths: &[PathBuf]) -> Option<String> {
    let is_program = Path::new(word).extension().is_some_and(|extension| {
        ["bx", "bxs", "bxm", "bxb", "cfc", "cfm", "cfs"].iter().any(|known| extension.eq_ignore_ascii_case(known))
    });
    if word.starts_with('-') || word.contains(['/', '\\']) || is_program {
        return None;
    }
    let cwd = std::env::current_dir().ok()?;
    let modules = modules::discover_modules(&cwd, extra_module_paths).ok()?;
    modules.into_iter().map(|module| module.name).find(|name| name.eq_ignore_ascii_case(word))
}

/// A native build of a module entry must have something to run: fails when a source module's
/// `ModuleConfig.bx` has no `main` method. Modules that are not found are reported when the program runs.
///
/// # Errors
/// Returns an error when `building` and the named module's descriptor has no `main` method.
fn require_module_main(name: &str, extra_module_paths: &[PathBuf], building: bool) -> Result<()> {
    if !building {
        return Ok(());
    }
    let cwd = std::env::current_dir()?;
    let found = modules::discover_modules(&cwd, extra_module_paths)?
        .into_iter()
        .find(|module| module.name.eq_ignore_ascii_case(name));
    if let Some(module) = found {
        if !modules::has_main(&module.path.join("ModuleConfig.bx"))? {
            bail!("Module [{}] is not executable. It must have a 'main' method in its ModuleConfig.bx descriptor.", module.name);
        }
    }
    Ok(())
}

/// What running a class file does with its class.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum ClassEntry {
    /// Construct it and call its `main( args )` method, as `boxlang Task.bx` does.
    #[default]
    Main,
    /// Run it as a scheduler class and wait for Ctrl+C, as `boxlang schedule Task.bx` does.
    Scheduler,
    /// Run the `main( args )` of the named module's `ModuleConfig`, as `boxlang module:<name> a b` does.
    /// The program is generated, so there is no class file.
    Module(String),
}

/// The program that runs a module's `main( args )`.
fn module_entry_source(name: &str) -> String {
    format!("__bxRunModuleMain( \"{}\" );\n", name.replace('"', "\\\"").replace('#', "##"))
}

/// A class file given as the program (`matchbox Task.bx a b`) is run by calling its `main( args )`
/// method, as `boxlang Task.bx` does. Appends `new <Class>()` and the `main` call to the program, or
/// for [`ClassEntry::Scheduler`] the call that hosts the class as a scheduler.
/// A nameless class takes the file name, like classes loaded through `new`.
fn append_class_entry(mut ast: Vec<ast::Statement>, source_path: &Path, entry: ClassEntry) -> Result<Vec<ast::Statement>> {
    let stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Entry")
        .to_string();
    let mut class_name = None;
    for statement in ast.iter_mut() {
        if let ast::StatementKind::ClassDecl { name, .. } = &mut statement.kind {
            if name.is_empty() {
                *name = stem.clone();
            }
            class_name = Some(name.clone());
            break;
        }
    }
    let Some(class_name) = class_name else {
        return Ok(ast);
    };
    let call = match entry {
        ClassEntry::Main => format!(
            "__bxEntry = new {class_name}();\n__bxRunClassMain( __bxEntry, \"{class_name}\" );\n"
        ),
        ClassEntry::Module(_) => unreachable!("a module entry has no class file"),
        ClassEntry::Scheduler => {
            let file = source_path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
            format!("__bxSchedulerHost( \"{class_name}\", \"{file}\" );\n")
        }
    };
    let mut extra = parser::parse(&call, source_path.to_str())
        .map_err(|e| anyhow::anyhow!("Parse Error: {e}"))?;
    ast.append(&mut extra);
    Ok(ast)
}

fn process_file_with_args(
    source_path: &Path,
    is_build: bool,
    orig_target: Option<&str>,
    keep_symbols: Vec<String>,
    no_shaking: bool,
    no_std_lib: bool,
    keep_documentation: bool,
    output: Option<&Path>,
    extra_module_paths: &[PathBuf],
    is_flash: bool,
    orig_chip: Option<&str>,
    is_fast_deploy: bool,
    is_watch: bool,
    is_full_flash: bool,
    esp32_web: bool,
    cli_args: Vec<String>,
    entry: ClassEntry,
) -> Result<()> {
    if source_path.extension().and_then(|s| s.to_str()) == Some("bxb") {
        let bytes = fs::read(source_path)?;
        #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
        if matchbox_vm::payload::locate(&bytes).is_ok() {
            let app = matchbox_vm::bundle::Application::from_executable(&bytes)?;
            let mut vm = source_host_vm(cli_args);
            app.run(&mut vm, &matchbox_vm::bundle::cache_root())?;
            return Ok(());
        }
        let mut chunk: Chunk = matchbox_vm::types::shared::decode(&bytes)?;
        chunk.reconstruct_functions();
        run_chunk_with_args(chunk, &[], cli_args)?;
    } else {
        let source = match &entry {
            ClassEntry::Module(name) => module_entry_source(name),
            _ => fs::read_to_string(source_path)?,
        };
        let ext = source_path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let ast = if ext == "bxm" {
            parser::parse_bxm(&source, source_path.to_str())
                .map_err(|e| anyhow::anyhow!("{} {}", "Parse Error:".red().bold(), e))?
        } else {
            parser::parse(&source, source_path.to_str())
                .map_err(|e| anyhow::anyhow!("{} {}", "Parse Error:".red().bold(), e))?
        };
        let ast = if matches!(ext, "bx" | "cfc") && matches!(orig_target, None | Some("native")) {
            append_class_entry(ast, source_path, entry.clone())?
        } else {
            ast
        };
        #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
        let ast = if matches!(ext, "bx" | "bxs" | "cfc") && matches!(orig_target, None | Some("native")) && !matches!(entry, ClassEntry::Module(_)) {
            app_descriptor::wrap_with_application(ast, source_path)?
        } else {
            ast
        };
        if orig_target == Some("esp32") {
            validate_esp32_target(&ast, esp32_web)?;
        }
        // Discover modules from matchbox.toml (in CWD) and any --module flags.
        let cwd = std::env::current_dir()
            .unwrap_or_else(|_| source_path.parent().unwrap_or(Path::new(".")).to_path_buf());
        let modules_info = modules::discover_modules(&cwd, extra_module_paths)?;
        #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
        {
            // Module invocation paths exist without executing ModuleConfig. Apply explicit
            // mappings last so an application's configured precedence is unchanged.
            let mut mappings: Vec<_> = modules_info.iter().map(|module| matchbox_compiler::mappings::Mapping::new(
                &format!("/bxModules/{}", module.name), &module.path, false,
            )).collect();
            mappings.extend(app_descriptor::collect(source_path)?);
            matchbox_compiler::mappings::set_mappings(mappings);
        }
        let embedded_manifest = if orig_target == Some("esp32") {
            let project_root = source_path.parent().unwrap_or(cwd.as_path());
            embedded::discover_embedded_app(project_root)?
        } else {
            None
        };

        // Module BIFs and settings are installed at runtime, never baked by executing hooks.
        let extra_preludes: Vec<String> = Vec::new();
        let absolute_source = std::path::absolute(source_path).unwrap_or_else(|_| source_path.to_path_buf());
        // A native program has no compiler: its templates are compiled now, and the tree shaker keeps what they use.
        let mut keep_symbols = keep_symbols;
        let uses_modules = !modules_info.is_empty() || modules_home().is_some();
        // A program `.bxb` that carries modules is an application envelope, which packs templates like a native program.
        let packs = matches!(orig_target, Some("native" | "wasm" | "wasi")) || (is_build && uses_modules);
        let packed_templates = pack_templates(packs, &absolute_source, uses_modules, &mut keep_symbols)?;
        let mut chunk = matchbox_compiler::compile_with_treeshaking(
            // absolute, so a binary built from a relative path knows its template wherever it runs
            absolute_source.to_str().unwrap_or("unknown"),
            &ast,
            &source,
            keep_symbols,
            no_shaking,
            no_std_lib,
            !modules_info.is_empty() || modules_home().is_some(),
            &extra_preludes,
        )
        .map_err(|e| anyhow::anyhow!("Compiler Error: {}", e))?;

        chunk.reconstruct_functions();

        if (is_build || orig_target.is_some()) && !keep_documentation {
            chunk.strip_documentation();
        }

        if is_build {
            if modules_info.iter().any(|module| module.has_native) {
                bail!("Source-only native modules require --target native; publish prebuilt artifacts to create a module bytecode bundle");
            }
            let bytes = if !uses_modules { matchbox_vm::types::shared::encode(&chunk)? } else {
                #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
                { matchbox_vm::bundle::Application {
                    chunk: chunk.clone(), modules: module_programs::prepare(&modules_info, matchbox_vm::bundle::TARGET, keep_documentation)?,
                    resources: Default::default(), mappings: runtime_mappings(), modules_home: modules_home(),
                    scheduler: Some(scheduler_boot_chunk()?), templates: packed_templates,
                }.append_to(&[])? }
                #[cfg(any(target_family = "wasm", target_os = "espidf"))]
                { bail!("Module application envelopes currently require a desktop host"); }
            };
            let out_path = output
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| source_path.with_extension("bxb"));
            fs::write(&out_path, bytes)?;
            println!("Compiled to {}", out_path.display());
        } else if let Some(t) = orig_target {
            let project_root = source_path.parent().unwrap_or(Path::new("."));
            let native_dir = project_root.join("native");

            if !modules_info.is_empty() && matches!(t, "wasm" | "wasi" | "js" | "esp32") {
                bail!("Module lifecycle/native artifact bundles currently support desktop targets only");
            }
            if modules_home().is_some() && t != "native" {
                bail!("--modules-home applies to native builds: use it with --target native");
            }
            let has_native_modules = modules_info.iter().any(|m| m.has_native);
            let should_use_fusion = ((native_dir.exists() && native_dir.is_dir())
                || has_native_modules)
                && !(t == "esp32" && esp32_web);
            #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
            if should_use_fusion && t == "native" {
                let request = RUNNER_REQUEST.get().cloned().unwrap_or_default();
                if request.file.is_some() || request.platform.is_some_and(|p| Some(p) != matchbox_vm::platform::Platform::host()) {
                    bail!("Native Fusion compiles Rust code for this machine: --platform and --runner for another platform cannot be used with a native/ folder or native modules");
                }
            }
            if should_use_fusion {
                return produce_fusion_artifact(
                    &chunk,
                    source_path,
                    &native_dir,
                    t,
                    &ast,
                    output,
                    &modules_info,
                    embedded_manifest.as_ref(),
                    is_flash,
                    orig_chip,
                    esp32_web,
                    packed_templates,
                    keep_documentation,
                );
            }

            match t {
                "wasi" | "wasm" => produce_wasi_binary(&chunk, source_path, output, packed_templates)?,
                "js" => browser::packaging::produce_js_bundle(&chunk, source_path, &ast, output)?,
                "esp32" => {
                    let esp32_config = read_esp32_box_config(&cwd)?;
                    // In watch mode, force a full flash on the initial entry so the
                    // on-device runner always matches the current bytecode format.
                    let (fd, ff) = if is_watch {
                        (false, true)
                    } else {
                        (is_fast_deploy, is_full_flash)
                    };
                    produce_esp32_binary(
                        &chunk,
                        source_path,
                        output,
                        is_flash,
                        orig_chip,
                        fd,
                        ff,
                        esp32_web,
                        embedded_manifest.as_ref(),
                        esp32_config.as_ref(),
                    )?;
                }
                _ => produce_native_binary(&chunk, source_path, output, &modules_info, packed_templates, keep_documentation)?,
            }
        } else {
            // Register datasources from matchbox.toml only when actually running.
            #[cfg(all(not(target_arch = "wasm32"), feature = "bif-datasource"))]
            register_datasources_from_config(&cwd)?;

            run_chunk_with_args(chunk, &modules_info, cli_args)?;
        }

        if is_watch {
            if orig_target != Some("esp32") {
                bail!("--watch is currently only supported for --target esp32");
            }
            let chip_str = orig_chip.map(|s| s.to_string());
            println!(
                "WATCH MODE ENABLED: Watching for changes in {}...",
                source_path.parent().unwrap().display()
            );
            return watch_mode(source_path, chip_str, is_full_flash, esp32_web);
        }
    }
    Ok(())
}

fn process_directory(
    path: &Path,
    is_build: bool,
    orig_target: Option<&str>,
    keep_symbols: Vec<String>,
    no_shaking: bool,
    no_std_lib: bool,
    keep_documentation: bool,
    output: Option<&Path>,
    extra_module_paths: &[PathBuf],
    is_flash: bool,
    orig_chip: Option<&str>,
    is_fast_deploy: bool,
    is_watch: bool,
    is_full_flash: bool,
    esp32_web: bool,
    cli_args: &[String],
) -> Result<()> {
    let entry_points = ["index.bxs", "main.bxs", "Application.bx"];
    let mut entry_file = None;
    for ep in entry_points {
        let p = path.join(ep);
        if p.exists() {
            entry_file = Some(p);
            break;
        }
    }
    let entry_file = entry_file.context("No entry point found in directory")?;
    process_file_with_args(
        &entry_file,
        is_build,
        orig_target,
        keep_symbols,
        no_shaking,
        no_std_lib,
        keep_documentation,
        output,
        extra_module_paths,
        is_flash,
        orig_chip,
        is_fast_deploy,
        is_watch,
        is_full_flash,
        esp32_web,
        cli_args.to_vec(),
        ClassEntry::Main,
    )
}

#[cfg(all(not(target_arch = "wasm32"), feature = "bif-datasource"))]
fn register_datasources_from_config(project_dir: &Path) -> Result<()> {
    let configs = modules::read_datasource_configs(project_dir)?;
    for (name, entry) in configs {
        let config = matchbox_vm::datasource::traits::DatasourceConfig {
            driver: entry.driver,
            host: entry.host,
            port: entry.port,
            database: entry.database,
            username: entry.username,
            password: entry.password,
            max_connections: entry.max_connections,
            properties: entry
                .properties
                .into_iter()
                .map(|(key, value)| (key, value.as_str().map_or_else(|| value.to_string(), str::to_string)))
                .collect(),
        };
        match matchbox_vm::datasource::drivers::create(&config) {
            Ok(driver) => matchbox_vm::datasource::registry::register(&name, driver, config),
            Err(error) if error.starts_with("Unknown datasource driver") => {
                eprintln!("Warning: datasource '{name}': {error}, skipping.");
            }
            Err(error) => return Err(anyhow::anyhow!("Failed to create datasource '{name}': {error}")),
        }
    }
    Ok(())
}

pub fn run_chunk(chunk: Chunk, modules: &[modules::ModuleInfo]) -> Result<()> {
    let args: Vec<String> = std_env::args().collect();
    run_chunk_with_args(chunk, modules, args)
}

/// The templates a build packs when `packs` (every template under the entry script's folder and its mappings, module
/// folders included), compiled before the program so that `keep_symbols` can name the prelude functions they use.
/// Native and WASI programs have no compiler, and a program `.bxb` that carries modules runs from its envelope, so
/// those pack; other builds get none.
fn pack_templates(
    packs: bool,
    entry_script: &Path,
    runtime_module_classes: bool,
    keep_symbols: &mut Vec<String>,
) -> Result<matchbox_vm::templates::Templates> {
    #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
    if packs {
        let compiled = matchbox_compiler::templates::compile_dir(entry_script, &matchbox_compiler::mappings::current_mappings(), runtime_module_classes)?;
        keep_symbols.extend(compiled.keep_symbols);
        report_templates(&compiled.report, compiled.templates.chunks.len());
        return Ok(compiled.templates);
    }
    let _ = (packs, entry_script, runtime_module_classes, keep_symbols);
    Ok(matchbox_vm::templates::Templates::default())
}

/// Tells what a native build packed: a warning for every template that did not compile, and with `--verbose` how
/// many templates were packed from which folders, and what a `box.json` `ignore` list left out.
///
/// The build cannot know which templates the program includes (`include name;` names them at run time), so it packs
/// all it finds; `ignore` in the folder's `box.json` is how an app leaves out the ones it never includes.
#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
fn report_templates(report: &matchbox_compiler::templates::TemplateReport, packed: usize) {
    for failed in &report.failed {
        eprintln!(
            "Warning: template {} did not compile and is not in the program, so an include of it fails when the program runs: {}",
            failed.path.display(),
            failed.error
        );
    }
    matchbox_utility::try_log!("templates: {} packed into the program, {} class file(s) compiled as classes, {} failed", packed, report.classes, report.failed.len());
    for root in &report.roots {
        matchbox_utility::try_log!("templates: {} from {} ({})", root.templates, root.folder.display(), root.label);
    }
    for path in &report.ignored {
        matchbox_utility::try_log!("templates: left out by `ignore` in box.json: {}", path.display());
    }
}

/// The mappings found while compiling (`boxlang.json`, `Application.bx`), as the VM's `expandPath` sees them.
#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
fn runtime_mappings() -> Vec<matchbox_vm::paths::PathMapping> {
    matchbox_compiler::mappings::current_mappings()
        .into_iter()
        .map(|m| matchbox_vm::paths::PathMapping::new(&m.name, m.path, m.external))
        .collect()
}

/// A VM for a program the CLI runs with its compiler at hand: from source, or from a `.bxb`. Its `include` serves
/// the program's packed templates and compiles any other template it finds.
fn source_host_vm(args: Vec<String>) -> vm::VM {
    let mut external_bifs = HashMap::new();
    #[allow(unused_mut)]
    let mut native_classes = HashMap::new();
    external_bifs.insert(
        "__bxinclude".to_string(),
        include_bif as types::BxNativeFunction,
    );
    external_bifs.insert(
        "__bxIncludeTemplate".to_string(),
        include_disk_template_bif as types::BxNativeFunction,
    );
    external_bifs.insert(
        "__bxLoadClassFile".to_string(),
        load_class_file_bif as types::BxNativeFunction,
    );

    #[cfg(feature = "bif-tui")]
    {
        native_classes.extend(matchbox_tui::register_classes());
        external_bifs.extend(matchbox_tui::register_bifs());
    }

    let mut vm = vm::VM::new_with_bifs(external_bifs, native_classes);
    // A script is a process: it ends when its main fiber does, whatever threads still run.
    types::BxVM::set_exit_when_main_ends(&mut vm, true);
    vm.set_cli_args(args);
    #[cfg(feature = "jit")]
    vm.enable_jit();
    vm
}

fn run_chunk_with_args(
    chunk: Chunk,
    modules: &[modules::ModuleInfo],
    args: Vec<String>,
) -> Result<()> {
    let mut vm = source_host_vm(args);
    #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
    vm.set_path_mappings(runtime_mappings());

    matchbox_vm::services::set_boot_loader(load_scheduler_boot);
    let ran: Result<()> = (|| {
        if modules.is_empty() {
            matchbox_vm::services::start(&mut vm).map_err(anyhow::Error::msg)?;
            matchbox_vm::services::announce_runtime_start(&mut vm).map_err(anyhow::Error::msg)?;
            let ran = vm.interpret(chunk);
            let ended = matchbox_vm::services::announce_runtime_shutdown(&mut vm, false).map_err(anyhow::Error::msg);
            ran?;
            ended?;
        } else {
            #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
            {
                let prepared = module_programs::prepare(modules, matchbox_vm::bundle::TARGET, true)?;
                if modules.iter().zip(&prepared).any(|(source, compiled)| source.has_native && compiled.artifact.is_none()) {
                    bail!("Source-only native modules require --target native; publish a prebuilt artifact for runtime loading");
                }
                matchbox_vm::bundle::Application { chunk, modules: prepared, resources: Default::default(), mappings: runtime_mappings(), modules_home: None, scheduler: None, templates: Default::default() }.run(&mut vm, &matchbox_vm::bundle::cache_root())?;
            }
            #[cfg(any(target_family = "wasm", target_os = "espidf"))]
            { bail!("Runtime module initialization currently requires a desktop host"); }
        }
        Ok(())
    })();
    // The services end with the program, whether or not it worked, and tell their listeners.
    let ended = matchbox_vm::services::shutdown(&mut vm, false).map_err(anyhow::Error::msg);
    ran?;
    ended
}

fn run_repl() -> Result<()> {
    println!("BoxLang REPL (Rust)");
    println!("Type 'exit' or 'quit' to exit.");

    let args: Vec<String> = std_env::args().collect();
    let mut external_bifs = HashMap::new();
    external_bifs.insert(
        "__bxinclude".to_string(),
        include_bif as types::BxNativeFunction,
    );
    let mut vm = vm::VM::new_with_bifs(external_bifs, HashMap::new());
    vm.set_cli_args(args);

    // Load full prelude for REPL

    let prelude_ast = parser::parse(matchbox_compiler::PRELUDE_SOURCE, Some("prelude.bxs"))?;
    let mut compiler = compiler::Compiler::new("prelude");
    let prelude_chunk = compiler.compile(&prelude_ast, matchbox_compiler::PRELUDE_SOURCE)?;
    vm.interpret(prelude_chunk)?;

    loop {
        print!("bx> ");
        io::stdout().flush()?;

        let mut input = String::new();
        if io::stdin().read_line(&mut input)? == 0 {
            println!();
            break;
        }

        let input = input.trim();
        if input.is_empty() {
            continue;
        }

        if input == "exit" || input == "quit" {
            break;
        }

        match parser::parse(input, Some("repl")) {
            Ok(ast) => {
                let mut compiler = compiler::Compiler::new("repl");
                compiler.is_repl = true;
                match compiler.compile(&ast, input) {
                    Ok(chunk) => match vm.interpret(chunk) {
                        Ok(val) => {
                            if val != types::BxValue::new_null() {
                                println!("=> {}", val);
                            }
                        }
                        Err(e) => println!("{} {}", "Error:".red().bold(), e),
                    },
                    Err(e) => println!("{} {}", "Compiler Error:".red().bold(), e),
                }
            }
            Err(e) => println!("{} {}", "Parse Error:".red().bold(), e),
        }
    }

    Ok(())
}

fn load_embedded_bytecode() -> Result<Chunk> {
    let self_path = std_env::current_exe().map_err(|_| anyhow::anyhow!("Not an executable"))?;
    let bytes = fs::read(self_path)?;
    if bytes.len() < 16 {
        bail!("Too small");
    }
    let footer_start = bytes.len() - 8;
    if &bytes[footer_start..] != MAGIC_FOOTER {
        bail!("No footer");
    }
    let len_start = bytes.len() - 16;
    let mut len_bytes = [0u8; 8];
    len_bytes.copy_from_slice(&bytes[len_start..footer_start]);
    let len = u64::from_le_bytes(len_bytes) as usize;
    let chunk_start = len_start.checked_sub(len).context("Invalid embedded bytecode length")?;
    let chunk_bytes = &bytes[chunk_start..len_start];
    let mut chunk: Chunk = matchbox_vm::types::shared::decode(chunk_bytes)?;
    chunk.reconstruct_functions();
    Ok(chunk)
}

#[cfg(target_arch = "wasm32")]
fn load_wasm_custom_section() -> Result<Chunk> {
    bail!("Custom section loading requires host support in this POC")
}

/// `matchbox --build-module DIR`: compile the module in `dir` and the modules nested in it to one `.bxb` bundle.
///
/// The bundle holds compiled code, the module's `resources/` folder and (for a Rust-backed module) the native
/// library of `target`, so an app built with `--modules-home` loads it without a compiler. The
/// documentation of its classes is left out unless `keep_documentation`.
///
/// # Errors
/// Returns an error when `dir` is not a module, a module does not compile or has no library for `target`, or the
/// bundle cannot be written.
#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
fn build_module(dir: &str, target: Option<&str>, output: Option<&str>, keep_documentation: bool, no_resources: bool) -> Result<()> {
    let root = Path::new(dir);
    let tree = modules::discover_module_tree(root)?;
    let name = tree.last().map(|m| m.name.clone()).context("No module found in the given folder")?;
    let target = module_programs::output_target(target);
    let bundle = module_programs::build_bundle(&tree, target, module_programs::BundleOptions { keep_documentation, no_resources })?;
    let root_info = tree.iter().find(|m| m.name == name).context("Module missing from its own tree")?;
    let left_out = module_programs::left_out_files(&root_info.path)?;
    if !left_out.is_empty() && !no_resources {
        let shown: Vec<_> = left_out.iter().take(5).cloned().collect();
        eprintln!(
            "Warning: {} file(s) outside resources/ are not in the bundle: {}{}. Move files a module reads at run time into resources/.",
            left_out.len(), shown.join(", "), if left_out.len() > 5 { ", ..." } else { "" }
        );
    }
    let bytes = bundle.to_bytes()?;
    let out_path = output.map(PathBuf::from).unwrap_or_else(|| PathBuf::from(format!("{name}.bxb")));
    fs::write(&out_path, &bytes)?;
    println!("Built module {name} ({} module(s), {} bytes) to {}", bundle.modules.len(), bytes.len(), out_path.display());
    Ok(())
}
#[cfg(any(target_family = "wasm", target_os = "espidf"))]
fn build_module(_: &str, _: Option<&str>, _: Option<&str>, _: bool, _: bool) -> Result<()> {
    bail!("--build-module requires a desktop host")
}

fn produce_native_binary(
    chunk: &Chunk,
    source_path: &Path,
    output: Option<&Path>,
    modules: &[modules::ModuleInfo],
    templates: matchbox_vm::templates::Templates,
    keep_documentation: bool,
) -> Result<()> {
    #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
    let (runner_bytes, platform) = {
        let request = RUNNER_REQUEST.get().cloned().unwrap_or_default();
        let runner = runners::resolve(&request, RUNTIME_HOME.get().map(PathBuf::as_path))?;
        (runner.bytes, runner.platform)
    };
    #[cfg(any(target_family = "wasm", target_os = "espidf"))]
    let (runner_bytes, platform): (Vec<u8>, Option<matchbox_vm::platform::Platform>) = (stubs::get_stub("host")?.to_vec(), None);
    let resources = matchbox_vm::resources::collect().map_err(|e| anyhow::anyhow!(e))?;
    let binary_bytes;
    #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
    {
        // Native modules are chosen by the target triple of the platform being built for.
        let target = match platform {
            Some(platform) if Some(platform) != matchbox_vm::platform::Platform::host() => platform.triple(),
            _ => matchbox_vm::bundle::TARGET,
        };
        // Every native binary carries the scheduler's code: persisted tasks can appear after it was built.
        let modules = if modules.is_empty() { Vec::new() } else { module_programs::prepare(modules, target, keep_documentation)? };
        binary_bytes = matchbox_vm::bundle::Application {
            chunk: chunk.clone(), modules, resources, mappings: runtime_mappings(), modules_home: modules_home(),
            scheduler: Some(scheduler_boot_chunk()?),
            templates,
        }
        .append_to(&runner_bytes)?;
    }
    #[cfg(any(target_family = "wasm", target_os = "espidf"))]
    {
        if modules.is_empty() && resources.files.is_empty() && modules_home().is_none() {
            let chunk_bytes = matchbox_vm::types::shared::encode(chunk)?;
            let chunk_len = chunk_bytes.len() as u64;
            let mut bytes = runner_bytes;
            bytes.extend_from_slice(&chunk_bytes);
            bytes.extend_from_slice(&chunk_len.to_le_bytes());
            bytes.extend_from_slice(MAGIC_FOOTER);
            binary_bytes = bytes;
        } else {
            let _ = resources;
            bail!("Native module and resource packaging currently requires a desktop host");
        }
    }
    let out_path = output.map(|p| p.to_path_buf()).unwrap_or_else(|| {
        let suffix = match platform {
            Some(platform) => platform.exe_suffix(),
            None if cfg!(windows) => ".exe",
            None => "",
        };
        source_path.with_extension(suffix.trim_start_matches('.'))
    });
    fs::write(&out_path, binary_bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&out_path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&out_path, perms)?;
    }
    println!("Native binary produced: {}", out_path.display());
    if platform.is_some_and(|p| p.os == matchbox_vm::platform::Os::Macos) {
        sign_macos_binary(&out_path);
    }
    Ok(())
}

/// A macOS binary built by MatchBox has no signature (adding the payload removes the runner's), and macOS on Apple
/// silicon refuses to run an unsigned binary. On a Mac the binary is signed ad hoc here; elsewhere it is left for
/// `codesign` (or a certificate) and the user is told so.
fn sign_macos_binary(path: &Path) {
    if cfg!(target_os = "macos") {
        match Command::new("codesign").args(["--force", "--sign", "-"]).arg(path).output() {
            Ok(output) if output.status.success() => println!("Signed ad hoc: {}", path.display()),
            Ok(output) => eprintln!("Warning: codesign failed: {}", String::from_utf8_lossy(&output.stderr).trim()),
            Err(e) => eprintln!("Warning: cannot run codesign: {e}"),
        }
    } else {
        println!("The macOS binary is not signed: run `codesign --force --sign - {}` on a Mac, or sign it with your certificate.", path.display());
    }
}

/// `matchbox_vm` features for a Native Fusion build: the built-ins this MatchBox was built with, chosen the
/// same way `build.rs` chooses them for the matching runner stub. Without them a fusion program has no
/// `bif-io`, `bif-cli` (`CLIGetArgs`), `bif-crypto` or `bif-http`.
fn fusion_vm_features(target: &str) -> Vec<&'static str> {
    let list = |features: &'static str| features.split(',').filter(|f| !f.is_empty()).collect::<Vec<_>>();
    match target {
        // The ESP32 build has its own dependency set and takes none of the desktop built-ins.
        "esp32" => Vec::new(),
        "js" => {
            let mut features = vec!["js"];
            features.extend(list(env!("MATCHBOX_FUSION_WASM_FEATURES")));
            features
        }
        "wasm" | "wasi" => list(env!("MATCHBOX_FUSION_WASM_FEATURES")),
        _ => list(env!("MATCHBOX_FUSION_NATIVE_FEATURES")),
    }
}

fn fusion_cargo_path(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/");
    if let Some(unc) = path.strip_prefix("//?/UNC/") {
        format!("//{unc}")
    } else {
        path.strip_prefix("//?/").unwrap_or(&path).to_string()
    }
}

/// The build folder that Native Fusion builds share, from `MATCHBOX_FUSION_TARGET_DIR` made
/// absolute against the current directory; `None` when it is unset or empty, and then each build
/// uses a folder of its own that is removed afterwards. In a shared folder only the first build
/// compiles the dependencies, so repeated builds (the test suite, a build script) are much faster.
fn fusion_shared_target_dir() -> Result<Option<PathBuf>> {
    match std_env::var_os("MATCHBOX_FUSION_TARGET_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => std::path::absolute(&dir).map(Some).with_context(|| {
            format!(
                "Invalid MATCHBOX_FUSION_TARGET_DIR {}",
                dir.to_string_lossy()
            )
        }),
        None => Ok(None),
    }
}

/// Takes the lock of the shared Native Fusion build folder `dir`, creating it when missing. Every
/// fusion build is the `fusion_build` package, so two builds in one folder would overwrite each
/// other's artifact: a build holds the lock from `cargo build` until its artifact is copied out.
/// The lock is released when the returned file is dropped.
fn lock_fusion_target_dir(dir: &Path) -> Result<fs::File> {
    fs::create_dir_all(dir)
        .with_context(|| format!("Failed to create the fusion build folder {}", dir.display()))?;
    let lock_path = dir.join(".matchbox-fusion.lock");
    let lock = fs::File::create(&lock_path)
        .with_context(|| format!("Failed to open {}", lock_path.display()))?;
    lock.lock()
        .with_context(|| format!("Failed to lock {}", lock_path.display()))?;
    Ok(lock)
}

/// Builds a Native Fusion program: a Cargo project made of the entry folder's `native/` Rust code and the compiled
/// script. For `--target native` the script travels as the same packed `Application` a plain native binary carries
/// (`templates` are its packed templates, served by `matchbox_vm::templates::include_bif`).
fn produce_fusion_artifact(
    chunk: &Chunk,
    source_path: &Path,
    native_dir: &Path,
    target: &str,
    ast: &[ast::Statement],
    output: Option<&Path>,
    modules: &[modules::ModuleInfo],
    embedded_manifest: Option<&embedded::EmbeddedBuildManifest>,
    is_flash: bool,
    chip: Option<&str>,
    esp32_web: bool,
    templates: matchbox_vm::templates::Templates,
    keep_documentation: bool,
) -> Result<()> {
    println!(
        "Native Fusion detected! Target: {}. Building hybrid artifact...",
        target
    );

    let is_esp32 = target == "esp32";
    let chip = chip.unwrap_or("esp32");
    let esp_target = match chip {
        "esp32c3" | "esp32c6" | "esp32h2" => "riscv32imc-esp-espidf",
        "esp32s2" => "xtensa-esp32s2-espidf",
        "esp32s3" => "xtensa-esp32s3-espidf",
        _ => "xtensa-esp32-espidf",
    };

    let script_stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("fusion");
    let build_dir = std_env::temp_dir()
        .join("matchbox-fusion")
        .join(script_stem)
        .join(format!(
            "{}-{}",
            std::process::id(),
            FUSION_BUILD_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
    let mut embedded_route_table_path: Option<PathBuf> = None;
    if build_dir.exists() {
        fs::remove_dir_all(&build_dir)
            .with_context(|| format!("Failed to clear fusion build dir {}", build_dir.display()))?;
    }
    fs::create_dir_all(&build_dir.join("src"))
        .with_context(|| format!("Failed to create fusion build dir {}", build_dir.display()))?;
    if let Some(manifest) = embedded_manifest {
        let manifest_path = embedded::write_embedded_manifest(&build_dir, manifest)?;
        let route_table_path = embedded::write_embedded_route_table(&build_dir, manifest)?;
        embedded_route_table_path = Some(route_table_path.clone());
        println!(
            "Embedded route manifest produced: {}",
            manifest_path.display()
        );
        println!(
            "Embedded route table produced: {}",
            route_table_path.display()
        );
    }

    let is_wasm = target == "wasm" || target == "js";
    let is_wasi = target == "wasi";

    // 1. Generate Cargo.toml. The SDK crates come from the binary itself, not from the source tree this
    // MatchBox was built in, so a prebuilt (mvm-installed) MatchBox can build Native Fusion programs.
    // A native module may already name `matchbox_vm` by path (a source checkout). Cargo cannot link two
    // sources of the same crate, so the runner then uses the module's copy; otherwise it uses the SDK
    // embedded in this binary, and a `[patch]` keeps modules that name a published version on it.
    let sdk_dir = build_dir.join("sdk");
    let module_vm = fusion_module_vm_path(&modules)?;
    let vm_path = match &module_vm {
        Some(path) => fusion_cargo_path(path),
        None => {
            fusion_sdk::write_to(&sdk_dir)?;
            fusion_cargo_path(&sdk_dir.join("crates").join("matchbox-vm"))
        }
    };

    let mut extra_dep_lines = String::new();
    for module in modules.iter().filter(|m| m.has_native) {
        let dep_path = module.path.join("matchbox");
        let dep_str = fusion_cargo_path(&dep_path);
        let cargo_toml_path = dep_path.join("Cargo.toml");
        let crate_name = read_crate_name(&cargo_toml_path)?;
        let rust_name = crate_name.replace('-', "_");
        extra_dep_lines.push_str(&format!(
            "{} = {{ package = \"{}\", path = \"{}\" }}\n",
            rust_name, crate_name, dep_str,
        ));
    }

    let vm_features = fusion_vm_features(target)
        .iter()
        .map(|feature| format!("\"{feature}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let vm_dependency = format!(
        "matchbox_vm = {{ path = \"{}\", features = [{}] }}",
        vm_path, vm_features
    );

    let native_dep_lines = read_native_dependencies(
        native_dir,
        &["matchbox_vm", "postcard", "bincode", "anyhow", "fusion_build"],
    )?;

    let wasm_extra_dependencies = if is_wasm {
        r#"
wasm-bindgen = "0.2"
wasm-bindgen-futures = "0.4"
console_error_panic_hook = "0.1"
js-sys = "0.3"
web-sys = { version = "0.3", features = ["Window"] }
"#
    } else {
        ""
    };

    let mut cargo_toml = format!(
        r#"[package]
name = "fusion_build"
version = "0.1.0"
edition = "2021"

[workspace]

[dependencies]
{vm_dependency}
postcard = {{ version = "1.0", features = ["alloc", "use-std"] }}
bincode = "1.3.3"
anyhow = "1.0"
{wasm_extra_dependencies}
{extra_dep_lines}
{native_dep_lines}
"#
    );

    if module_vm.is_none() && modules.iter().any(|m| m.has_native) {
        let sdk_crates = sdk_dir.join("crates");
        cargo_toml.push_str("\n[patch.crates-io]\n");
        for (package, dir) in [
            ("matchbox_vm", "matchbox-vm"),
            ("matchbox-macros", "matchbox-macros"),
            ("matchbox-parser", "matchbox-parser"),
            ("matchbox-plugin-sdk", "matchbox-plugin-sdk"),
        ] {
            cargo_toml.push_str(&format!(
                "{package} = {{ path = \"{}\" }}\n",
                fusion_cargo_path(&sdk_crates.join(dir))
            ));
        }
    }

    if is_esp32 {
        cargo_toml.push_str("esp-idf-svc = { version = \"0.52\", features = [\"binstart\", \"critical-section\", \"embassy-time-driver\"] }\n");
        cargo_toml.push_str("esp-idf-sys = \"0.37\"\n");
        cargo_toml.push_str("embedded-svc = \"0.29\"\n");
        cargo_toml
            .push_str("embassy-time = { version = \"0.5\", features = [\"generic-queue-8\"] }\n");
        cargo_toml.push_str("log = \"0.4\"\n");
        cargo_toml.push_str("serde_json = \"1.0\"\n");
        cargo_toml.push_str("url = \"2.5\"\n");
        cargo_toml.push_str("\n[features]\ndefault = []\nembedded-web = []\n");
        cargo_toml.push_str(
            "\n[build-dependencies]\nembuild = { version = \"0.33\", features = [\"espidf\"] }\n",
        );

        // Copy partitions and toolchain
        let runner_root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/matchbox-esp32-runner");
        fs::copy(
            runner_root.join("partitions.csv"),
            build_dir.join("partitions.csv"),
        )?;
        fs::copy(
            runner_root.join("rust-toolchain.toml"),
            build_dir.join("rust-toolchain.toml"),
        )?;

        // Create .cargo/config.toml
        fs::create_dir_all(build_dir.join(".cargo"))?;
        fs::write(
            build_dir.join(".cargo/config.toml"),
            format!(
                r#"[build]
target = "{esp_target}"

[target.{esp_target}]
linker = "ldproxy"

[unstable]
build-std = ["std", "panic_abort"]
"#
            ),
        )?;

        // Create build.rs
        fs::write(
            build_dir.join("build.rs"),
            r#"use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let dest_path = out_dir.join("bytecode.bxb");

    if let Ok(bytecode_path) = env::var("BOXLANG_BYTECODE_PATH") {
        fs::copy(bytecode_path, &dest_path).expect("Failed to copy bytecode");
    } else {
        fs::write(&dest_path, b"").expect("Failed to write dummy bytecode");
    }
    embuild::espidf::sysenv::output();
}
"#,
        )?;

        let mut sdkconfig_defaults = String::new();
        for module in modules.iter().filter(|m| m.has_native) {
            let sdkconfig_path = module.path.join("matchbox").join("sdkconfig.defaults");
            if sdkconfig_path.exists() {
                let contents = fs::read_to_string(&sdkconfig_path)?;
                if !sdkconfig_defaults.is_empty() && !sdkconfig_defaults.ends_with('\n') {
                    sdkconfig_defaults.push('\n');
                }
                sdkconfig_defaults.push_str(&contents);
                if !sdkconfig_defaults.ends_with('\n') {
                    sdkconfig_defaults.push('\n');
                }
            }
        }
        if !sdkconfig_defaults.is_empty() {
            fs::write(build_dir.join("sdkconfig.defaults"), sdkconfig_defaults)?;
        }
    }

    cargo_toml.push_str(
        r#"
[profile.release]
opt-level = "z"
lto = true
codegen-units = 1
panic = "abort"
debug = "line-tables-only"
strip = false
"#,
    );

    if is_wasm {
        cargo_toml.push_str("\n[lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n");
    }

    fs::write(build_dir.join("Cargo.toml"), cargo_toml)?;
    fs::write(build_dir.join("Cargo.lock"), fusion_sdk::CARGO_LOCK)?;

    // 2. Prepare user modules
    let mut mod_decls = String::new();
    let mut registration_calls = String::new();

    if native_dir.exists() && native_dir.is_dir() {
        for entry in fs::read_dir(native_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("rs") {
                let mod_name = path.file_stem().unwrap().to_str().unwrap();
                fs::copy(
                    &path,
                    build_dir.join("src").join(format!("{}.rs", mod_name)),
                )?;
                mod_decls.push_str(&format!("mod {};\n", mod_name));

                let content = fs::read_to_string(&path)?;
                if content.contains("pub fn register_bifs") {
                    registration_calls.push_str(&format!(
                        "    for (name, val) in {}::register_bifs() {{ bifs.insert(name, val); }}\n",
                        mod_name
                    ));
                }
                if content.contains("pub fn register_classes") {
                    registration_calls.push_str(&format!(
                        "    for (name, val) in {}::register_classes() {{ classes.insert(name, val); }}\n",
                        mod_name
                    ));
                }
            }
        }
    }

    for module in modules.iter().filter(|m| m.has_native) {
        let matchbox_dir = module.path.join("matchbox");
        let cargo_toml_path = matchbox_dir.join("Cargo.toml");
        let crate_name = read_crate_name(&cargo_toml_path)?;
        let rust_name = crate_name.replace('-', "_");

        let src_dir = matchbox_dir.join("src");
        let (mut has_bifs, mut has_classes) = (false, false);
        if src_dir.is_dir() {
            for entry in fs::read_dir(&src_dir)?.flatten() {
                let p = entry.path();
                if p.extension().and_then(|s| s.to_str()) == Some("rs") {
                    let content = fs::read_to_string(&p).unwrap_or_default();
                    if content.contains("pub fn register_bifs") {
                        has_bifs = true;
                    }
                    if content.contains("pub fn register_classes") {
                        has_classes = true;
                    }
                }
            }
        }
        if has_bifs {
            registration_calls.push_str(&format!(
                "    for (name, val) in {}::register_bifs() {{ bifs.insert(name, val); }}\n",
                rust_name
            ));
        }
        if has_classes {
            registration_calls.push_str(&format!(
                "    for (name, val) in {}::register_classes() {{ classes.insert(name, val); }}\n",
                rust_name
            ));
        }
    }

    // 3. Generate main.rs / lib.rs
    let bytecode = matchbox_vm::types::shared::encode(chunk)?;
    let mut code = String::new();

    if !is_esp32 && target != "js" {
        code.push_str(
            r#"#![allow(unused_imports)]

use matchbox_vm::{vm::VM, types::{BxValue, BxNativeFunction}, Chunk};
use std::collections::HashMap;
"#,
        );
    }

    code.push_str(&mod_decls);
    code.push_str("\n");

    if is_esp32 {
        code.push_str(&render_esp32_fusion_runner_source(&registration_calls));
    } else if target == "js" {
        code.push_str(&browser::runtime::render_fusion_web_host_source(
            &registration_calls,
            &bytecode,
        ));
    } else if target == "native" {
        // A native fusion program is packed like any native binary (modules, resources, mappings, the
        // scheduler's code and the templates), and `include` serves the packed templates.
        #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
        {
            let prepared = if modules.is_empty() { Vec::new() } else { module_programs::prepare(modules, matchbox_vm::bundle::TARGET, keep_documentation)? };
            let application = matchbox_vm::bundle::Application {
                chunk: chunk.clone(), modules: prepared,
                resources: matchbox_vm::resources::collect().map_err(|e| anyhow::anyhow!(e))?,
                mappings: runtime_mappings(),
                modules_home: None,
                scheduler: Some(scheduler_boot_chunk()?),
                templates,
            };
            let bytes = application.append_to(&[])?;
            code.push_str(&format!(r#"
fn run_interpreted() -> anyhow::Result<()> {{
    let mut bifs = HashMap::new();
    let mut classes = HashMap::new();
    bifs.insert("__bxinclude".to_string(), matchbox_vm::templates::include_bif as BxNativeFunction);
{registration_calls}
    let bytes = vec!{bytes:?};
    let application = matchbox_vm::bundle::Application::from_executable(&bytes)?;
    let mut vm = VM::new_with_bifs(bifs, classes);
    vm.set_cli_args(std::env::args().collect());
    application.run(&mut vm, &matchbox_vm::bundle::cache_root())?;
    Ok(())
}}
"#));
        }
    } else {
        code.push_str(&format!(
            r#"
fn run_interpreted() -> anyhow::Result<()> {{
    let mut bifs = HashMap::new();
    let mut classes = HashMap::new();
{}
    let bytecode: Vec<u8> = vec!{:?};
    let mut chunk: Chunk = matchbox_vm::types::shared::decode(&bytecode)?;
    chunk.reconstruct_functions();
    let mut vm = VM::new_with_bifs(bifs, classes);
    vm.set_exit_when_main_ends(true);
    #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
    vm.set_cli_args(std::env::args().collect());
    vm.interpret(chunk)?;
    Ok(())
}}
"#,
            registration_calls, bytecode
        ));
    }

    if is_wasm && target != "js" {
        code.push_str(r#"
use wasm_bindgen::prelude::*;
#[wasm_bindgen]
pub fn run() { run_interpreted().unwrap(); }
#[wasm_bindgen]
pub struct BoxLangVM { vm: VM }
#[wasm_bindgen]
impl BoxLangVM {
    #[wasm_bindgen(constructor)]
    pub fn new() -> BoxLangVM { BoxLangVM { vm: VM::new_with_bifs(HashMap::new(), HashMap::new()) } }
    pub fn load_bytecode(&mut self, bytes: &[u8]) -> Result<(), String> {
        let mut chunk: Chunk = matchbox_vm::types::shared::decode(bytes).map_err(|e| e.to_string())?;
        chunk.reconstruct_functions();
        self.vm.interpret(chunk).map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn vm_ptr(&self) -> usize { &self.vm as *const VM as usize }
    pub fn call(&mut self, name: &str, args: js_sys::Array) -> Result<JsValue, String> {
        let mut bx_args = Vec::new();
        for i in 0..args.length() { bx_args.push(self.vm.js_to_bx(args.get(i))); }
        match self.vm.call_function(name, bx_args) {
            Ok(val) => Ok(self.vm.bx_to_js(&val)),
            Err(e) => Err(e.to_string()),
        }
    }
}
"#);
        fs::write(build_dir.join("src").join("lib.rs"), code)?;
    } else if target == "js" {
        fs::write(build_dir.join("src").join("lib.rs"), code)?;
    } else if !is_esp32 {
        code.push_str("fn main() -> anyhow::Result<()> { run_interpreted() }\n");
        fs::write(build_dir.join("src").join("main.rs"), code)?;
    } else {
        fs::write(build_dir.join("src").join("main.rs"), code)?;
    }

    // 4. Build
    // ESP32 builds with its own toolchain and never shares a folder.
    let shared_target_dir = if is_esp32 {
        None
    } else {
        fusion_shared_target_dir()?
    };
    let _shared_target_lock = shared_target_dir
        .as_deref()
        .map(lock_fusion_target_dir)
        .transpose()?;
    let target_dir = shared_target_dir
        .clone()
        .unwrap_or_else(|| build_dir.join("target"));
    let mut cmd = if is_esp32 {
        let mut c = std::process::Command::new("rustup");
        c.arg("run")
            .arg("esp")
            .arg("cargo")
            .arg("build")
            .arg("--release");
        c.env("BOXLANG_BYTECODE_PATH", build_dir.join("bytecode.bxb")); // Dummy or real
        c.env_remove("RUSTC")
            .env_remove("CARGO")
            .env_remove("MAKEFLAGS")
            .env_remove("CARGO_MAKEFLAGS")
            .env_remove("CARGO_TARGET_DIR");
        c
    } else {
        let cargo_bin = std_env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let mut c = std::process::Command::new(cargo_bin);
        c.arg("build").arg("--release");
        c.env_remove("RUSTC")
            .env_remove("CARGO")
            .env_remove("MAKEFLAGS")
            .env_remove("CARGO_MAKEFLAGS")
            .env_remove("CARGO_TARGET_DIR");
        if let Some(dir) = &shared_target_dir {
            c.env("CARGO_TARGET_DIR", dir);
        }
        if build_dir.join("Cargo.lock").exists() {
            c.arg("--offline");
        }
        c
    };

    cmd.current_dir(&build_dir);
    if is_wasm {
        cmd.arg("--target").arg("wasm32-unknown-unknown");
    } else if is_wasi {
        cmd.arg("--target").arg("wasm32-wasip1");
    } else if is_esp32 {
        let bytecode_path = build_dir.join("bytecode.bxb");
        fs::write(&bytecode_path, bytecode)?;
        cmd.env("BOXLANG_BYTECODE_PATH", bytecode_path.to_str().unwrap());
        if let Some(route_table_path) = embedded_route_table_path.as_ref() {
            cmd.env(
                "MATCHBOX_EMBEDDED_ROUTE_TABLE",
                route_table_path.to_str().unwrap(),
            );
        }
        let sdkconfig_defaults_path = build_dir.join("sdkconfig.defaults");
        if sdkconfig_defaults_path.exists() {
            cmd.env(
                "ESP_IDF_SDKCONFIG_DEFAULTS",
                sdkconfig_defaults_path.to_str().unwrap(),
            );
        }
        if esp32_web {
            cmd.arg("--features").arg("embedded-web");
        }
    }

    let status = cmd
        .status()
        .with_context(|| format!("Failed to start cargo build in {}", build_dir.display()))?;
    if !status.success() {
        bail!("Failed to compile native fusion binary");
    }

    // 5. Handle Artifact
    if is_esp32 {
        let artifact = build_dir
            .join("target")
            .join(esp_target)
            .join("release")
            .join("fusion_build");
        let out_path = output
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| source_path.with_extension("elf"));
        fs::copy(&artifact, &out_path).with_context(|| {
            format!(
                "Failed to copy native fusion artifact {} to {}",
                artifact.display(),
                out_path.display()
            )
        })?;
        println!("ESP32 Fusion binary produced: {}", out_path.display());
        if is_flash {
            let mut flash_cmd = std::process::Command::new("espflash");
            flash_cmd
                .arg("flash")
                .arg("--chip")
                .arg(chip)
                .arg(&out_path);
            flash_cmd.status()?;
        }
    } else if target == "native" {
        let exe_name = if cfg!(windows) {
            "fusion_build.exe"
        } else {
            "fusion_build"
        };
        let artifact = target_dir.join("release").join(exe_name);
        let out_path = output.map(|p| p.to_path_buf()).unwrap_or_else(|| {
            if cfg!(windows) {
                source_path.with_extension("exe")
            } else {
                source_path.with_extension("")
            }
        });
        fs::copy(&artifact, &out_path).with_context(|| {
            format!(
                "Failed to copy native fusion artifact {} to {}",
                artifact.display(),
                out_path.display()
            )
        })?;
        println!("Native Fusion binary produced: {}", out_path.display());
    } else if target == "wasi" || target == "wasm" {
        let t_folder = if target == "wasi" {
            "wasm32-wasip1"
        } else {
            "wasm32-unknown-unknown"
        };
        let artifact = target_dir
            .join(t_folder)
            .join("release")
            .join("fusion_build.wasm");
        let out_path = output
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| source_path.with_extension("wasm"));
        fs::copy(&artifact, &out_path).with_context(|| {
            format!(
                "Failed to copy fusion wasm artifact {} to {}",
                artifact.display(),
                out_path.display()
            )
        })?;
        println!(
            "{} Fusion binary produced: {}",
            target.to_uppercase(),
            out_path.display()
        );
    } else if target == "js" {
        let artifact = target_dir
            .join("wasm32-unknown-unknown")
            .join("release")
            .join("fusion_build.wasm");
        browser::packaging::produce_fusion_js_bundle(&artifact, source_path, ast, output)?;
    }
    let _ = fs::remove_dir_all(&build_dir);
    Ok(())
}

/// The `[dependencies]` of `native/Cargo.toml` as lines for the generated fusion manifest.
/// Relative `path` dependencies are resolved against the `native/` directory.
fn read_native_dependencies(native_dir: &Path, reserved: &[&str]) -> Result<String> {
    let manifest = native_dir.join("Cargo.toml");
    if !manifest.is_file() {
        return Ok(String::new());
    }
    let table: toml::Table = fs::read_to_string(&manifest)?
        .parse()
        .map_err(|e| anyhow::anyhow!("Invalid {}: {}", manifest.display(), e))?;
    let Some(dependencies) = table.get("dependencies").and_then(|d| d.as_table()) else {
        return Ok(String::new());
    };
    let mut lines = String::new();
    for (name, spec) in dependencies {
        if reserved.contains(&name.as_str()) {
            bail!(
                "{} declares `{}`, which the fusion build already provides",
                manifest.display(),
                name
            );
        }
        let mut spec = spec.clone();
        if let Some(path) = spec.get("path").and_then(|p| p.as_str()).map(PathBuf::from) {
            if path.is_relative() {
                let absolute = fusion_cargo_path(&native_dir.join(path));
                spec.as_table_mut().unwrap().insert("path".into(), toml::Value::String(absolute));
            }
        }
        lines.push_str(&format!("{} = {}\n", toml::Value::String(name.clone()), inline_toml(&spec)));
    }
    Ok(lines)
}

/// Render a TOML value on one line (dependency specs are strings or small tables).
fn inline_toml(value: &toml::Value) -> String {
    match value {
        toml::Value::Table(table) => {
            let fields: Vec<String> = table
                .iter()
                .map(|(key, value)| format!("{} = {}", toml::Value::String(key.clone()), inline_toml(value)))
                .collect();
            format!("{{ {} }}", fields.join(", "))
        }
        toml::Value::Array(items) => {
            format!("[{}]", items.iter().map(inline_toml).collect::<Vec<_>>().join(", "))
        }
        other => other.to_string(),
    }
}

/// Extract the `[package] name` value from a `Cargo.toml` file.
/// The `matchbox_vm` source the native source modules of a Fusion build already depend on by path.
/// `Ok(None)` when no module names it by path. Two modules naming different checkouts is an error: one
/// project cannot link two copies of the VM.
fn fusion_module_vm_path(modules: &[modules::ModuleInfo]) -> Result<Option<PathBuf>> {
    let mut found: Option<PathBuf> = None;
    for module in modules.iter().filter(|m| m.has_native) {
        let cargo_toml = module.path.join("matchbox").join("Cargo.toml");
        let Some(path) = module_vm_path(&cargo_toml)? else { continue };
        match &found {
            Some(existing) if existing != &path => bail!(
                "Native modules depend on different copies of matchbox_vm: {} and {}",
                existing.display(),
                path.display()
            ),
            _ => found = Some(path),
        }
    }
    Ok(found)
}

/// The directory a native module's Cargo.toml gives for `matchbox_vm` as a `path` dependency, made
/// absolute and canonical; `None` when the crate is not a path dependency (or has no manifest).
fn module_vm_path(cargo_toml_path: &Path) -> Result<Option<PathBuf>> {
    let Ok(text) = fs::read_to_string(cargo_toml_path) else { return Ok(None) };
    let manifest: toml::Value = text
        .parse()
        .with_context(|| format!("Invalid {}", cargo_toml_path.display()))?;
    let dependency = manifest
        .get("dependencies")
        .and_then(|d| d.get("matchbox_vm").or_else(|| d.get("matchbox-vm")));
    let Some(path) = dependency.and_then(|d| d.get("path")).and_then(|p| p.as_str()) else {
        return Ok(None);
    };
    let base = cargo_toml_path.parent().unwrap_or(Path::new("."));
    let joined = base.join(path);
    Ok(Some(fs::canonicalize(&joined).unwrap_or(joined)))
}

/// Reads the package name from a Cargo.toml.
fn read_crate_name(cargo_toml_path: &Path) -> Result<String> {
    let text = fs::read_to_string(cargo_toml_path)?;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("name") {
            if let Some(eq) = line.find('=') {
                let value = line[eq + 1..]
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'');
                if !value.is_empty() {
                    return Ok(value.to_string());
                }
            }
        }
    }
    bail!("Could not find `name` in {}", cargo_toml_path.display())
}

fn produce_wasi_binary(chunk: &Chunk, source_path: &Path, output: Option<&Path>, templates: matchbox_vm::templates::Templates) -> Result<()> {
    let mut wasm_bytes = stubs::get_stub("wasi")?.to_vec();

    // The program is the same envelope a native binary carries (here without modules and resources): the runner
    // installs its mappings and packed templates, and `include` serves them through the one resolver.
    #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
    let mappings = runtime_mappings();
    #[cfg(any(target_family = "wasm", target_os = "espidf"))]
    let mappings = Vec::new();
    let application = matchbox_vm::bundle::Application {
        chunk: chunk.clone(), modules: Vec::new(), resources: Default::default(), mappings,
        modules_home: None, scheduler: None, templates,
    };
    let chunk_bytes = matchbox_vm::types::shared::encode(&application)?;

    // The runner stub contains a 1 MB sentinel region whose layout is:
    //   [0..8]  = magic "BXLG\x00\x00\x00\x01"
    //   [8..12] = bytecode length (u32 LE)
    //   [12..]  = bytecode data
    // We locate it by magic and patch in-place — no cargo invocation needed.
    const SENTINEL: [u8; 8] = [b'B', b'X', b'L', b'G', 0, 0, 0, 1];
    const EMBED_CAPACITY: usize = 1024 * 1024;
    const EMBED_DATA_CAPACITY: usize = EMBED_CAPACITY - 12;

    let sentinel_pos = wasm_bytes
        .windows(SENTINEL.len())
        .position(|w| w == SENTINEL)
        .context(
            "WASI stub is missing the BOXLANG_EMBED sentinel. \
                  Rebuild the runner stub: \
                  cargo build --release --target wasm32-wasip1 -p matchbox_runner",
        )?;

    if chunk_bytes.len() > EMBED_DATA_CAPACITY {
        bail!(
            "The program ({} bytes: bytecode and packed templates) exceeds the WASI embed capacity ({} bytes). \
             Increase EMBED_CAPACITY in crates/matchbox-runner/src/main.rs and rebuild the stub.",
            chunk_bytes.len(),
            EMBED_DATA_CAPACITY
        );
    }

    let len_offset = sentinel_pos + 8;
    let data_offset = sentinel_pos + 12;

    let len_bytes = (chunk_bytes.len() as u32).to_le_bytes();
    wasm_bytes[len_offset..len_offset + 4].copy_from_slice(&len_bytes);
    wasm_bytes[data_offset..data_offset + chunk_bytes.len()].copy_from_slice(&chunk_bytes);

    let out_path = output
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| source_path.with_extension("wasm"));
    fs::write(&out_path, wasm_bytes)?;

    println!("WASI container binary produced: {}", out_path.display());
    Ok(())
}

#[cfg(feature = "server")]
#[derive(serde::Serialize)]
struct WasiHttpPayload {
    config: matchbox_server::webroot_core::WebrootConfig,
    assets: matchbox_server::webroot_core::EmbeddedAssetPackage,
}

#[cfg(feature = "server")]
pub fn produce_wasi_http_webroot_artifact(webroot: &Path, output: &Path) -> Result<()> {
    let package = matchbox_server::prepare_wasi_http_webroot(webroot, None)?;
    for warning in &package.warnings {
        eprintln!("warning: {warning}");
    }

    let payload = WasiHttpPayload {
        config: package.config,
        assets: package.assets,
    };
    let payload_bytes = bincode::serialize(&payload)?;
    if payload_bytes.len() > WASI_HTTP_EMBED_DATA_CAPACITY {
        bail!(
            "WASI HTTP webroot payload ({} bytes) exceeds the embed capacity ({} bytes).",
            payload_bytes.len(),
            WASI_HTTP_EMBED_DATA_CAPACITY
        );
    }

    let mut wasm_bytes = read_or_build_wasi_http_runner()?;
    patch_wasi_http_runner_payload(&mut wasm_bytes, &payload_bytes)?;
    fs::write(output, wasm_bytes)?;
    println!("WASI HTTP component produced: {}", output.display());
    Ok(())
}

#[cfg(not(feature = "server"))]
pub fn produce_wasi_http_webroot_artifact(_webroot: &Path, _output: &Path) -> Result<()> {
    bail!("WASI HTTP target requires the server feature.");
}

/// The folder Cargo builds `workspace_root` into: `configured` (the `CARGO_TARGET_DIR` value)
/// when it is set, resolved against `workspace_root` as Cargo does when run there, else
/// `workspace_root/target`.
fn cargo_target_dir(workspace_root: &Path, configured: Option<std::ffi::OsString>) -> PathBuf {
    match configured.filter(|dir| !dir.is_empty()) {
        Some(dir) => workspace_root.join(dir),
        None => workspace_root.join("target"),
    }
}

fn read_or_build_wasi_http_runner() -> Result<Vec<u8>> {
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // The cargo build below inherits CARGO_TARGET_DIR, so read the runner from the same place.
    let runner_path = cargo_target_dir(&workspace_root, std_env::var_os("CARGO_TARGET_DIR"))
        .join("wasm32-wasip2")
        .join("release")
        .join("matchbox_wasi_http_runner.wasm");

    if !runner_path.exists() {
        let status = Command::new("cargo")
            .current_dir(&workspace_root)
            .args([
                "build",
                "--release",
                "--target",
                "wasm32-wasip2",
                "-p",
                "matchbox_wasi_http_runner",
            ])
            .status()
            .context("failed to invoke cargo to build the WASI HTTP runner")?;
        if !status.success() {
            bail!(
                "failed to build WASI HTTP runner. Install the target with `rustup target add wasm32-wasip2` and retry."
            );
        }
    }

    fs::read(&runner_path).with_context(|| {
        format!(
            "failed to read WASI HTTP runner at {}",
            runner_path.display()
        )
    })
}

fn patch_wasi_http_runner_payload(wasm_bytes: &mut [u8], payload_bytes: &[u8]) -> Result<()> {
    let sentinel_pos = wasm_bytes
        .windows(WASI_HTTP_EMBED_MAGIC.len())
        .enumerate()
        .filter(|(_, window)| *window == WASI_HTTP_EMBED_MAGIC)
        .find_map(|(pos, _)| {
            let data_offset = pos + 12;
            wasm_bytes
                .get(data_offset)
                .copied()
                .filter(|byte| *byte == 0xA5)
                .map(|_| pos)
        })
        .context("WASI HTTP runner is missing the embedded webroot sentinel")?;
    let len_offset = sentinel_pos + 8;
    let data_offset = sentinel_pos + 12;
    let end = data_offset + payload_bytes.len();
    if end > wasm_bytes.len() {
        bail!("WASI HTTP runner embedded payload region is too small");
    }

    wasm_bytes[len_offset..len_offset + 4]
        .copy_from_slice(&(payload_bytes.len() as u32).to_le_bytes());
    wasm_bytes[data_offset..end].copy_from_slice(payload_bytes);
    Ok(())
}

fn produce_esp32_binary(
    chunk: &Chunk,
    source_path: &Path,
    output: Option<&Path>,
    is_flash: bool,
    chip: Option<&str>,
    is_fast_deploy: bool,
    is_full_flash: bool,
    esp32_web: bool,
    embedded_manifest: Option<&embedded::EmbeddedBuildManifest>,
    esp32_config: Option<&Esp32BoxConfig>,
) -> Result<()> {
    fn write_embedded_esp32_partitions_csv() -> Result<PathBuf> {
        let path = std_env::temp_dir().join("matchbox_esp32_partitions.csv");
        fs::write(&path, ESP32_PARTITIONS_CSV)?;
        Ok(path)
    }

    fn write_storage_payload(chip: &str, payload: &[u8], description: &str) -> Result<()> {
        let mut data = (payload.len() as u32).to_le_bytes().to_vec();
        data.extend_from_slice(payload);
        let sector_size = 4096;
        let padded_len = (data.len() + sector_size - 1) / sector_size * sector_size;
        data.resize(padded_len, 0xFF);

        let temp_bin = std_env::temp_dir().join(format!("matchbox_{}.bin", description));
        fs::write(&temp_bin, &data)?;

        let mut flash_cmd = std::process::Command::new("espflash");
        flash_cmd
            .arg("write-bin")
            .arg("--chip")
            .arg(chip)
            .arg("--after")
            .arg("no-reset")
            .arg(ESP32_STORAGE_OFFSET)
            .arg(&temp_bin);

        let status = flash_cmd.status()?;
        if !status.success() {
            bail!("Failed to write {} to ESP32 storage partition", description);
        }

        let mut reset_cmd = std::process::Command::new("espflash");
        reset_cmd.arg("reset").arg("--chip").arg(chip);
        let _ = reset_cmd.status();

        Ok(())
    }

    let chip = chip.unwrap_or("esp32");
    let bytecode_bytes = matchbox_vm::types::shared::encode(chunk)?;

    // ESP32 targets:
    let target = match chip {
        "esp32c3" | "esp32c6" | "esp32h2" => "riscv32imc-esp-espidf",
        "esp32s2" => "xtensa-esp32s2-espidf",
        "esp32s3" => "xtensa-esp32s3-espidf",
        _ => "xtensa-esp32-espidf",
    };

    let temp_dir = std_env::temp_dir().join("matchbox_esp32_build");
    if temp_dir.exists() {
        fs::remove_dir_all(&temp_dir)?;
    }
    fs::create_dir_all(&temp_dir)?;

    let embedded_route_table_path = if esp32_web {
        embedded_manifest
            .map(|manifest| embedded::write_embedded_route_table(&temp_dir, manifest))
            .transpose()?
    } else {
        None
    };

    if is_fast_deploy && !esp32_web {
        println!(
            "FAST DEPLOY: Sending {} bytes of bytecode to ESP32 'storage' partition...",
            bytecode_bytes.len()
        );
        write_storage_payload(chip, &bytecode_bytes, "fast_deploy")?;
        println!("Fast deploy successful!");
        return Ok(());
    }

    if is_fast_deploy && esp32_web {
        if let Some(route_table_path) = embedded_route_table_path.as_ref() {
            let route_bytes = fs::read(route_table_path)?;
            println!(
                "FAST DEPLOY: Sending {} bytes of embedded app artifact to ESP32 'storage' partition...",
                route_bytes.len()
            );
            write_storage_payload(chip, &route_bytes, "embedded_route_table")?;
            println!("Fast deploy successful!");
            return Ok(());
        }
        bail!("Embedded web fast deploy requires an app/ directory or Application.bx");
    }

    // Attempt to use a pre-built stub if available
    if !esp32_web {
        if let Ok(stub_bytes) = stubs::get_stub(target) {
            println!("Using pre-built ESP32 stub for target '{}'...", target);
            let out_path = output
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| source_path.with_extension("elf"));

            // The ELF stub expects bytecode to be appended with a footer, or embedded via a specific mechanism.
            // For now, we use the same "append to end" logic used for native binaries,
            // but the matchbox-esp32-runner needs to know how to find it if load_from_flash fails.
            let mut binary_bytes = stub_bytes.to_vec();
            let chunk_bytes = matchbox_vm::types::shared::encode(chunk)?;
            let chunk_len = chunk_bytes.len() as u64;
            binary_bytes.extend_from_slice(&chunk_bytes);
            binary_bytes.extend_from_slice(&chunk_len.to_le_bytes());
            binary_bytes.extend_from_slice(MAGIC_FOOTER);

            fs::write(&out_path, binary_bytes)?;

            if is_flash {
                println!("Flashing stub and then bytecode...");
                let partition_csv = write_embedded_esp32_partitions_csv()?;

                // 1. Flash the stub firmware with the partition table
                let mut flash_cmd = std::process::Command::new("espflash");
                flash_cmd
                    .arg("flash")
                    .arg("--chip")
                    .arg(chip)
                    .arg("--partition-table")
                    .arg(partition_csv)
                    .arg(&out_path);
                let status = flash_cmd.status()?;
                if !status.success() {
                    bail!("Failed to flash stub.");
                }

                // 2. Automatically perform fast-deploy for the bytecode
                return produce_esp32_binary(
                    chunk,
                    source_path,
                    output,
                    false,
                    Some(chip),
                    true,
                    is_full_flash,
                    esp32_web,
                    embedded_manifest,
                    esp32_config,
                );
            }

            println!("ESP32 firmware produced (stub): {}", out_path.display());
            println!(
                "NOTE: To run this, you must also flash the bytecode to the 'storage' partition."
            );
            return Ok(());
        } else {
            println!(
                "Note: Pre-built stub for '{}' is unavailable. Falling back to local build...",
                target
            );
        }
    }

    println!(
        "Building custom ESP32 firmware for chip: {} (no stub found)...",
        chip
    );
    println!(
        "Using activated ESP-IDF environment (`ESP_IDF_TOOLS_INSTALL_DIR=fromenv`) for ESP32 runner build."
    );

    let bytecode_path = temp_dir.join("bytecode.bxb");
    fs::write(&bytecode_path, bytecode_bytes)?;

    let runner_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates")
        .join("matchbox-esp32-runner");
    let runner_sdkconfig_defaults = runner_path.join("sdkconfig.defaults");
    let mut runner_sdkconfig_defaults_contents = fs::read_to_string(&runner_sdkconfig_defaults)?;
    runner_sdkconfig_defaults_contents = runner_sdkconfig_defaults_contents.replace(
        "CONFIG_PARTITION_TABLE_CUSTOM_FILENAME=\"partitions.csv\"",
        &format!(
            "CONFIG_PARTITION_TABLE_CUSTOM_FILENAME=\"{}\"",
            runner_path.join("partitions.csv").display()
        ),
    );
    runner_sdkconfig_defaults_contents = runner_sdkconfig_defaults_contents.replace(
        "CONFIG_PARTITION_TABLE_FILENAME=\"partitions.csv\"",
        &format!(
            "CONFIG_PARTITION_TABLE_FILENAME=\"{}\"",
            runner_path.join("partitions.csv").display()
        ),
    );
    let runner_sdkconfig_defaults_path = temp_dir.join("runner-sdkconfig.defaults");
    fs::write(
        &runner_sdkconfig_defaults_path,
        runner_sdkconfig_defaults_contents,
    )?;

    let cargo_bin = std_env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let mut cmd = std::process::Command::new(cargo_bin);

    cmd.arg("build")
        .arg("--release")
        .arg("--target")
        .arg(target)
        .current_dir(&runner_path)
        .env("BOXLANG_BYTECODE_PATH", bytecode_path.to_str().unwrap())
        .env("ESP_IDF_TOOLS_INSTALL_DIR", "fromenv")
        .env(
            "ESP_IDF_SDKCONFIG_DEFAULTS",
            runner_sdkconfig_defaults_path.to_str().unwrap(),
        )
        .env(
            "SDKCONFIG_DEFAULTS",
            runner_sdkconfig_defaults_path.to_str().unwrap(),
        )
        .env("MCU", chip)
        .env(
            "BINDGEN_EXTRA_CLANG_ARGS",
            format!(
                "-include {} -I{}",
                runner_path
                    .join("bindgen-shims")
                    .join("portmacro_bindgen.h")
                    .display(),
                runner_path.join("bindgen-shims").display()
            ),
        );

    if let Some(config) = esp32_config {
        if let Some(board) = config.board.as_deref() {
            cmd.env("MATCHBOX_ESP32_BOARD", board);
        }
        if let Some(web_port) = config.web_port {
            cmd.env("MATCHBOX_ESP32_WEB_PORT", web_port.to_string());
        }
        if let Some(wifi) = config.wifi.as_ref() {
            if let Some(ssid) = wifi.ssid.as_deref() {
                cmd.env("MATCHBOX_ESP32_WIFI_SSID", ssid);
            }
            if let Some(password) = wifi.password.as_deref() {
                cmd.env("MATCHBOX_ESP32_WIFI_PASSWORD", password);
            }
            if let Some(hostname) = wifi.hostname.as_deref() {
                cmd.env("MATCHBOX_ESP32_WIFI_HOSTNAME", hostname);
            }
        }
    }

    if let Some(route_table_path) = embedded_route_table_path.as_ref() {
        cmd.env(
            "MATCHBOX_EMBEDDED_ROUTE_TABLE",
            route_table_path.to_str().unwrap(),
        );
    }

    let psram_enabled = esp32_config
        .and_then(|config| config.psram)
        .unwrap_or(false)
        || std_env::var_os("MATCHBOX_ESP32_PSRAM").is_some();
    let mut runner_features = Vec::new();
    if esp32_web {
        cmd.arg("--no-default-features");
        runner_features.push("embedded-web");
    }
    if psram_enabled {
        runner_features.push("psram");
        match esp32_config.and_then(|config| config.board.as_deref()) {
            Some("xiao-esp32s3-sense") => {
                let sdkconfig_path = runner_path.join("sdkconfig.xiao-esp32s3-sense");
                cmd.env("ESP_IDF_SDKCONFIG", sdkconfig_path.to_str().unwrap());
                cmd.env("SDKCONFIG", sdkconfig_path.to_str().unwrap());
            }
            _ => {
                let sdkconfig_defaults = runner_path.join("sdkconfig.defaults.psram");
                cmd.env(
                    "ESP_IDF_SDKCONFIG_DEFAULTS",
                    sdkconfig_defaults.to_str().unwrap(),
                );
                cmd.env("SDKCONFIG_DEFAULTS", sdkconfig_defaults.to_str().unwrap());
            }
        }
    }
    if !runner_features.is_empty() {
        cmd.arg("--features").arg(runner_features.join(","));
    }

    let status = cmd.status()?;
    if !status.success() {
        bail!(
            "Failed to compile ESP32 runner. Ensure the ESP32 Rust toolchain is installed, \
             a real ESP-IDF environment has been activated (for example `source <esp-idf>/export.sh`), \
             and `RUSTUP_TOOLCHAIN=esp` is set before invoking MatchBox."
        );
    }

    let elf_path = runner_path
        .join("target")
        .join(target)
        .join("release")
        .join("matchbox-esp32-runner");
    let out_path = output
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| source_path.with_extension("elf"));

    fs::copy(&elf_path, &out_path)?;
    println!("ESP32 firmware produced: {}", out_path.display());

    if is_flash {
        println!("Flashing to device...");
        let partition_csv = write_embedded_esp32_partitions_csv()?;

        let mut flash_cmd = std::process::Command::new("espflash");
        flash_cmd
            .arg("flash")
            .arg("--chip")
            .arg(chip)
            .arg("--partition-table")
            .arg(partition_csv)
            .arg(&elf_path);

        let flash_status = flash_cmd.status()?;
        if !flash_status.success() {
            bail!("Failed to flash to ESP32 device.");
        }
        println!("Flash successful!");

        if esp32_web {
            if let Some(route_table_path) = embedded_route_table_path.as_ref() {
                let route_bytes = fs::read(route_table_path)?;
                println!("Writing embedded app artifact to 'storage' partition...");
                write_storage_payload(chip, &route_bytes, "embedded_route_table")?;
                println!("Embedded app artifact deploy complete.");
            }
        }

        if is_full_flash && !esp32_web {
            println!("Full flash complete. Sending fresh bytecode to the 'storage' partition...");
            return produce_esp32_binary(
                chunk,
                source_path,
                output,
                false,
                Some(chip),
                true,
                is_full_flash,
                esp32_web,
                embedded_manifest,
                esp32_config,
            );
        } else if is_full_flash && esp32_web {
            println!("Full flash complete for embedded web firmware.");
        }
    }

    Ok(())
}

/// Poll until the serial port path exists or the timeout expires.
fn wait_for_port(port: &str, timeout: std::time::Duration) -> bool {
    use std::time::Instant;
    let start = Instant::now();
    while start.elapsed() < timeout {
        if Path::new(port).exists() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

fn watch_mode(
    source_path: &Path,
    chip: Option<String>,
    is_full_flash: bool,
    esp32_web: bool,
) -> Result<()> {
    use notify::{RecursiveMode, Watcher, event::EventKind};
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Stdio};
    use std::sync::mpsc::channel;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let (tx, rx) = channel();
    let mut watcher = notify::recommended_watcher(move |res| {
        if let Ok(event) = res {
            let _ = tx.send(event);
        }
    })?;

    let source_path_abs = fs::canonicalize(source_path)?;
    let watch_dir = source_path_abs
        .parent()
        .context("Failed to get source directory")?;
    watcher.watch(watch_dir, RecursiveMode::NonRecursive)?;

    let monitor_child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));

    // Handle Ctrl+C to kill the child process before exiting
    let monitor_ctrlc = Arc::clone(&monitor_child);
    ctrlc::set_handler(move || {
        println!("\nWATCH MODE: Shutting down...");
        if let Ok(mut child_opt) = monitor_ctrlc.lock() {
            if let Some(mut child) = child_opt.take() {
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                #[cfg(not(unix))]
                {
                    child.kill().ok();
                }
                let _ = child.wait();
            }
        }
        std::process::exit(0);
    })
    .expect("Error setting Ctrl+C handler");

    // Detect the serial port once using espflash's board-info (quick probe)
    let serial_port = {
        let output = std::process::Command::new("espflash")
            .arg("board-info")
            .arg("--before")
            .arg("no-reset-no-sync")
            .output();
        let mut port = None;
        if let Ok(out) = &output {
            let combined = String::from_utf8_lossy(&out.stderr).to_string()
                + &String::from_utf8_lossy(&out.stdout);
            for line in combined.lines() {
                if line.contains("Serial port:") {
                    if let Some(p) = line.split("Serial port:").nth(1) {
                        port = Some(p.trim().trim_matches('\'').to_string());
                    }
                }
            }
        }
        port.unwrap_or_else(|| {
            for p in &[
                "/dev/ttyACM0",
                "/dev/ttyUSB0",
                "/dev/ttyACM1",
                "/dev/ttyUSB1",
            ] {
                if Path::new(p).exists() {
                    return p.to_string();
                }
            }
            "/dev/ttyACM0".to_string()
        })
    };
    println!("WATCH MODE: Using serial port: {}", serial_port);

    // Read serial output directly via stty + cat.  espflash monitor always
    // enters the bootloader handshake which breaks USB-JTAG (chip reset
    // disconnects USB).  Raw cat avoids that entirely.
    // Read serial output directly via stty + cat.  espflash monitor always
    // enters the bootloader handshake which breaks USB-JTAG (chip reset
    // disconnects USB).  Raw cat avoids that entirely.
    let start_monitor = |port: &str| -> Option<Child> {
        // Configure serial port for raw mode at 115200 baud
        let _ = std::process::Command::new("stty")
            .arg("-F")
            .arg(port)
            .arg("115200")
            .arg("raw")
            .arg("-echo")
            .status();

        let mut cmd = std::process::Command::new("cat");
        cmd.arg(port);

        // Put the child in its own process group for clean kill
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                libc::setpgid(0, 0);
                Ok(())
            });
        }

        cmd.stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());

        match cmd.spawn() {
            Ok(child) => Some(child),
            Err(e) => {
                eprintln!("Failed to start serial monitor: {}", e);
                None
            }
        }
    };

    println!("WATCH MODE: Initial monitor starting...");
    wait_for_port(&serial_port, Duration::from_secs(5));
    if let Ok(mut child_opt) = monitor_child.lock() {
        *child_opt = start_monitor(&serial_port);
    }

    loop {
        if let Ok(event) = rx.recv() {
            if let EventKind::Modify(_) = event.kind {
                if event.paths.iter().any(|p| {
                    fs::canonicalize(p)
                        .map(|cp| cp == source_path_abs)
                        .unwrap_or(false)
                }) {
                    // Debounce: drain the channel and wait for silence
                    std::thread::sleep(Duration::from_millis(200));
                    while let Ok(_) = rx.try_recv() {}

                    println!("\nChange detected! Killing monitor...");

                    // 1. Kill existing monitor and wait for it to fully exit
                    if let Ok(mut child_opt) = monitor_child.lock() {
                        if let Some(mut child) = child_opt.take() {
                            #[cfg(unix)]
                            unsafe {
                                libc::kill(-(child.id() as i32), libc::SIGKILL);
                            }
                            #[cfg(not(unix))]
                            {
                                child.kill().ok();
                            }
                            let _ = child.wait();
                        }
                    }

                    println!("Re-deploying...");

                    // 2. Recompile and fast-deploy
                    let mut flash_success = false;
                    for attempt in 1..=3 {
                        if !wait_for_port(&serial_port, Duration::from_secs(5)) {
                            println!(
                                "Attempt {}: port {} not available, retrying...",
                                attempt, serial_port
                            );
                            continue;
                        }

                        let res = (|| -> Result<()> {
                            let source_text = fs::read_to_string(source_path)?;
                            let ast =
                                parser::parse(&source_text, source_path.to_str()).map_err(|e| {
                                    anyhow::anyhow!("{} {}", "Parse Error:".red().bold(), e)
                                })?;
                            let cwd = std::env::current_dir().unwrap_or_else(|_| {
                                source_path.parent().unwrap_or(Path::new(".")).to_path_buf()
                            });
                            let embedded_manifest = if esp32_web {
                                let project_root = source_path.parent().unwrap_or(cwd.as_path());
                                embedded::discover_embedded_app(project_root)?
                            } else {
                                None
                            };
                            let esp32_config = read_esp32_box_config(&cwd)?;
                            let mut chunk = matchbox_compiler::compile_with_treeshaking(
                                source_path.to_str().unwrap_or("unknown"),
                                &ast,
                                &source_text,
                                Vec::new(), // keep_symbols
                                false,      // no_shaking
                                false,      // no_std_lib
                                false,      // runtime_module_classes
                                &[],        // extra_preludes
                            )
                            .map_err(|e| anyhow::anyhow!("Compiler Error: {}", e))?;
                            chunk.strip_documentation();
                            produce_esp32_binary(
                                &chunk,
                                source_path,
                                None,
                                true,
                                chip.as_deref(),
                                true,
                                is_full_flash,
                                esp32_web,
                                embedded_manifest.as_ref(),
                                esp32_config.as_ref(),
                            )?;
                            Ok(())
                        })();

                        if let Err(e) = res {
                            println!("Redeploy attempt {} failed: {}. Retrying...", attempt, e);
                            std::thread::sleep(Duration::from_millis(1000));
                        } else {
                            println!("Live update successful! Restarting monitor...");
                            flash_success = true;
                            break;
                        }
                    }

                    if !flash_success {
                        eprintln!("CRITICAL: Redeploy failed after 3 attempts.");
                    }

                    // 3. Restart monitor — wait for port after flash reset
                    wait_for_port(&serial_port, Duration::from_secs(5));
                    if let Ok(mut child_opt) = monitor_child.lock() {
                        *child_opt = start_monitor(&serial_port);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "bif-datasource")]
    fn sqlite_datasource_toml_registration_accepts_minimal_config() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest = format!(
            "[datasources.db]\ndriver = \"sqlite\"\ndatabase = {}\n",
            toml::Value::String(tmp.path().join("app.db").to_string_lossy().into_owned())
        );
        fs::write(tmp.path().join("matchbox.toml"), manifest).unwrap();
        let configs = modules::read_datasource_configs(tmp.path()).unwrap();
        let entry = configs.get("db").unwrap();
        assert_eq!(entry.driver, "sqlite");
        assert_eq!(entry.host, "localhost");
        assert_eq!(entry.username, "");
        assert_eq!(entry.password, "");
        register_datasources_from_config(tmp.path()).unwrap();
        let result = matchbox_vm::datasource::registry::get("db").unwrap()
            .execute("SELECT 1 AS val", &[]).unwrap();
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0][0], matchbox_vm::query::SqlValue::Int(1));
    }

    #[test]
    fn fusion_cargo_paths_remove_windows_verbatim_prefixes() {
        for (path, expected) in [
            (r"\\?\D:\checkout\matchbox-vm", "D:/checkout/matchbox-vm"),
            (r"\\?\UNC\server\share\matchbox-vm", "//server/share/matchbox-vm"),
            (r"C:\checkout\matchbox-vm", "C:/checkout/matchbox-vm"),
            ("/checkout/matchbox-vm", "/checkout/matchbox-vm"),
        ] {
            assert_eq!(fusion_cargo_path(Path::new(path)), expected);
        }
    }

    #[test]
    fn a_module_naming_matchbox_vm_by_path_decides_the_vm_source() {
        let dir = tempfile::tempdir().unwrap();
        let vm = dir.path().join("checkout/crates/matchbox-vm");
        fs::create_dir_all(&vm).unwrap();
        let module = dir.path().join("mod/matchbox");
        fs::create_dir_all(&module).unwrap();
        fs::write(
            module.join("Cargo.toml"),
            "[package]\nname = \"m\"\nversion = \"0.1.0\"\n\n[dependencies]\nmatchbox_vm = { path = \"../../checkout/crates/matchbox-vm\" }\n",
        )
        .unwrap();
        assert_eq!(module_vm_path(&module.join("Cargo.toml")).unwrap(), Some(fs::canonicalize(&vm).unwrap()));
    }

    #[test]
    fn a_module_naming_a_published_version_or_nothing_leaves_the_sdk_in_charge() {
        let dir = tempfile::tempdir().unwrap();
        let cargo_toml = dir.path().join("Cargo.toml");
        fs::write(&cargo_toml, "[package]\nname = \"m\"\nversion = \"0.1.0\"\n\n[dependencies]\nmatchbox_vm = \"0.12\"\n").unwrap();
        assert_eq!(module_vm_path(&cargo_toml).unwrap(), None);
        fs::write(&cargo_toml, "[package]\nname = \"m\"\nversion = \"0.1.0\"\n").unwrap();
        assert_eq!(module_vm_path(&cargo_toml).unwrap(), None);
        assert_eq!(module_vm_path(&dir.path().join("missing.toml")).unwrap(), None);
    }

    #[test]
    fn native_manifest_dependencies_become_fusion_dependency_lines() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            r#"[package]
name = "native"
version = "0.1.0"

[dependencies]
base64 = "0.22"
serde = { version = "1", features = ["derive"] }
helper = { path = "../helper" }
"#,
        )
        .unwrap();
        let lines = read_native_dependencies(dir.path(), &["matchbox_vm"]).unwrap();
        assert!(lines.contains("\"base64\" = \"0.22\"\n"), "{lines}");
        assert!(lines.contains("\"serde\" = { \"features\" = [\"derive\"], \"version\" = \"1\" }"), "{lines}");
        let helper_path = dir.path().join("../helper").to_string_lossy().replace('\\', "/");
        assert!(lines.contains(&format!("\"helper\" = {{ \"path\" = \"{helper_path}\" }}")), "{lines}");
    }

    #[test]
    fn native_manifest_is_optional_and_cannot_redeclare_reserved_crates() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_native_dependencies(dir.path(), &["matchbox_vm"]).unwrap(), "");
        fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"native\"\n\n[dependencies]\nmatchbox_vm = \"1\"\n",
        )
        .unwrap();
        let error = read_native_dependencies(dir.path(), &["matchbox_vm"]).unwrap_err();
        assert!(error.to_string().contains("matchbox_vm"), "{error}");
    }

    #[test]
    fn esp32_validator_allows_route_and_middleware_registration() {
        let source = r#"
            app = web.server();
            app.use( function( event, rc, prc, next ) {
                prc.started = true;
                next.run();
            } );
            app.get( "/health", function( event, rc, prc ) {
                event.renderJson( { "ok": true } );
            } );
        "#;
        let ast = parser::parse(source, Some("test")).unwrap();
        assert!(validate_esp32_target(&ast, true).is_ok());
    }

    #[test]
    fn esp32_validator_allows_inline_html_and_json_handlers() {
        let source = r#"
            app = web.server();
            app.get( "/", function( event, rc, prc ) {
                event.renderHtml( "<h1>ready</h1>" );
            } );
            app.post( "/print", function( event, rc, prc ) {
                event.renderJson( { "ok": true, "path": event.getCurrentRoute() } );
            } );
        "#;
        let ast = parser::parse(source, Some("test")).unwrap();
        assert!(validate_esp32_target(&ast, true).is_ok());
    }

    #[test]
    fn esp32_validator_requires_opt_in_for_web_server() {
        let source = r#"
            app = web.server();
            app.get( "/health", function( event, rc, prc ) {
                event.renderJson( { "ok": true } );
            } );
        "#;
        let ast = parser::parse(source, Some("test")).unwrap();
        let err = validate_esp32_target(&ast, false).unwrap_err().to_string();
        assert!(err.contains("web.server()"));
        assert!(err.contains("--esp32-web"));
    }

    #[test]
    fn esp32_validator_rejects_listen() {
        let source = r#"
            app = web.server();
            app.listen( 8080 );
        "#;
        let ast = parser::parse(source, Some("test")).unwrap();
        let err = validate_esp32_target(&ast, true).unwrap_err().to_string();
        assert!(err.contains("line 3"));
        assert!(err.contains("app.listen()"));
        assert!(err.contains("Embedded HTTP transport is not implemented yet"));
    }

    #[test]
    fn esp32_validator_rejects_static_assets_templates_and_webhooks() {
        let source = r#"
            app = web.server();
            app.use( app.middleware.buildStaticFiles( "/assets", "public" ) );
            app.webhook(
                app.buildWebhook()
                    .path( "/hooks/example" )
                    .secret( "topsecret" )
                    .signatureHeader( "x-signature" ),
                function( event, rc, prc ) {
                    event.setView( "views/home.bxm" );
                }
            );
        "#;
        let ast = parser::parse(source, Some("test")).unwrap();
        let err = validate_esp32_target(&ast, true).unwrap_err().to_string();
        assert!(err.contains("buildStaticFiles()"));
        assert!(err.contains("webhook registration"));
        assert!(err.contains("event.setView()"));
    }

    #[test]
    fn esp32_validator_rejects_cookie_and_session_helpers() {
        let source = r#"
            function demo( event ) {
                event.setHTTPCookie( "theme", "light" );
                event.setSessionValue( "userId", 42 );
            }
        "#;
        let ast = parser::parse(source, Some("test")).unwrap();
        let err = validate_esp32_target(&ast, true).unwrap_err().to_string();
        assert!(err.contains("cookie helpers"));
        assert!(err.contains("session helpers"));
    }

    /// A shared fusion build folder is created on first use, and its lock keeps a second build
    /// out until the first one's file is dropped: two `fusion_build` builds in one folder would
    /// otherwise overwrite each other's artifact.
    #[test]
    fn fusion_target_dir_lock_excludes_a_second_build() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("shared");
        let first = lock_fusion_target_dir(&dir).unwrap();
        assert!(dir.join(".matchbox-fusion.lock").is_file());
        let second = fs::File::open(dir.join(".matchbox-fusion.lock")).unwrap();
        assert!(matches!(
            second.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        drop(first);
        second.try_lock().unwrap();
    }

    /// The WASI HTTP runner is read from where Cargo built it: `CARGO_TARGET_DIR` when set
    /// (absolute, or relative to the workspace), else `target`. It used to read `target` always,
    /// so with CARGO_TARGET_DIR set the build succeeded and the read failed.
    #[test]
    fn cargo_target_dir_follows_cargo_target_dir() {
        let root = Path::new("/work/matchbox");
        assert_eq!(cargo_target_dir(root, None), root.join("target"));
        assert_eq!(cargo_target_dir(root, Some("".into())), root.join("target"));
        assert_eq!(cargo_target_dir(root, Some("out".into())), root.join("out"));
        let absolute = std::env::temp_dir().join("matchbox-target");
        assert_eq!(
            cargo_target_dir(root, Some(absolute.clone().into_os_string())),
            absolute
        );
    }

    #[cfg(feature = "server")]
    #[test]
    fn wasi_http_webroot_artifact_embeds_prepared_webroot() {
        let has_wasip2_target = std::process::Command::new("rustup")
            .args(["target", "list", "--installed"])
            .output()
            .ok()
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .map(|targets| targets.lines().any(|target| target == "wasm32-wasip2"))
            .unwrap_or(false);
        if !has_wasip2_target {
            eprintln!(
                "skipping wasi_http_webroot_artifact_embeds_prepared_webroot: wasm32-wasip2 target is not installed"
            );
            return;
        }

        let temp = tempfile::tempdir().unwrap();
        let webroot = temp.path().join("webroot");
        std::fs::create_dir(&webroot).unwrap();
        std::fs::write(
            webroot.join("index.bxm"),
            "<bx:output>Hello WASI HTTP</bx:output>",
        )
        .unwrap();
        let output = temp.path().join("app.wasm");

        produce_wasi_http_webroot_artifact(&webroot, &output).unwrap();

        let wasm = std::fs::read(&output).unwrap();
        assert!(wasm.starts_with(b"\0asm"));
        let sentinel = wasm
            .windows(WASI_HTTP_EMBED_MAGIC.len())
            .position(|window| window == WASI_HTTP_EMBED_MAGIC)
            .expect("runner sentinel should remain present");
        let len_offset = sentinel + 8;
        let payload_len = u32::from_le_bytes(wasm[len_offset..len_offset + 4].try_into().unwrap());
        assert!(payload_len > 0);
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn parse(args: &[&str]) -> std::result::Result<CliOptions, String> {
        let all: Vec<String> = std::iter::once("matchbox").chain(args.iter().copied()).map(String::from).collect();
        parse_cli(&all)
    }

    #[test]
    fn matchbox_options_before_the_file_are_consumed() {
        let cli = parse(&["--build", "--target", "native", "app.bxs"]).unwrap();
        assert!(cli.build);
        assert_eq!(cli.target.as_deref(), Some("native"));
        assert_eq!(cli.file.as_deref(), Some("app.bxs"));
        assert!(cli.script_args.is_empty());
    }

    #[test]
    fn everything_after_the_file_belongs_to_the_script() {
        let cli = parse(&["app.bxs", "-v", "--build", "-h", "--bogus", "--", "x"]).unwrap();
        assert!(!cli.version && !cli.build && !cli.help);
        assert_eq!(cli.file.as_deref(), Some("app.bxs"));
        assert_eq!(cli.script_args, ["-v", "--build", "-h", "--bogus", "--", "x"]);
    }

    #[test]
    fn help_and_version_only_count_as_the_sole_token() {
        assert!(parse(&["-h"]).unwrap().help);
        assert!(parse(&["--help"]).unwrap().help);
        assert!(parse(&["-v"]).unwrap().version);
        assert!(parse(&["--version"]).unwrap().version);
        assert!(parse(&["--verbose", "--version"]).unwrap().version);
        let cli = parse(&["--help", "app.bxs"]).unwrap();
        assert!(!cli.help);
        assert_eq!(cli.file.as_deref(), Some("--help"));
        assert_eq!(cli.script_args, ["app.bxs"]);
    }

    #[test]
    fn unknown_options_are_not_rejected_they_fall_through_like_boxlang() {
        let cli = parse(&["--bogus", "app.bxs"]).unwrap();
        assert_eq!(cli.file.as_deref(), Some("--bogus"));
        assert_eq!(cli.script_args, ["app.bxs"]);
    }

    #[test]
    fn options_are_case_insensitive_and_value_options_need_a_value() {
        assert!(parse(&["--BUILD", "app.bxs"]).unwrap().build);
        assert_eq!(parse(&["--target"]).unwrap_err(), "Option '--target' requires a value");
        let cli = parse(&["--module", "m", "module:Tool", "-h", "--module", "x"]).unwrap();
        assert_eq!(cli.module_entry.as_deref(), Some("Tool"));
        assert_eq!(cli.script_args, ["-h", "--module", "x"]);
        assert!(!cli.help && cli.file.is_none());
        let cli = parse(&["--module", "a", "--module", "b", "--keep", "x,y", "app.bxs"]).unwrap();
        assert_eq!(cli.modules, ["a", "b"]);
        assert_eq!(cli.keep.as_deref(), Some("x,y"));
    }

    #[test]
    fn bx_runtime_flags_are_honored_anywhere_and_never_reach_the_script() {
        let cli = parse(&["app.bxs", "one", "--bx-debug", "--bx-config=/c.json", "--BX-HOME", "/h", "two"]).unwrap();
        assert!(cli.bx_debug);
        assert_eq!(cli.bx_config.as_deref(), Some("/c.json"));
        assert_eq!(cli.bx_home.as_deref(), Some("/h"));
        assert_eq!(cli.file.as_deref(), Some("app.bxs"));
        assert_eq!(cli.script_args, ["one", "two"]);
        assert!(parse(&["--bx-config"]).unwrap_err().contains("--bx-config"));
    }

    #[test]
    fn bx_code_print_ast_and_transpile() {
        let cli = parse(&["--bx-code", "println( 1 )", "ignored", "args"]).unwrap();
        assert_eq!(cli.bx_code.as_deref(), Some("println( 1 )"));
        assert!(cli.file.is_none() && cli.script_args.is_empty());
        assert_eq!(parse(&["--bx-code"]).unwrap_err(), "Missing inline code to execute with --bx-code flag.");
        let cli = parse(&["--bx-printAST", "--bx-transpile", "app.bxs"]).unwrap();
        assert!(cli.bx_print_ast && cli.bx_transpile);
        assert_eq!(cli.file.as_deref(), Some("app.bxs"));
        // a recognized flag can precede help/version, which is still global
        assert!(parse(&["--bx-printAST", "--help"]).unwrap().help);
    }

    #[test]
    fn no_arguments_means_repl() {
        let cli = parse(&[]).unwrap();
        assert!(cli.file.is_none() && cli.script_args.is_empty());
    }
}

#[cfg(test)]
mod panic_report_tests {
    use super::panic_report;

    #[test]
    fn the_report_names_the_message_and_the_location() {
        let text = panic_report("index out of bounds", "crates/x.rs:10:5", None);
        assert!(text.starts_with("matchbox: internal error: index out of bounds\n"));
        assert!(text.contains("at crates/x.rs:10:5"));
        assert!(text.contains("RUST_BACKTRACE=1"));
    }

    #[test]
    fn a_captured_backtrace_is_printed_instead_of_the_hint() {
        let text = panic_report("boom", "a.rs:1:1", Some("  0: frame"));
        assert!(text.contains("0: frame") && !text.contains("Set RUST_BACKTRACE"));
    }
}

#[cfg(test)]
mod fusion_feature_tests {
    use super::fusion_vm_features;

    #[test]
    fn native_fusion_gets_the_runner_built_ins() {
        let features = fusion_vm_features("native");
        assert_eq!(features.contains(&"bif-io"), cfg!(feature = "bif-io"), "{features:?}");
        assert_eq!(features.contains(&"bif-cli"), cfg!(feature = "bif-cli"), "{features:?}");
        assert_eq!(features.contains(&"bif-crypto"), cfg!(feature = "bif-crypto"), "{features:?}");
        assert_eq!(features.contains(&"bif-http"), cfg!(feature = "bif-http"), "{features:?}");
    }

    #[test]
    fn web_targets_never_get_desktop_only_features() {
        for target in ["js", "wasm", "wasi"] {
            let features = fusion_vm_features(target);
            assert!(!features.contains(&"bif-zip"), "{target}: {features:?}");
            assert!(!features.contains(&"jit"), "{target}: {features:?}");
        }
        assert!(fusion_vm_features("js").contains(&"js"));
        assert!(!fusion_vm_features("wasm").contains(&"js"));
    }

    #[test]
    fn esp32_takes_no_desktop_built_ins() {
        assert!(fusion_vm_features("esp32").is_empty());
    }
}

