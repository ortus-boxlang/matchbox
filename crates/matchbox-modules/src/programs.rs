//! Compile module descriptors without executing them; resolve prebuilt native artifacts.
use crate::discovery::ModuleInfo;
use anyhow::{Context, Result, bail};
use matchbox_compiler::{ast::*, parser, tokenizer::{lex, TokenKind}};
use matchbox_vm::{
    Chunk,
    bundle::{Artifact, Bif, BifMember, Component, Module, ModuleClass, SharedLibrary, TARGET},
    module_bundle::ModuleBundle,
};
use serde::Deserialize;
use std::{collections::HashMap, fs, path::Path};

#[derive(Deserialize)]
struct Package {
    #[serde(default)]
    matchbox: Native,
}
#[derive(Default, Deserialize)]
struct Native {
    #[serde(default)]
    artifacts: HashMap<String, ArtifactLocation>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactLocation {
    path: Option<String>,
    url: Option<String>,
    filename: Option<String>,
    sha256: String,
    abi: u32,
    #[serde(default)]
    libraries: Vec<LibraryLocation>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LibraryLocation {
    path: Option<String>,
    url: Option<String>,
    filename: Option<String>,
    sha256: String,
}

/// What a module compile produces besides code.
#[derive(Clone, Copy)]
struct Settings {
    /// Download artifacts that are given as a URL (build time only, never at startup).
    allow_remote: bool,
    /// A published bundle: file names relative to the module and no build-machine path in it.
    publish: bool,
    /// Pack the module's `resources/` folder.
    resources: bool,
}

/// Compiles modules to embed in an app build or to run now. The documentation of their classes is left out unless
/// `keep_documentation`.
///
/// # Errors
/// Fails when a module does not compile or has no library for `target`.
pub fn prepare(modules: &[ModuleInfo], target: &str, keep_documentation: bool) -> Result<Vec<Module>> {
    let mut compiled = prepare_modules(modules, target, Settings { allow_remote: true, publish: false, resources: true })?;
    if !keep_documentation {
        compiled.iter_mut().for_each(Module::strip_documentation);
    }
    Ok(compiled)
}

/// What `matchbox --build-module` is asked to leave out of a bundle.
#[derive(Clone, Copy, Default)]
pub struct BundleOptions {
    /// Keep the documentation blocks of the classes.
    pub keep_documentation: bool,
    /// Leave out the module's `resources/` folder.
    pub no_resources: bool,
}

/// Compile a module and its nested modules into one bundle for `target`.
///
/// `modules` is the module tree from discovery. A `.bxb` bundle inside a module's `modules/` folder is
/// merged in as a nested module of it. The documentation of the classes is left out unless
/// `options.keep_documentation`.
///
/// # Errors
/// Returns an error when a module needs native source compilation, has no prebuilt library for `target`,
/// does not compile, or when a nested bundle cannot be read or repeats a module name.
pub fn build_bundle(modules: &[ModuleInfo], target: &str, options: BundleOptions) -> Result<ModuleBundle> {
    if let Some(module) = modules.iter().find(|module| module.has_native) {
        bail!("Module {} is source-only native: build its native library first so box.json lists it under matchbox.artifacts", module.name);
    }
    set_mappings(modules);
    let mut compiled = prepare_modules(modules, target, Settings { allow_remote: false, publish: true, resources: !options.no_resources })?;
    // A bundle inside a module's modules/ folder is a prebuilt nested module.
    for info in modules {
        for file in bundle_files(&info.path.join("modules"))? {
            let nested = ModuleBundle::from_bytes(&fs::read(&file)?).with_context(|| format!("Cannot load module bundle {}", file.display()))?;
            let root = nested.modules.first().map(|m| m.name.clone()).with_context(|| format!("Module bundle {} is empty", file.display()))?;
            let parent = compiled.iter_mut().find(|module| module.name == info.name).context("Module missing from its own bundle")?;
            parent.nested_modules.push(root.clone());
            let mut nested = nested.modules;
            nested[0].parent_module = Some(info.name.clone());
            compiled.extend(nested);
        }
    }
    let mut compiled = matchbox_vm::module_bundle::order_modules(compiled)?;
    // The root module comes first, then its nested modules, parents before children.
    compiled.reverse();
    if !options.keep_documentation {
        compiled.iter_mut().for_each(Module::strip_documentation);
    }
    Ok(ModuleBundle::new(compiled))
}

/// The `.bxb` files directly inside `directory`, in file name order. A missing folder has none.
fn bundle_files(directory: &Path) -> Result<Vec<std::path::PathBuf>> {
    let Ok(entries) = fs::read_dir(directory) else { return Ok(Vec::new()) };
    let mut files: Vec<_> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_file() && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("bxb")))
        .collect();
    files.sort();
    Ok(files)
}

