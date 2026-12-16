//! Mappings for a compilation, from the places BoxLang allows (see docs/mappings.md):
//! `mappings` in `boxlang.json` (global) and `this.mappings` in an `Application.bx` next to the
//! program (application, overrides the global ones). Evaluated when the program is compiled, so a
//! native binary carries the classes found through them.

use anyhow::{Context, Result};
use matchbox_compiler::{
    ast,
    mappings::{self, Mapping},
    parser,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// True when both paths name the same file (relative or absolute spellings of one path included).
fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Global mappings first, application mappings after them (later entries win).
pub fn collect(source_path: &Path) -> Result<Vec<Mapping>> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf());
    let mut all = Vec::new();
    let config = cwd.join("boxlang.json");
    if config.is_file() {
        all.extend(from_boxlang_json(&config, &cwd)?);
    }
    // The Application.bx runs while its mappings are being read, and it may use the global ones.
    mappings::set_mappings(all.clone());
    let dir = source_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| cwd.clone());
    let application = dir.join("Application.bx");
    let mut class_paths = Vec::new();
    if application.is_file() && !same_file(&application, source_path) {
        let declared = from_application(&application)?;
        all.extend(declared.mappings);
        class_paths = declared.class_paths;
    }
    mappings::set_class_paths(class_paths);
    Ok(all)
}

/// `"mappings": { "/models": "${user-dir}/models", "/internal": { "path": "...", "external": false } }`
pub fn from_boxlang_json(file: &Path, user_dir: &Path) -> Result<Vec<Mapping>> {
    let text = fs::read_to_string(file).with_context(|| format!("Cannot read {}", file.display()))?;
    let json: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("Invalid {}", file.display()))?;
    let Some(object) = json.get("mappings").and_then(|m| m.as_object()) else {
        return Ok(Vec::new());
    };
    let user_dir_text = user_dir.to_string_lossy();
    let mut found = Vec::new();
    for (name, value) in object {
        let value = expand_placeholders(value, &user_dir_text);
        found.push(mappings::from_json(name, &value, user_dir).map_err(anyhow::Error::msg)?);
    }
    Ok(found)
}

