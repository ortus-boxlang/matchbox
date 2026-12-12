//! Compiled templates packed into a native program: a virtual disk that sits behind the path resolver.
//!
//! A native program has no parser or compiler, so the build compiles every template under the entry script's
//! folder and under the program's mappings (see `matchbox_compiler::templates`) and packs the chunks into the
//! program ([`Templates`]). [`include_bif`] resolves an `include` with the one resolver ([`crate::paths`]), in the
//! same order a program run from source uses, and only then asks the packed store whether the resolved file is
//! there. Packed templates never change the resolver's order.
//!
//! A template is stored under its **key**: the mapping name plus the rest of the path (`/app/x.bxm`), or `/` plus
//! the path under the entry folder (`/views/page.bxm`). Keys match case-insensitively, as mapping names do, and
//! keep their spelling. A packed chunk carries its key as its file name, so a relative include inside it resolves
//! from the key and never from the machine that built the program.

use crate::paths::PathMapping;
use crate::types::{BxValue, BxVM};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

/// A folder the build packed templates from and the name its templates are keyed under.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateRoot {
    /// Always starts and ends with `/`: `/` for the entry folder, a mapping's name for a mapping.
    pub name: String,
    /// The folder on the machine that built the program.
    pub folder: PathBuf,
}

/// The templates of a native program.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Templates {
    /// The folders the keys were made from.
    pub roots: Vec<TemplateRoot>,
    /// Key to compiled chunk.
    pub chunks: BTreeMap<String, crate::Chunk>,
}

impl Templates {
    /// The roots a build packs from: the entry folder as `/`, then every non-root mapping.
    #[must_use]
    pub fn roots_for(entry_folder: &Path, mappings: &[PathMapping]) -> Vec<TemplateRoot> {
        let entry = TemplateRoot { name: "/".into(), folder: entry_folder.to_path_buf() };
        let mapped = mappings.iter().filter(|m| m.name != "/").map(|m| TemplateRoot { name: m.name.clone(), folder: m.path.clone() });
        std::iter::once(entry).chain(mapped).collect()
    }
}

/// The key of `path` under `root`, or `None` when `path` is not in the root's folder.
fn key_under(root: &TemplateRoot, path: &Path) -> Option<String> {
    let rest = path.strip_prefix(&root.folder).ok()?;
    let rest = rest.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
    Some(format!("{}{rest}", root.name))
}

/// The keys `path` can have, longest folder first, so the most specific root answers first.
fn keys_for<'a>(roots: &'a [TemplateRoot], path: &'a Path) -> impl Iterator<Item = String> + 'a {
    let mut found: Vec<(usize, String)> = roots.iter().filter_map(|root| Some((root.folder.components().count(), key_under(root, path)?))).collect();
    found.sort_by_key(|(depth, _)| std::cmp::Reverse(*depth));
    found.into_iter().map(|(_, key)| key)
}

/// The key a build stores the template at `path` under, or `None` when no root holds it.
#[must_use]
pub fn key_for(roots: &[TemplateRoot], path: &Path) -> Option<String> {
    keys_for(roots, path).next()
}

/// What `include` searches: the chunks by lower case key, and the roots to turn a resolved path into a key.
struct Packed {
    roots: Vec<TemplateRoot>,
    chunks: HashMap<String, crate::Chunk>,
}

impl Packed {
    /// The chunk for `resolved`, a path the resolver produced. `run_root` is the root mapping of the running
    /// program (the working folder when it has none), where a `/x.bxm` include resolves on this machine.
    fn find(&self, resolved: &Path, run_root: &Path) -> Option<&crate::Chunk> {
        let mut roots = self.roots.clone();
        roots.push(TemplateRoot { name: "/".into(), folder: run_root.to_path_buf() });
        let direct = resolved.to_string_lossy().replace('\\', "/");
        keys_for(&roots, resolved).chain(std::iter::once(direct)).find_map(|key| self.chunks.get(&key.to_lowercase()))
    }
}

