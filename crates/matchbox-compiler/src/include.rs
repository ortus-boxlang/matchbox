//! The `include` function: the BIF behind `include expr;` when the path is not a string literal
//! (a literal path is read and compiled into the program at build time).
//!
//! It lives here, with the parser and the compiler it needs, so that the CLI shares one implementation with
//! the compiler's literal include: both resolve the path with the one path resolver, [`matchbox_vm::paths`].
//! This module only runs what the resolver found.
//!
//! The templates a program was built with (see `matchbox_vm::templates`) are a virtual disk behind the resolver
//! too, and a packed template runs as the build compiled it.
//!
//! The program's `resources/` are a virtual disk behind the resolver: a path that resolves to nothing on disk
//! but names a resource (`resourceRead`) is read from there. It never changes the resolver's order.
use crate::compiler::Compiler;
use crate::parser;
use matchbox_vm::resources;
use matchbox_vm::types::{BxValue, BxVM};
use matchbox_vm::vm::chunk::Chunk;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// How many compiled templates [`COMPILED`] keeps before it starts over.
const COMPILED_LIMIT: usize = 512;

thread_local! {
    /// Each template compiled by `include`, by its path, with the text it was compiled from. An app includes the
    /// same templates again and again (a view on each frame), so the file is still read every time, but parsed and
    /// compiled only when its text changed.
    static COMPILED: RefCell<HashMap<String, (String, Chunk)>> = RefCell::new(HashMap::new());
}

/// The compiled `source` of the template at `source_path`, from [`COMPILED`] when the text is the same.
///
/// # Errors
/// Fails when the template cannot be parsed or compiled.
fn compiled_template(source: String, source_path: &str) -> Result<Chunk, String> {
    let cached = COMPILED.with(|compiled| {
        compiled
            .borrow()
            .get(source_path)
            .filter(|(text, _)| *text == source)
            .map(|(_, chunk)| chunk.clone_without_runtime_caches())
    });
    if let Some(chunk) = cached {
        return Ok(chunk);
    }
    let ast = if source_path.ends_with(".bxm") { parser::parse_bxm(&source, Some(source_path)) } else { parser::parse(&source, Some(source_path)) }
        .map_err(|e| format!("Parse error in include {source_path}: {e}"))?;
    let chunk = Compiler::new(source_path)
        .compile_template(&ast, &source)
        .map_err(|e| format!("Compile error in include {source_path}: {e}"))?;
    let fresh = chunk.clone_without_runtime_caches();
    COMPILED.with(|compiled| {
        let mut compiled = compiled.borrow_mut();
        if compiled.len() >= COMPILED_LIMIT && !compiled.contains_key(source_path) {
            compiled.clear();
        }
        compiled.insert(source_path.to_string(), (source, chunk));
    });
    Ok(fresh)
}

/// `include path;` at run time: resolves the path, then runs a template in the calling task or writes any other
/// file to the output.
///
/// # Errors
/// Fails when nothing is found, or when the file cannot be read, parsed or compiled.
pub fn include_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    include_template(vm, args, true)
}

/// `__bxIncludeTemplate( path )`: BoxLang's `includeTemplate( path, externalOnly, forceRelative = false )`. The
/// scheduler runs the template of a task with it, because a task's `path` and `file` name a place on disk.
///
/// # Errors
/// As [`include_bif`].
pub fn include_disk_template_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    include_template(vm, args, false)
}

/// Resolves and runs the include named by `args[0]`.
fn include_template(vm: &mut dyn BxVM, args: &[BxValue], force_relative: bool) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("include() expects 1 argument".to_string());
    }
    let include_path = vm.to_string(args[0]);

    // The resource a resolved path stands for is its path under the root mapping (or the working folder), or
    // under the folder of the including file.
    let root = matchbox_vm::templates::root_folder(&vm.path_mappings());
    let run_root = root.clone();
    let packed = move |path: &Path| matchbox_vm::templates::packed_template(path, &run_root);
    let template_dir = vm.current_chunk().and_then(|c| Path::new(c.borrow().filename()).parent().map(Path::to_path_buf));
    let resource_key = move |path: &Path| -> Option<String> {
        [Some(root.as_path()), template_dir.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|base| path.strip_prefix(base).ok())
            .map(|rest| rest.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"))
            // A file counts; so does a broken resource set, so the read below reports it rather than "not found".
            .filter(|key| match resources::info(key) {
                Ok(entry) => !entry.is_dir,
                Err(_) => resources::exists(key).is_err(),
            })
    };
    let target = matchbox_vm::paths::resolve_include_for_vm(vm, &include_path, force_relative, &|p| packed(p).is_some() || resource_key(p).is_some())?;
    // A template the program was built with (a `.bxb` packs them) runs as it was compiled then.
    if let Some(chunk) = target.is_template.then(|| packed(&target.path)).flatten() {
        vm.run_template(chunk)?;
        return Ok(BxValue::new_null());
    }

    let on_disk = target.path.exists();
    let (source, source_path) = if on_disk {
        let text = fs::read_to_string(&target.path).map_err(|e| format!("Failed to read include file {}: {e}", target.path.display()))?;
        (text, target.path.to_string_lossy().to_string())
    } else {
        let key = resource_key(&target.path).ok_or_else(|| format!("Include file not found: {}", target.path.display()))?;
        let bytes = resources::read(&key)?;
        (String::from_utf8(bytes).map_err(|_| format!("Include resource {key} is not UTF-8 text"))?, format!("resources/{key}"))
    };
    if !target.is_template {
        vm.write_output(&source);
        return Ok(BxValue::new_null());
    }

    let chunk = compiled_template(source, &source_path)?;

    // Run in the calling task and the caller's scopes, so the template finishes before `include` returns.
    vm.run_template(chunk)?;
    Ok(BxValue::new_null())
}
