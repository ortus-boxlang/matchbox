//! Build time compilation of the templates a native program carries.
//!
//! A native program has no parser or compiler, so a native build compiles every `.bxm`, `.bxs` and `.bx` file under
//! the entry script's folder and under the program's non-root mappings, and packs the chunks
//! ([`matchbox_vm::templates::Templates`], see [`compile_dir`]). A module bundle carries the templates of its module
//! the same way ([`compile_module`]). `include` finds them through the one path resolver
//! (`matchbox_vm::paths`); see `matchbox_vm::templates` for how a template is keyed.
//!
//! What is packed is only what the build compiled: raw files are never packed (a file a program reads at run time
//! goes in `--resources`). The build cannot tell which templates a program includes (`include name;` names them while
//! it runs), so it packs every one it finds and says so in a [`TemplateReport`]. A folder's `box.json` can leave
//! paths out with its `ignore` list, see [`IgnoreRules`].

use crate::compiler::{self, Compiler, DependencyTracker};
use crate::mappings::Mapping;
use crate::parser;
use anyhow::{Context, Result};
use matchbox_vm::paths::PathMapping;
use matchbox_vm::templates::{key_for, TemplateRoot, Templates};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// The packed templates of a build, and what the tree shaker must keep for them.
pub struct CompiledTemplates {
    /// The chunks to pack into the program.
    pub templates: Templates,
    /// The prelude functions the templates (and the classes they load) use. The program's own code does not
    /// mention them, so without these the tree shaker would remove them.
    pub keep_symbols: Vec<String>,
    /// What the build found, for the build's own report.
    pub report: TemplateReport,
}

/// What a build found while it compiled templates: the caller prints it (see `--verbose`).
#[derive(Debug, Default)]
pub struct TemplateReport {
    /// The folders searched, in the order they were walked, with how many templates each gave.
    pub roots: Vec<RootReport>,
    /// Class files found next to the templates. They are compiled into the program once, as classes, and are not
    /// packed as templates.
    pub classes: usize,
    /// Templates that did not compile: they are not in the program and their `include` fails when it runs.
    pub failed: Vec<FailedTemplate>,
    /// Folders and files the `ignore` list of a `box.json` left out.
    pub ignored: Vec<PathBuf>,
}

/// A folder a build searched for templates.
#[derive(Debug)]
pub struct RootReport {
    /// The folder on the machine that builds.
    pub folder: PathBuf,
    /// `entry folder`, or the name of the mapping (`/lib/`).
    pub label: String,
    /// The templates packed from it.
    pub templates: usize,
}

/// A template that did not compile.
#[derive(Debug)]
pub struct FailedTemplate {
    /// The file.
    pub path: PathBuf,
    /// The parser's or compiler's message.
    pub error: String,
}

/// The paths a `box.json` leaves out of a build, from its `ignore` list (the CommandBox packaging convention).
///
/// Each entry is a gitignore-style glob matched against the path relative to the folder holding the `box.json`: a
/// name with no `/` matches at any depth (`views`, `*.draft.bxm`), a leading `/` anchors it to that folder
/// (`/views`), a trailing `/` matches folders only (`views/`), and `**` crosses folders. A match on a folder leaves
/// out everything in it. Negated entries (`!x`) are not supported and are an error, so no entry silently does
/// something else than it says.
#[derive(Debug)]
pub struct IgnoreRules {
    /// The folder the entries are relative to.
    base: PathBuf,
    /// Entries that match files and folders.
    any: GlobSet,
    /// Entries with a trailing `/`: they match folders only.
    dirs: GlobSet,
}

impl IgnoreRules {
    /// The rules of `folder/box.json`; no rules when it has no file or no `ignore` list.
    ///
    /// # Errors
    /// Fails when `box.json` is not JSON, `ignore` is not a list of strings, or an entry is negated or not a glob.
    pub fn read(folder: &Path) -> Result<Self> {
        let none = Self { base: folder.to_path_buf(), any: GlobSet::empty(), dirs: GlobSet::empty() };
        let file = folder.join("box.json");
        let Ok(text) = fs::read_to_string(&file) else { return Ok(none) };
        let json: serde_json::Value = serde_json::from_str(&text).with_context(|| format!("Cannot read {}", file.display()))?;
        let Some(entries) = json.get("ignore") else { return Ok(none) };
        let entries = entries
            .as_array()
            .and_then(|list| list.iter().map(|entry| entry.as_str()).collect::<Option<Vec<_>>>())
            .with_context(|| format!("`ignore` in {} must be a list of strings", file.display()))?;
        Self::from_entries(folder, &entries).with_context(|| format!("Bad `ignore` in {}", file.display()))
    }