static STORE: RwLock<Option<Arc<Packed>>> = RwLock::new(None);

/// Serve these templates to [`include_bif`].
pub fn use_packed(templates: Templates) {
    let chunks = templates.chunks.into_iter().map(|(key, chunk)| (key.to_lowercase(), chunk)).collect();
    *STORE.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(Packed { roots: templates.roots, chunks }));
}

fn packed() -> Option<Arc<Packed>> {
    STORE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The folder `/` stands for in the running program: its root mapping, or the working folder.
fn run_root(mappings: &[PathMapping]) -> PathBuf {
    mappings.iter().find(|m| m.name == "/").map_or_else(|| std::env::current_dir().unwrap_or_default(), |m| m.path.clone())
}

/// `include path;` for a program with packed templates and no compiler.
///
/// The path goes through the one resolver, with the packed templates as a virtual disk behind the real one. A
/// template then runs from the packed store, in the calling task. A file that is not a template is read from disk
/// and written to the output.
///
/// # Errors
/// `Include file not found: <path>` when nothing is there, or a message saying the template was not packed.
pub fn include_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let path = args.first().map(|v| vm.to_string(*v)).ok_or("include() expects 1 argument")?;
    let root = run_root(&vm.path_mappings());
    let store = packed();
    let in_store = |candidate: &Path| store.as_ref().is_some_and(|s| s.find(candidate, &root).is_some());
    let target = crate::paths::resolve_include_for_vm(vm, &path, true, &in_store)?;
    if !target.is_template {
        let text = std::fs::read_to_string(&target.path).map_err(|e| format!("Failed to read include file {}: {e}", target.path.display()))?;
        vm.write_output(&text);
        return Ok(BxValue::new_null());
    }
    let chunk = store
        .as_ref()
        .and_then(|s| s.find(&target.path, &root))
        .ok_or_else(|| format!("Template {} is not compiled into this program: a native build packs the templates under the entry script's folder and its mappings", target.path.display()))?;
    vm.interpret_chunk_with_receiver(chunk.clone(), None)?;
    Ok(BxValue::new_null())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots() -> Vec<TemplateRoot> {
        Templates::roots_for(Path::new("/build/app"), &[PathMapping::new("/lib", "/elsewhere/lib", true), PathMapping::new("/", "/ignored", true)])
    }

    #[test]
    fn keys_are_the_root_name_and_the_rest_of_the_path() {
        let roots = roots();
        assert_eq!(key_for(&roots, Path::new("/build/app/views/page.bxm")).as_deref(), Some("/views/page.bxm"));
        assert_eq!(key_for(&roots, Path::new("/elsewhere/lib/x.bxm")).as_deref(), Some("/lib/x.bxm"));
        assert_eq!(key_for(&roots, Path::new("/nowhere/x.bxm")), None);
    }

    #[test]
    fn the_deepest_folder_names_the_key() {
        let roots = Templates::roots_for(Path::new("/build/app"), &[PathMapping::new("/lib", "/build/app/lib", true)]);
        assert_eq!(key_for(&roots, Path::new("/build/app/lib/x.bxm")).as_deref(), Some("/lib/x.bxm"));
    }

    #[test]
    fn lookup_ignores_case_and_finds_virtual_and_run_machine_paths() {
        let mut chunks = BTreeMap::new();
        chunks.insert("/Views/Page.bxm".to_string(), crate::Chunk::new("/Views/Page.bxm"));
        let store = Packed {
            roots: roots(),
            chunks: chunks.into_iter().map(|(k, v)| (k.to_lowercase(), v)).collect(),
        };
        let run = Path::new("/somewhere/else");
        assert!(store.find(Path::new("/build/app/VIEWS/page.bxm"), run).is_some());
        assert!(store.find(Path::new("/somewhere/else/views/page.bxm"), run).is_some());
        assert!(store.find(Path::new("/views/page.bxm"), run).is_some());
        assert!(store.find(Path::new("/views/other.bxm"), run).is_none());
    }
}