/// Files outside `resources/` that a bundle leaves out although they are not code (`.bx`, `.bxs`, `.bxm`, which
/// it compiles), for the build warning.
///
/// # Errors
/// Returns an error when a folder cannot be listed.
pub fn left_out_files(root: &Path) -> Result<Vec<String>> {
    fn visit(root: &Path, directory: &Path, ancestors: &mut Vec<std::path::PathBuf>, out: &mut Vec<String>) -> Result<()> {
        if !enter(directory, ancestors)? {
            return Ok(());
        }
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let top = directory == root;
            if name.starts_with('.') || (top && matches!(name.as_str(), "resources" | "modules" | "bifs" | "build" | "dist" | "target" | "native" | "matchbox")) {
                continue;
            }
            if is_dir_following_links(&path) {
                visit(root, &path, ancestors, out)?;
                continue;
            }
            let lower = name.to_lowercase();
            let code = path.extension().is_some_and(|e| e == "bx" || e == "bxs" || e == "bxm");
            let doc = lower == "box.json" || lower.starts_with("readme") || lower.starts_with("license") || lower.starts_with("changelog") || lower.ends_with(".md");
            if !code && !doc {
                out.push(path.strip_prefix(root)?.to_string_lossy().replace('\\', "/"));
            }
        }
        ancestors.pop();
        Ok(())
    }
    let mut files = Vec::new();
    visit(root, root, &mut Vec::new(), &mut files)?;
    files.sort();
    Ok(files)
}