    /// The rules for `entries`, relative to `base`.
    ///
    /// # Errors
    /// Fails when an entry is negated (`!x`) or is not a valid glob.
    pub fn from_entries(base: &Path, entries: &[&str]) -> Result<Self> {
        let (mut any, mut dirs) = (GlobSetBuilder::new(), GlobSetBuilder::new());
        for entry in entries.iter().map(|e| e.trim()).filter(|e| !e.is_empty() && !e.starts_with('#')) {
            if entry.starts_with('!') {
                anyhow::bail!("`{entry}`: negated entries are not supported");
            }
            let (entry, dirs_only) = entry.strip_suffix('/').map_or((entry, false), |e| (e, true));
            let glob = match entry.strip_prefix('/') {
                Some(anchored) => anchored.to_string(),
                None if entry.contains('/') => entry.to_string(),
                None => format!("**/{entry}"),
            };
            let glob = GlobBuilder::new(&glob).literal_separator(true).build().with_context(|| format!("`{entry}` is not a glob"))?;
            if dirs_only { dirs.add(glob) } else { any.add(glob) };
        }
        Ok(Self { base: base.to_path_buf(), any: any.build()?, dirs: dirs.build()? })
    }

    /// Whether `path` (a file, or a folder when `is_dir`) is left out. A path outside the base is never left out.
    #[must_use]
    pub fn leaves_out(&self, path: &Path, is_dir: bool) -> bool {
        let Ok(rel) = path.strip_prefix(&self.base) else { return false };
        let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        self.any.is_match(&rel) || (is_dir && self.dirs.is_match(&rel))
    }
}

/// Folders a build never looks into for templates (hidden folders are skipped too).
const SKIPPED_FOLDERS: [&str; 2] = ["node_modules", "target"];

/// Compiles the templates for a native build of `entry_script`.
///
/// A file that does not parse or compile is left out and listed in the report's `failed`: an `include` of it fails
/// when the program runs, as an include of a missing file does. Nothing is printed here; the caller reports.
///
/// # Errors
/// Fails when a folder or file cannot be read, or a `box.json` `ignore` list is bad.
pub fn compile_dir(entry_script: &Path, mappings: &[Mapping], runtime_module_classes: bool) -> Result<CompiledTemplates> {
    let entry_script = matchbox_vm::paths::normalize(entry_script);
    let entry_folder = entry_script.parent().unwrap_or_else(|| Path::new("."));
    let vm_mappings: Vec<PathMapping> = mappings.iter().map(|m| PathMapping::new(&m.name, m.path.clone(), m.external)).collect();
    // `/` is what it is in a program run from source: the `/` mapping, or the working folder. The entry folder is
    // only where the templates are looked for, so the keys do not depend on where the entry script lives.
    let root_folder = matchbox_vm::paths::normalize(&matchbox_vm::templates::root_folder(&vm_mappings));
    let roots = Templates::roots_for(&root_folder, &vm_mappings);
    let search: Vec<(PathBuf, String)> = std::iter::once((entry_folder.to_path_buf(), "entry folder".to_string()))
        .chain(roots.iter().filter(|r| r.name != "/").map(|r| (r.folder.clone(), r.name.clone())))
        .collect();
    let mut compiled = compile_found(&search, &roots, &[], Some(&entry_script), runtime_module_classes)?;
    compiled.templates.roots = roots;
    Ok(compiled)
}

/// The folders at the top of a module that hold no templates of its own: compiled BIFs, nested modules, the
/// `resources/` it reads as files, and build output.
const MODULE_SKIPPED_FOLDERS: [&str; 6] = ["bifs", "modules", "resources", "build", "dist", "target"];

/// Compiles the templates of the module `name` in `folder` for a module bundle.
///
/// A bundle has no folder: its files live under `/bxModules/<name>/`, the module's mapping, so a template is keyed
/// `/bxModules/<name>/<path in the module>` and carries no path of the machine that built it. The module's
/// `box.json` `ignore` list leaves files out.
///
/// # Errors
/// Fails when a folder or file cannot be read, the `ignore` list is bad, or a template does not compile (the
/// report says which; a module ships no template that cannot run).
pub fn compile_module(folder: &Path, name: &str) -> Result<CompiledTemplates> {
    let folder = matchbox_vm::paths::normalize(folder);
    let roots = [TemplateRoot { name: format!("/bxModules/{name}/"), folder: folder.clone() }];
    let compiled = compile_found(&[(folder, format!("module {name}"))], &roots, &MODULE_SKIPPED_FOLDERS, None, true)?;
    if let Some(failed) = compiled.report.failed.first() {
        anyhow::bail!(
            "Cannot compile module template {}: {} (leave it out with `ignore` in the module's box.json)",
            failed.path.display(),
            failed.error
        );
    }
    Ok(compiled)
}

