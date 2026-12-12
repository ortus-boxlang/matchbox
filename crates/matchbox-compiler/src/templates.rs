//! Build time compilation of the templates a native program carries.
//!
//! A native program has no parser or compiler, so a native build compiles every `.bxm`, `.bxs` and `.bx` file under
//! the entry script's folder and under the program's non-root mappings, and packs the chunks
//! ([`matchbox_vm::templates::Templates`]). `include` finds them through the one path resolver
//! (`matchbox_vm::paths`); see `matchbox_vm::templates` for how a template is keyed.

use crate::compiler::{self, Compiler, DependencyTracker};
use crate::mappings::Mapping;
use crate::parser;
use anyhow::{Context, Result};
use matchbox_vm::paths::PathMapping;
use matchbox_vm::templates::{key_for, TemplateRoot, Templates};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The packed templates of a build, and what the tree shaker must keep for them.
pub struct CompiledTemplates {
    /// The chunks to pack into the program.
    pub templates: Templates,
    /// The prelude functions the templates (and the classes they load) use. The program's own code does not
    /// mention them, so without these the tree shaker would remove them.
    pub keep_symbols: Vec<String>,
}

/// Folders a build never looks into for templates.
const SKIPPED_FOLDERS: [&str; 2] = ["node_modules", "target"];

/// Compiles the templates for a native build of `entry_script`.
///
/// A file that does not parse or compile is reported on stderr and left out: an `include` of it fails when the
/// program runs, as an include of a missing file does.
///
/// # Errors
/// Fails when a folder or file cannot be read.
pub fn compile_dir(entry_script: &Path, mappings: &[Mapping], runtime_module_classes: bool) -> Result<CompiledTemplates> {
    let entry_script = matchbox_vm::paths::normalize(entry_script);
    let entry_folder = entry_script.parent().unwrap_or_else(|| Path::new("."));
    let vm_mappings: Vec<PathMapping> = mappings.iter().map(|m| PathMapping::new(&m.name, m.path.clone(), m.external)).collect();
    // `/` is what it is in a program run from source: the `/` mapping, or the working folder. The entry folder is
    // only where the templates are looked for, so the keys do not depend on where the entry script lives.
    let root_folder = matchbox_vm::paths::normalize(&matchbox_vm::templates::root_folder(&vm_mappings));
    let roots = Templates::roots_for(&root_folder, &vm_mappings);

    let mut files = BTreeSet::new();
    let search = std::iter::once(entry_folder).chain(roots.iter().filter(|r| r.name != "/").map(|r| r.folder.as_path()));
    for folder in search {
        if folder.is_dir() {
            walk(folder, &mut files)?;
        }
    }
    files.remove(&entry_script);

    let _cache = compiler::CacheScope::open();
    compiler::clear_loaded_sources();
    let mut out = Templates { roots: roots.clone(), ..Templates::default() };
    let mut tracker = DependencyTracker::new();
    for path in files {
        let key = key_for(&roots, &path);
        match compile_one(&path, &key, runtime_module_classes) {
            Ok((chunk, ast)) => {
                tracker.track_statements(&ast);
                // A class is not a template: it is never an `include` target, and the program already
                // carries one shared copy of each class it uses. Packing it too would store it again,
                // together with a copy of every class it mentions.
                if !declares_class(&ast) {
                    out.chunks.insert(key, chunk);
                }
            }
            Err(error) => eprintln!("warning: template {} is not compiled into the program: {error}", path.display()),
        }
    }
    for loaded in compiler::take_loaded_sources() {
        tracker.track_statements(&loaded);
    }
    Ok(CompiledTemplates { templates: out, keep_symbols: tracker.used_symbols.into_iter().collect() })
}

/// Compiles the template at `path`. The chunk is named by `key`, so a relative include inside it resolves from the
/// key at run time, while the build still reads the files next to `path`.
fn compile_one(path: &Path, key: &str, runtime_module_classes: bool) -> Result<(matchbox_vm::Chunk, Vec<crate::ast::Statement>)> {
    let source = fs::read_to_string(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let name = path.to_string_lossy();
    let ast = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("bxm")) {
        parser::parse_bxm(&source, Some(&name))
    } else {
        parser::parse(&source, Some(&name))
    }
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut compiler = Compiler::new(key);
    compiler.runtime_module_classes = runtime_module_classes;
    compiler.source_dir = path.parent().map(Path::to_path_buf);
    compiler.root_dir = compiler.source_dir.clone();
    let mut chunk = compiler.compile(&ast, &source).map_err(|e| anyhow::anyhow!("{e}"))?;
    chunk.strip_source();
    Ok((chunk, ast))
}

/// Whether `ast` declares a class or an interface, so the file is a class and not a template.
fn declares_class(ast: &[crate::ast::Statement]) -> bool {
    ast.iter().any(|stmt| matches!(stmt.kind, crate::ast::StatementKind::ClassDecl { .. } | crate::ast::StatementKind::InterfaceDecl { .. }))
}

/// Adds the template files under `dir` to `files`.
fn walk(dir: &Path, files: &mut BTreeSet<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("Cannot list {}", dir.display()))? {
        let path = entry?.path();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if path.is_dir() {
            if !name.starts_with('.') && !SKIPPED_FOLDERS.contains(&name.as_str()) {
                walk(&path, files)?;
            }
        } else if path.extension().is_some_and(|e| ["bxm", "bxs", "bx"].iter().any(|t| e.eq_ignore_ascii_case(t))) {
            files.insert(matchbox_vm::paths::normalize(&path));
        }
    }
    Ok(())
}