/// Whether `path` is a folder or a symbolic link to one. A link that points nowhere is not.
fn is_dir_following_links(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Starts a visit of `directory` in a walk that follows symbolic links: pushes its real path on `ancestors`
/// and answers `true`, or answers `false` when a link leads back into a folder the walk is already inside
/// (a loop), so the caller skips it. The caller pops `ancestors` after the visit.
///
/// # Errors
/// Returns an error when the folder's real path cannot be read.
fn enter(directory: &Path, ancestors: &mut Vec<std::path::PathBuf>) -> Result<bool> {
    let real = directory.canonicalize().with_context(|| format!("Cannot read {}", directory.display()))?;
    if ancestors.contains(&real) {
        return Ok(false);
    }
    ancestors.push(real);
    Ok(true)
}

/// Compiles module classes may import by `/bxModules/<name>`; point those mappings at the module folders.
fn set_mappings(modules: &[ModuleInfo]) {
    matchbox_compiler::mappings::set_mappings(modules.iter().map(|module| {
        matchbox_compiler::mappings::Mapping::new(&format!("/bxModules/{}", module.name), &module.path, false)
    }).collect());
}

/// The name part of every internal global a module compiles to: its lowercase name with each character
/// other than a letter or digit written as `_` and two hex digits. A module name is unique in an app
/// (as in BoxLang), so two separately built bundles never share a global, and the escape is reversible
/// so two different names never share one either.
fn internal_id(name: &str) -> String {
    name.to_lowercase().chars().fold(String::new(), |mut id, c| {
        if c.is_ascii_alphanumeric() {
            id.push(c);
        } else {
            id.push_str(&format!("_{:02x}", u32::from(c)));
        }
        id
    })
}
/// Installed runtime packages must contain their native bytes, never fetch them at startup.
pub fn prepare_installed(modules: &[ModuleInfo], target: &str) -> Result<Vec<Module>> {
    if modules.iter().any(|module| module.has_native) {
        bail!("Source-only native modules cannot load at runtime; install a package with prebuilt artifacts");
    }
    // Webroot and routed workers compile installed descriptors on their owning thread.
    set_mappings(modules);
    prepare_modules(modules, target, Settings { allow_remote: false, publish: false, resources: true })
}
/// Installed source modules plus the compiled `.bxb` bundles in `home/modules`, in load order.
///
/// A source module wins over a bundle of the same name.
///
/// # Errors
/// Returns the errors of [`prepare_installed`] and of reading the bundles.
pub fn prepare_installed_with_bundles(modules: &[ModuleInfo], home: Option<&Path>, target: &str) -> Result<Vec<Module>> {
    let mut prepared = prepare_installed(modules, target)?;
    if let Some(home) = home {
        let bundles = matchbox_vm::module_bundle::read_home(&home.join("modules"), &prepared)?;
        if !bundles.is_empty() {
            prepared.extend(bundles);
            prepared = matchbox_vm::module_bundle::order_modules(prepared)?;
        }
    }
    Ok(prepared)
}
fn prepare_modules(modules: &[ModuleInfo], target: &str, settings: Settings) -> Result<Vec<Module>> {
    modules
        .iter()
        .map(|module| {
            let id = internal_id(&module.name);
            // A bundle has no folder: its files are named under the module's mapping, `/bxModules/<name>/`, not from
            // the build machine, so a relative include in them resolves to a template the bundle carries.
            let file_name = |relative: &str, absolute: &Path| -> String {
                if settings.publish { format!("/bxModules/{}/{relative}", module.name) } else { absolute.to_string_lossy().into_owned() }
            };
            // A module built into a program has its templates packed by the program's build.
            let templates = if settings.publish {
                Some(matchbox_compiler::templates::compile_module(&module.path, &module.name)?)
            } else {
                None
            };
            let source = fs::read_to_string(module.path.join("ModuleConfig.bx"))?;
            let class = format!("__mb_config_{id}");
            let instance = format!("__mb_module_{id}");
            let mut ast = parser::parse(&source, Some("ModuleConfig.bx"))?;
            rename_class(&mut ast, &class)?;
            // Both named and anonymous descriptor classes are supported.
            ast.extend(parser::parse(
                &format!("{instance} = new {class}();"),
                None,
            )?);
            // The descriptor runs when the module loads, so it carries the prelude functions its templates use.
            let descriptor = compile(
                &ast,
                &source,
                &file_name("ModuleConfig.bx", &module.path.join("ModuleConfig.bx")),
                modules,
                templates.as_ref().map(|t| t.keep_symbols.clone()).unwrap_or_default(),
            )?;
            let mut bifs_ast = Vec::new();
            let mut bif_registrations = Vec::new();
            for (bif_index, (name, source)) in module.bif_classes.iter().enumerate() {
                let class = format!("__mb_bif_{id}__{bif_index}");
                let instance = format!("__mb_bif_instance_{id}__{bif_index}");
                let mut ast = parser::parse(source, Some(name))?;
                let function = format!("__mb_bif_function_{id}__{bif_index}");
                let (aliases, members) = bif_annotations(&ast, name)?;
                bif_registrations.push(Bif {
                    instance: instance.clone(),
                    function: function.clone(),
                    aliases,
                    members,
                });
                rename_class(&mut ast, &class)?;
                ast.iter()
                    .find_map(|s| {
                        let StatementKind::ClassDecl { members, .. } = &s.kind else {
                            return None;
                        };
                        members.iter().find_map(|m| {
                            let ClassMember::Statement(s) = m else {
                                return None;
                            };
                            let StatementKind::FunctionDecl { name, .. } = &s.kind else {
                                return None;
                            };
                            name.eq_ignore_ascii_case("invoke").then_some(())
                        })
                    })
                    .with_context(|| format!("Module {} BIF {name} needs invoke()", module.name))?;
                ast.extend(parser::parse(
                    &format!("{instance} = new {class}(); {function} = {instance}.invoke;"),
                    None,
                )?);
                bifs_ast.extend(ast);
            }
            for source in &module.bif_sources {
                bifs_ast.extend(parser::parse(source, None)?);
            }
            let bifs = compile(
                &bifs_ast,
                "",
                &file_name("bifs/module-bifs.bx", &module.path.join("bifs/module-bifs.bx")),
                modules,
                Vec::new(),
            )?;
            let mut classes = Vec::new();
            let mut components = Vec::new();
            for (class_index, file) in class_files(&module.path)?.into_iter().enumerate() {
                let relative = file.strip_prefix(&module.path)?;
                let name = relative.with_extension("").to_string_lossy().replace(['/', '\\'], ".");
                let global = format!("__mb_class_{id}__{class_index}");
                let display = file_name(&relative.to_string_lossy().replace('\\', "/"), &file);
                let source = fs::read_to_string(&file)?;
                if file.extension().is_some_and(|extension| extension == "bxs") {
                    // ponytail: conservative lexer filter; ambiguous scripts still parse.
                    // Use parser-level declaration discovery if further exclusions are needed.
                    let lexed = lex(&source);
                    let tokens = lexed.tokens();
                    let has_class = tokens.iter().enumerate().any(|(i, token)| {
                        if token.kind != TokenKind::Class { return false; }
                        let previous = i.checked_sub(1).map(|p| tokens[p].kind);
                        let member = matches!(previous, Some(TokenKind::Dot | TokenKind::QuestionDot | TokenKind::ColonColon));
                        let key = matches!(previous, Some(TokenKind::LeftBrace | TokenKind::LeftBracket | TokenKind::Comma))
                            && tokens.get(i + 1).is_some_and(|next| next.kind == TokenKind::Colon);
                        !member && !key
                    });
                    if !has_class { continue; }
                }
                let mut ast = parser::parse(&source, Some(&display))?;
                if !ast.iter().any(|s| matches!(s.kind, StatementKind::ClassDecl { .. })) { continue; }
                // Loading a class must not execute surrounding script/application statements.
                ast.retain(|s| matches!(s.kind, StatementKind::Import { .. } | StatementKind::ClassDecl { .. } | StatementKind::InterfaceDecl { .. }));
                if let Some(component) = name.strip_prefix("components.").filter(|name| !name.contains('.') && file.extension().is_some_and(|extension| extension == "bx")) {
                    for feature in ["ignoreEnableOutputOnly", "autoEvaluateBodyExpressions"] {
                        if annotation_bool(&ast, feature)? { bail!("Module component {feature} is not yet supported"); }
                    }
                    components.push(Component {
                        class: global.clone(),
                        aliases: annotation_aliases(&ast, component, "BoxComponent")?,
                        allows_body: annotation_bool(&ast, "AllowsBody")?,
                        requires_body: annotation_bool(&ast, "RequiresBody")?,
                    });
                }
                // Preserve the declaring file's short self-reference after moving the
                // class to its private bundle global. Do not publish a short global alias.
                let short_name = file.file_stem().and_then(|stem| stem.to_str()).context("Invalid module class filename")?;
                ast.insert(0, Statement::new(StatementKind::Import {
                    path: global.clone(), alias: Some(short_name.to_owned()),
                }, 1));
                rename_class(&mut ast, &global)?;
                classes.push(ModuleClass {
                    path: relative.to_string_lossy().into_owned(), global,
                    chunk: compile(&ast, &source, &display, modules, Vec::new())
                        .with_context(|| format!("Cannot compile module class {}", file.display()))?,
                });
            }
            let artifact = read_artifact(&module.path, target, settings.allow_remote)?;
            let resources = module.path.join("resources");
            let resources = if settings.resources && resources.is_dir() {
                matchbox_vm::resources::collect_folder(&resources).map_err(anyhow::Error::msg)?
            } else {
                Default::default()
            };
            Ok(Module {
                name: module.name.clone(),
                path: if settings.publish { format!("/bxModules/{}", module.name) } else { module.path.to_string_lossy().into_owned() },
                dependencies: module.dependencies.clone(),
                parent_module: module.parent_module.clone(),
                nested_modules: module.nested_modules.clone(),
                instance,
                descriptor,
                bifs,
                bif_registrations,
                classes,
                components,
                settings: module.settings.clone(),
                artifact,
                resources,
                templates: templates.map(|t| t.templates).unwrap_or_default(),
            })
        })
        .collect()
}
/// The `.bx` and `.bxs` files of a module package, in path order, and the module root's
/// build folders (`ModuleConfig.bx` is included: it is instantiable like any class). Symbolic links to files and folders are followed like a normal directory walk, as long as their real
/// path stays inside the module's real root; a link that leads back into a folder being walked is skipped.
///
/// # Errors
/// Returns an error when a folder cannot be listed, or when a link leads to a file or folder outside the module.
fn class_files(root: &Path) -> Result<Vec<std::path::PathBuf>> {
    fn inside(path: &Path, real_root: &Path) -> Result<()> {
        let real = path.canonicalize().with_context(|| format!("Cannot read {}", path.display()))?;
        if !real.starts_with(real_root) {
            bail!("Module class path escapes module package: {} -> {}", path.display(), real.display());
        }
        Ok(())
    }
    fn visit(root: &Path, real_root: &Path, directory: &Path, ancestors: &mut Vec<std::path::PathBuf>, files: &mut Vec<std::path::PathBuf>) -> Result<()> {
        if !enter(directory, ancestors)? { return Ok(()); }
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            // BIFs are compiled separately; module-root build outputs are not source packages.
            let excluded_root = directory == root
                && matches!(entry.file_name().to_str(), Some("bifs" | "build" | "dist" | "target" | "modules"));
            if excluded_root || entry.file_name() == ".git" { continue; }
            if is_dir_following_links(&path) {
                inside(&path, real_root)?;
                visit(root, real_root, &path, ancestors, files)?;
            }
            else if path.extension().is_some_and(|extension| extension == "bx" || extension == "bxs") {
                inside(&path, real_root)?;
                files.push(path);
            }
        }
        ancestors.pop();
        Ok(())
    }
    let real_root = root.canonicalize().with_context(|| format!("Cannot read {}", root.display()))?;
    let mut files = Vec::new();
    visit(root, &real_root, root, &mut Vec::new(), &mut files)?;
    files.sort();
    Ok(files)
}
fn annotation_value(expression: &Expression) -> Result<serde_json::Value> {
    use serde_json::Value;
    Ok(match &expression.kind {
        ExpressionKind::Identifier(name) => Value::String(name.clone()),
        ExpressionKind::Literal(Literal::String(parts)) => Value::String(
            parts
                .iter()
                .map(|part| match part {
                    StringPart::Text(text) => Ok(text.as_str()),
                    _ => bail!("BIF annotations must be literals"),
                })
                .collect::<Result<String>>()?,
        ),
        ExpressionKind::Literal(Literal::Array(values)) => {
            Value::Array(values.iter().map(annotation_value).collect::<Result<_>>()?)
        }
        ExpressionKind::Literal(Literal::Struct(values)) => Value::Object(
            values
                .iter()
                .map(|(key, value)| {
                    let key = annotation_value(key)?;
                    Ok((
                        key.as_str()
                            .context("Annotation keys must be strings")?
                            .to_lowercase(),
                        annotation_value(value)?,
                    ))
                })
                .collect::<Result<_>>()?,
        ),
        ExpressionKind::Literal(Literal::Boolean(value)) => Value::Bool(*value),
        ExpressionKind::Literal(Literal::Number(value)) => serde_json::json!(value),
        ExpressionKind::Literal(Literal::Null) => Value::Null,
        _ => bail!("BIF annotations must be literals"),
    })
}
fn class_annotation(ast: &[Statement], key: &str) -> Result<serde_json::Value> {
    let attributes = ast.iter().find_map(|statement| match &statement.kind {
        StatementKind::ClassDecl { attributes, .. } => Some(attributes), _ => None,
    }).context("Module registration needs a class")?;
    let Some(attribute) = attributes.iter().rev().find(|a| a.name.eq_ignore_ascii_case(key)) else { return Ok(serde_json::Value::Null); };
    if attribute.args.len() > 1 {
        return Ok(serde_json::Value::Array(attribute.args.iter().map(|arg| annotation_value(&arg.value)).collect::<Result<_>>()?));
    }
    attribute.args.first().map(|arg| annotation_value(&arg.value)).unwrap_or_else(|| Ok(serde_json::Value::String(String::new())))
}
fn annotation_bool(ast: &[Statement], key: &str) -> Result<bool> {
    match class_annotation(ast, key)? {
        serde_json::Value::Null => Ok(false),
        serde_json::Value::Bool(value) => Ok(value),
        serde_json::Value::String(value) if value.is_empty() => Ok(false),
        serde_json::Value::String(value) if value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("false") => Ok(value.eq_ignore_ascii_case("true")),
        _ => bail!("{key} must be a boolean"),
    }
}
fn annotation_aliases(ast: &[Statement], name: &str, key: &str) -> Result<Vec<String>> {
    let mut aliases = match class_annotation(ast, key)? {
        serde_json::Value::String(alias) if !alias.trim().is_empty() => vec![alias],
        serde_json::Value::Array(aliases) => {
            let mut result = aliases
                .iter()
                .map(|alias| {
                    alias
                        .as_str()
                        .map(str::to_owned)
                        .with_context(|| format!("{key} aliases must be strings"))
                })
                .collect::<Result<Vec<_>>>()?;
            result.push(name.into());
            result
        }
        _ => vec![name.into()],
    };
    if aliases.iter().any(|name| name.trim().is_empty()) {
        bail!("{key} aliases cannot be empty");
    }
    let mut seen = std::collections::HashSet::new();
    aliases.retain(|name| seen.insert(name.to_lowercase()));
    Ok(aliases)
}
fn bif_annotations(ast: &[Statement], name: &str) -> Result<(Vec<String>, Vec<BifMember>)> {
    let aliases = annotation_aliases(ast, name, "BoxBIF")?;
    let mut members = Vec::new();
    let mut add_member = |type_name: &str, record: &serde_json::Value| -> Result<()> {
        let type_name = type_name.to_lowercase();
        let default_name = name.to_lowercase().replace(&type_name, "");
        let member = record
            .get("name")
            .map(|name| name.as_str().context("BoxMember name must be a string"))
            .transpose()?
            .unwrap_or(&default_name)
            .to_owned();
        let object_argument = record
            .get("objectargument")
            .map(|argument| {
                argument
                    .as_str()
                    .context("BoxMember objectArgument must be a string")
            })
            .transpose()?
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        members.push(BifMember {
            name: member,
            type_name,
            object_argument,
        });
        Ok(())
    };
    match class_annotation(ast, "boxMember")? {
        serde_json::Value::String(type_name) if type_name.trim().is_empty() => {
            bail!("BoxMember requires a type")
        }
        serde_json::Value::String(type_name) => add_member(&type_name, &serde_json::json!({}))?,
        serde_json::Value::Object(types) => {
            for (type_name, record) in types {
                if !record.is_object() {
                    bail!("BoxMember value must be a struct");
                }
                add_member(&type_name, &record)?;
            }
        }
        _ => (),
    }
    Ok((aliases, members))
}
fn rename_class(ast: &mut [Statement], name: &str) -> Result<()> {
    let mut found = false;
    for statement in ast {
        if let StatementKind::ClassDecl { name: old, .. } = &mut statement.kind {
            if found {
                bail!("Module descriptor/BIF must contain one class");
            }
            *old = name.into();
            found = true;
        }
    }
    if !found {
        bail!("Module descriptor/BIF must contain a class");
    }
    Ok(())
}
/// Compiles one module program (descriptor, BIFs or a class) with the prelude functions it uses, and those named in
/// `keep`.
///
/// # Errors
/// Fails when the code does not compile.
fn compile(
    ast: &[Statement],
    source: &str,
    filename: &str,
    modules: &[ModuleInfo],
    keep: Vec<String>,
) -> Result<Chunk> {
    matchbox_compiler::compile_with_treeshaking(
        filename,
        ast,
        source,
        keep,
        false,
        false,
        !modules.is_empty(),
        &[],
    )
}
fn read_artifact(root: &Path, target: &str, allow_remote: bool) -> Result<Option<Artifact>> {
    let package = root.join("box.json");
    if !package.exists() {
        return Ok(None);
    }
    let package: Package = serde_json::from_str(&fs::read_to_string(package)?)?;
    if package.matchbox.artifacts.is_empty() {
        return Ok(None);
    }
    let location = package
        .matchbox
        .artifacts
        .get(target)
        .with_context(|| format!("No native artifact published for {target}"))?;
    if location.abi != 1 {
        bail!("Unsupported native artifact ABI {}", location.abi);
    }
    let remote_filename = if target.contains("windows") {
        "plugin.dll"
    } else if target.contains("apple") {
        "plugin.dylib"
    } else {
        "plugin.so"
    };
    let filename = location
        .filename
        .as_deref()
        .or_else(|| location.url.as_ref().map(|_| remote_filename));
    let plugin = read_library(
        root,
        location.path.as_deref(),
        location.url.as_deref(),
        filename,
        &location.sha256,
        allow_remote,
    )?;
    let libraries = location
        .libraries
        .iter()
        .map(|library| {
            read_library(
                root,
                library.path.as_deref(),
                library.url.as_deref(),
                library.filename.as_deref(),
                &library.sha256,
                allow_remote,
            )
        })
        .collect::<Result<_>>()?;
    let artifact = Artifact {
        target: target.into(),
        abi: location.abi,
        filename: plugin.filename,
        sha256: plugin.sha256,
        bytes: plugin.bytes,
        libraries,
    };
    artifact.validate_files()?;
    Ok(Some(artifact))
}
fn read_library(
    root: &Path,
    path: Option<&str>,
    url: Option<&str>,
    filename: Option<&str>,
    sha256: &str,
    allow_remote: bool,
) -> Result<SharedLibrary> {
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        bail!("Artifact SHA-256 must be 64 lowercase hexadecimal characters");
    }
    if let Some(filename) = filename {
        matchbox_vm::bundle::validate_filename(filename)?;
    }
    let (filename, bytes) = match (path, url) {
        (Some(path), None) => {
            let packaged = root.join(path);
            // Keep a package symlink's name, not the resolved versioned filename.
            let filename = filename.map(str::to_owned).unwrap_or(
                packaged
                    .file_name()
                    .context("Artifact has no filename")?
                    .to_string_lossy()
                    .into_owned(),
            );
            matchbox_vm::bundle::validate_filename(&filename)?;
            let path = packaged.canonicalize()?;
            if !path.starts_with(root.canonicalize()?) {
                bail!("Native artifact path escapes module package");
            }
            (filename, fs::read(path)?)
        }
        (None, Some(_)) if !allow_remote => bail!("Runtime module artifacts must be packaged locally; remote downloads are not allowed at server startup"),
        (None, Some(url)) => (
            filename
                .context("Remote dependent libraries require a filename")?
                .to_owned(),
            matchbox_vm::plugins::download(url).map_err(anyhow::Error::msg)?,
        ),
        _ => bail!("Native artifact must specify exactly one of path or url"),
    };
    if sha256 != matchbox_vm::bundle::hash(&bytes) {
        bail!("Published native artifact hash does not match its bytes: {filename}");
    }
    Ok(SharedLibrary {
        filename,
        sha256: sha256.into(),
        bytes,
    })
}
pub fn output_target(target: Option<&str>) -> &str {
    match target {
        None | Some("native") => TARGET,
        Some(target) => target,
    }
}