/// Compiles the templates found in the `search` folders (folder and label), keyed under `roots`. `skip` names
/// folders at the top of a searched folder that are not walked, and `entry_script` is never packed.
fn compile_found(
    search: &[(PathBuf, String)],
    roots: &[TemplateRoot],
    skip: &[&str],
    entry_script: Option<&Path>,
    runtime_module_classes: bool,
) -> Result<CompiledTemplates> {
    let mut report = TemplateReport::default();
    // The first folder to find a file owns it, so a mapping inside the entry folder does not count it twice.
    let mut files = BTreeSet::new();
    let mut origin: BTreeMap<PathBuf, usize> = BTreeMap::new();
    for (folder, label) in search {
        if !folder.is_dir() {
            continue;
        }
        let mut found = BTreeSet::new();
        walk(folder, &IgnoreRules::read(folder)?, &mut found, &mut report.ignored)?;
        found.retain(|file| {
            let top = file.strip_prefix(folder).ok().and_then(|rest| rest.components().next()).map(|c| c.as_os_str().to_string_lossy().into_owned());
            !top.is_some_and(|top| file.parent() != Some(folder.as_path()) && skip.contains(&top.as_str()))
        });
        let index = report.roots.len();
        for file in found {
            if files.insert(file.clone()) {
                origin.insert(file, index);
            }
        }
        report.roots.push(RootReport { folder: folder.clone(), label: label.clone(), templates: 0 });
    }
    if let Some(entry_script) = entry_script {
        files.remove(entry_script);
    }

    let _cache = compiler::CacheScope::open();
    compiler::clear_loaded_sources();
    let mut out = Templates::default();
    let mut tracker = DependencyTracker::new();
    for path in files {
        let key = key_for(roots, &path);
        match compile_one(&path, &key, runtime_module_classes) {
            Ok((chunk, ast)) => {
                tracker.track_statements(&ast);
                // A class is not a template: it is never an `include` target, and the program already
                // carries one shared copy of each class it uses. Packing it too would store it again,
                // together with a copy of every class it mentions.
                if declares_class(&ast) {
                    report.classes += 1;
                } else {
                    out.chunks.insert(key, chunk);
                    if let Some(root) = origin.get(&path).and_then(|i| report.roots.get_mut(*i)) {
                        root.templates += 1;
                    }
                }
            }
            Err(error) => report.failed.push(FailedTemplate { path, error: error.to_string() }),
        }
    }
    for loaded in compiler::take_loaded_sources() {
        tracker.track_statements(&loaded);
    }
    Ok(CompiledTemplates { templates: out, keep_symbols: tracker.used_symbols.into_iter().collect(), report })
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
    // A class file is compiled only to check it and to find what it uses; it is not packed.
    let compiled = if declares_class(&ast) { compiler.compile(&ast, &source) } else { compiler.compile_template(&ast, &source) };
    let mut chunk = compiled.map_err(|e| anyhow::anyhow!("{e}"))?;
    chunk.strip_source();
    Ok((chunk, ast))
}

/// Whether `ast` declares a class or an interface, so the file is a class and not a template.
fn declares_class(ast: &[crate::ast::Statement]) -> bool {
    ast.iter().any(|stmt| matches!(stmt.kind, crate::ast::StatementKind::ClassDecl { .. } | crate::ast::StatementKind::InterfaceDecl { .. }))
}

/// Adds the template files under `dir` to `files`, and what `rules` left out to `ignored`.
fn walk(dir: &Path, rules: &IgnoreRules, files: &mut BTreeSet<PathBuf>, ignored: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("Cannot list {}", dir.display()))? {
        let path = entry?.path();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let is_dir = path.is_dir();
        if is_dir && (name.starts_with('.') || SKIPPED_FOLDERS.contains(&name.as_str())) {
            continue;
        }
        if rules.leaves_out(&path, is_dir) {
            ignored.push(path);
        } else if is_dir {
            walk(&path, rules, files, ignored)?;
        } else if path.extension().is_some_and(|e| ["bxm", "bxs", "bx"].iter().any(|t| e.eq_ignore_ascii_case(t))) {
            files.insert(matchbox_vm::paths::normalize(&path));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(entries: &[&str]) -> IgnoreRules {
        IgnoreRules::from_entries(Path::new("/app"), entries).unwrap()
    }

    #[test]
    fn a_name_matches_at_any_depth_and_a_leading_slash_anchors_it() {
        let r = rules(&["views", "/docs", "*.draft.bxm"]);
        assert!(r.leaves_out(Path::new("/app/views"), true));
        assert!(r.leaves_out(Path::new("/app/x/views"), true));
        assert!(r.leaves_out(Path::new("/app/docs"), true));
        assert!(!r.leaves_out(Path::new("/app/x/docs"), true));
        assert!(r.leaves_out(Path::new("/app/x/a.draft.bxm"), false));
        assert!(!r.leaves_out(Path::new("/app/x/a.bxm"), false));
        assert!(!r.leaves_out(Path::new("/elsewhere/views"), true));
    }

    #[test]
    fn a_trailing_slash_matches_folders_and_an_inner_slash_anchors() {
        let r = rules(&["views/", "src/**/old.bxm"]);
        assert!(r.leaves_out(Path::new("/app/views"), true));
        assert!(!r.leaves_out(Path::new("/app/views"), false));
        assert!(r.leaves_out(Path::new("/app/src/a/b/old.bxm"), false));
        assert!(!r.leaves_out(Path::new("/app/other/src/a/old.bxm"), false));
    }

    #[test]
    fn a_negated_entry_is_an_error() {
        assert!(IgnoreRules::from_entries(Path::new("/app"), &["!views"]).unwrap_err().to_string().contains("negated"));
    }
}