/// Replaces `${user-dir}` in every string of a boxlang.json value (recursively through structs).
fn expand_placeholders(value: &serde_json::Value, user_dir: &str) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => serde_json::Value::String(s.replace("${user-dir}", user_dir)),
        serde_json::Value::Object(o) => serde_json::Value::Object(
            o.iter()
                .map(|(k, v)| (k.clone(), expand_placeholders(v, user_dir)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// What an `Application.bx` declares for compiling: its mappings and class paths.
#[derive(Debug, Default)]
pub struct Declared {
    /// `this.mappings`.
    pub mappings: Vec<Mapping>,
    /// `this.classPaths` then `this.customComponentPaths`, as absolute directories.
    pub class_paths: Vec<PathBuf>,
}

/// Runs the pseudo-constructor of `Application.bx` (without `init()`, like BoxLang) and reads
/// `this.mappings`, `this.classPaths` and `this.customComponentPaths`. Relative paths resolve against
/// the directory of the Application.bx.
pub fn from_application(file: &Path) -> Result<Declared> {
    let source = fs::read_to_string(file)?;
    // The pseudo-constructor runs again at run time (as in BoxLang, once per run), so do not run it a
    // second time just to find settings it cannot declare.
    let lower = source.to_ascii_lowercase();
    if !lower.contains("mappings") && !lower.contains("paths") {
        return Ok(Declared::default());
    }
    let mut statements = parser::parse(&source, file.to_str())
        .map_err(|e| anyhow::anyhow!("Parse Error in {}: {e}", file.display()))?;
    for statement in statements.iter_mut() {
        if let ast::StatementKind::ClassDecl { name, .. } = &mut statement.kind {
            if name.is_empty() {
                *name = "Application".to_string();
            }
            let class_name = name.clone();
            let tail = format!(
                "__bxApplicationInstance = __bxAppNew( \"{class_name}\" );\n__bxSettings = {{}};\ntry {{ __bxSettings.mappings = __bxApplicationInstance.mappings; }} catch ( any e ) {{ }}\ntry {{ __bxSettings.classPaths = __bxApplicationInstance.classPaths; }} catch ( any e ) {{ }}\ntry {{ __bxSettings.customComponentPaths = __bxApplicationInstance.customComponentPaths; }} catch ( any e ) {{ }}\n__bxSettings = serializeJSON( __bxSettings );\n"
            );
            let mut extra = parser::parse(&tail, file.to_str())
                .map_err(|e| anyhow::anyhow!("Parse Error: {e}"))?;
            statements.append(&mut extra);
            return evaluate(file, &statements, &source);
        }
    }
    Ok(Declared::default())
}

/// Compiles and runs the generated program that instantiates the Application class and serializes its
/// settings to JSON, then turns that JSON into mappings and class paths relative to the Application.bx directory.
fn evaluate(file: &Path, statements: &[ast::Statement], source: &str) -> Result<Declared> {
    use matchbox_vm::types::BxVM;
    let chunk = matchbox_compiler::compile_with_treeshaking(
        file.to_str().unwrap_or("Application.bx"),
        statements,
        source,
        Vec::new(),
        false,
        false,
        false,
        &[],
    )?;
    let mut vm = matchbox_vm::vm::VM::new_with_args(Vec::new());
    vm.interpret(chunk)
        .with_context(|| format!("Error while reading the settings of {}", file.display()))?;
    // The program ends by storing the JSON in a top-level variable (a VM global).
    let value = BxVM::get_global_value(&vm, "__bxSettings")
        .or_else(|| BxVM::get_global_value(&vm, "__bxsettings"));
    let Some(value) = value else {
        return Ok(Declared::default());
    };
    let text = BxVM::to_string(&mut vm, value);
    let json: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    let base = file.parent().unwrap_or(Path::new("."));
    let mut declared = Declared::default();
    if let Some(object) = json.get("mappings").and_then(|m| m.as_object()) {
        for (name, value) in object {
            declared.mappings.push(mappings::from_json(name, value, base).map_err(anyhow::Error::msg)?);
        }
    }
    for key in ["classPaths", "customComponentPaths"] {
        if let Some(paths) = json.get(key) {
            declared.class_paths.extend(mappings::class_paths_from_json(paths, base));
        }
    }
    Ok(declared)
}

/// Runs the program inside the lifecycle of the `Application.bx` next to it, like `boxlang` does for
/// scripts and classes (docs: `docs/application-bx.md`):
///
/// `onApplicationStart` once (an error ends the run), `onSessionStart` when `this.sessionManagement` is on,
/// `onRequestStart( targetPage )` (`false` skips the program), the program, `onRequestEnd()` always, then
/// `onError( exception, "" )` for an error (it handles the error unless it throws), `onSessionEnd( session,
/// application )` and `onApplicationEnd( application )`. The last two run whatever happened before, and their errors
/// are dropped. `onRequest` is not used for scripts. The class is created without calling `init()`.
///
/// The run gets an `application` scope, and a `session` scope when sessions are on. Declarations (`import`, `class`,
/// `function`) stay outside the guarded block so they are available to the hooks.
pub fn wrap_with_application(
    program: Vec<ast::Statement>,
    source_path: &Path,
) -> Result<Vec<ast::Statement>> {
    let dir = match source_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => std::env::current_dir()?,
    };
    let application_file = dir.join("Application.bx");
    if !application_file.is_file() || same_file(&application_file, source_path) {
        return Ok(program);
    }
    let source = fs::read_to_string(&application_file)?;
    let mut application = parser::parse(&source, application_file.to_str())
        .map_err(|e| anyhow::anyhow!("Parse Error in {}: {e}", application_file.display()))?;
    let mut has_class = false;
    for statement in application.iter_mut() {
        if let ast::StatementKind::ClassDecl { name, attributes, .. } = &mut statement.kind {
            if name.is_empty() {
                *name = "Application".to_string();
            }
            has_class = true;
            // `getCurrentTemplatePath()` in the class names the Application.bx, not the script it is inlined into.
            let line = statement.line;
            attributes.push(ast::Attribute {
                name: matchbox_compiler::compiler::SOURCE_FILE_ATTRIBUTE.to_string(),
                args: vec![ast::Argument {
                    name: None,
                    value: ast::Expression::new(
                        ast::ExpressionKind::Literal(ast::Literal::String(vec![ast::StringPart::Text(absolute_path(&application_file))])),
                        line,
                    ),
                }],
            });
            // Globals are case insensitive and the program gets an `application` struct, so the
            // class cannot keep the name `Application`.
            *name = "__BxApplication".to_string();
            break;
        }
    }
    if !has_class {
        return Ok(program);
    }

    let absolute = if source_path.is_absolute() {
        source_path.to_path_buf()
    } else {
        std::env::current_dir()?.join(source_path)
    };
    let application_path = absolute_path(&application_file).replace('\\', "\\\\").replace('"', "\\\"");
    let target = absolute.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let lifecycle = format!(
        r#"application = __bxScopeNew( "application" );
__bxApp = __bxAppNew( "__BxApplication" );
__bxAppSettings = __bxApplicationSettings( __bxApp, "{application_path}" );
application.applicationName = __bxAppSettings.name;
__bxLogApplication( __bxAppSettings.name );
__bxAppCaches = nullValue();
try {{ __bxAppCaches = __bxApp.caches; }} catch ( any e ) {{ }}
__bxAppDatasources = nullValue();
try {{ __bxAppDatasources = __bxApp.datasources; }} catch ( any e ) {{ }}
__bxAppDefaultDatasource = nullValue();
try {{ __bxAppDefaultDatasource = __bxApp.datasource; }} catch ( any e ) {{ }}
__bxAppQueryOptions = nullValue();
try {{ __bxAppQueryOptions = __bxApp.queryOptions; }} catch ( any e ) {{ }}
__bxAppQueryTransformers = nullValue();
try {{ __bxAppQueryTransformers = __bxApp.queryTransformers; }} catch ( any e ) {{ }}
__bxQueryApplicationStart( __bxAppQueryOptions, __bxAppQueryTransformers );
__bxDatasourceApplicationStart( __bxAppDatasources, __bxAppDefaultDatasource );
__bxCacheApplicationStart( __bxAppSettings.name, __bxAppCaches );
try {{
    // As on the JVM, an error in `onApplicationStart` ends the run: nothing else of the lifecycle runs.
    __bxAppHook( __bxApp, "onApplicationStart", [], true );
    __bxSessionOn = __bxSessionEnabled( __bxAppSettings );
    try {{
        // With `this.sessionManagement` the run has a session. An error in `onSessionStart` skips the request, and
        // the session still ends below.
        if ( __bxSessionOn ) {{ __bxSessionStart( __bxApp, __bxAppSettings.name ); }}
        __bxAppFailure = nullValue();
        try {{
            if ( __bxAppHook( __bxApp, "onRequestStart", [ "{target}" ], true ) ) {{
                __bxBody();
            }}
        }} catch ( any __bxError ) {{
            __bxAppFailure = __bxError;
        }}
        try {{
            __bxAppHook( __bxApp, "onRequestEnd", [], true );
        }} catch ( any __bxError ) {{
            if ( isNull( __bxAppFailure ) ) {{ __bxAppFailure = __bxError; }}
        }}
        // `onError` hears the failure after `onRequestEnd`. Its result does not matter: the failure is handled
        // unless `onError` throws, and then the first failure is the one that ends the run.
        if ( !isNull( __bxAppFailure ) ) {{
            if ( !__bxAppHas( __bxApp, "onError" ) ) {{ throw __bxAppFailure; }}
            try {{
                __bxAppHook( __bxApp, "onError", [ __bxAppFailure, "" ], true );
            }} catch ( any __bxHookError ) {{
                throw __bxAppFailure;
            }}
        }}
    }} finally {{
        // The session ends after the request hooks and before `onApplicationEnd`. Errors in either hook are dropped.
        if ( __bxSessionOn ) {{ __bxSessionEnd( application ); }}
        try {{ __bxAppHook( __bxApp, "onApplicationEnd", [ application ], true ); }} catch ( any __bxError ) {{ }}
    }}
}} finally {{
    __bxCacheApplicationEnd( __bxAppSettings.name, __bxAppCaches );
    __bxDatasourceApplicationEnd( __bxAppDatasources, __bxAppDefaultDatasource );
}}
"#
    );
    let mut generated = parser::parse(&lifecycle, application_file.to_str())
        .map_err(|e| anyhow::anyhow!("Parse Error: {e}"))?;

    // Declarations stay outside the guarded block, everything else runs inside it.
    let (declarations, body): (Vec<_>, Vec<_>) = program.into_iter().partition(|s| {
        matches!(
            s.kind,
            ast::StatementKind::Import { .. }
                | ast::StatementKind::ClassDecl { .. }
                | ast::StatementKind::InterfaceDecl { .. }
                | ast::StatementKind::FunctionDecl { .. }
        )
    });
    let mut body = Some(keep_script_variables_global(body));
    for statement in generated.iter_mut() {
        if splice_body(statement, &mut body) {
            break;
        }
    }
    if body.is_some() {
        anyhow::bail!("Internal error: lifecycle placeholder not found");
    }

    let mut all = application;
    all.extend(declarations);
    all.extend(generated);
    Ok(all)
}

/// `file` as an absolute path, the spelling `getApplicationMetadata().source` shows.
fn absolute_path(file: &Path) -> String {
    let absolute = if file.is_absolute() { file.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(file) };
    absolute.to_string_lossy().into_owned()
}

/// Replaces the `__bxBody();` placeholder statement with the program body.
fn splice_body(statement: &mut ast::Statement, body: &mut Option<Vec<ast::Statement>>) -> bool {
    /// Replaces the placeholder found directly in `list`, or inside a nested `if` / `try` of it.
    fn in_list(list: &mut Vec<ast::Statement>, body: &mut Option<Vec<ast::Statement>>) -> bool {
        if let Some(at) = list.iter().position(is_placeholder) {
            if let Some(statements) = body.take() {
                list.splice(at..=at, statements);
            }
            return true;
        }
        list.iter_mut().any(|s| splice_body(s, body))
    }
    match &mut statement.kind {
        ast::StatementKind::If { then_branch, else_branch, .. } => {
            in_list(then_branch, body) || else_branch.as_mut().is_some_and(|e| in_list(e, body))
        }
        ast::StatementKind::TryCatch { try_branch, .. } => in_list(try_branch, body),
        _ => false,
    }
}

/// True for the generated `__bxBody();` statement that marks where the program body goes.
fn is_placeholder(statement: &ast::Statement) -> bool {
    matches!(&statement.kind, ast::StatementKind::Expression(expr) if format!("{expr:?}").contains("__bxBody"))
}

/// A script-level `var x = 1` is a global, but inside the guarded block it would become a block local that
/// functions and hooks outside the block cannot see. Top-level declarations become plain assignments,
/// which stay global at any depth.
fn keep_script_variables_global(statements: Vec<ast::Statement>) -> Vec<ast::Statement> {
    statements
        .into_iter()
        .map(|mut statement| {
            if let ast::StatementKind::VariableDecl { name, value } = statement.kind.clone() {
                let line = value.line;
                statement.kind = ast::StatementKind::Expression(ast::Expression {
                    kind: ast::ExpressionKind::Assignment {
                        target: ast::AssignmentTarget::Identifier(name),
                        value: Box::new(value),
                    },
                    line,
                    span: None,
                    incomplete: false,
                });
            }
            statement
        })
        .collect()
}
