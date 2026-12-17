//! Compiled templates packed into a native program: a virtual disk that sits behind the path resolver.
//!
//! A native program has no parser or compiler, so the build compiles every template under the entry script's
//! folder and under the program's mappings (see `matchbox_compiler::templates`) and packs the chunks into the
//! program ([`Templates`]). [`include_bif`] resolves an `include` with the one resolver ([`crate::paths`]), in the
//! same order a program run from source uses, and only then asks the packed store whether the resolved file is
//! there. Packed templates never change the resolver's order.
//!
//! A module bundle carries the templates of its module, keyed by the path they are included by,
//! `/bxModules/<name>/<path>`; loading the module serves them too ([`use_module_packed`]).
//!
//! A template is stored under its **key**: the mapping name plus the rest of the path (`/app/x.bxm`), or `/` plus
//! the path under the root mapping (`/app/views/page.bxm`). The root mapping is the folder `/` stands for in a
//! program run from source: the `/` mapping, or else the working folder. A file under none of the roots is keyed by
//! its absolute path. Keys match case-insensitively, as mapping names do, and keep their spelling. A packed chunk carries its key as its file name, so a relative include inside it resolves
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
    /// Always starts and ends with `/`: `/` for the root mapping's folder, a mapping's name for a mapping.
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
    /// The roots templates are keyed under: `root_folder` (what `/` stands for, see [`root_folder`]) as `/`, then
    /// every non-root mapping.
    #[must_use]
    pub fn roots_for(root_folder: &Path, mappings: &[PathMapping]) -> Vec<TemplateRoot> {
        let root = TemplateRoot { name: "/".into(), folder: root_folder.to_path_buf() };
        let mapped = mappings.iter().filter(|m| m.name != "/").map(|m| TemplateRoot { name: m.name.clone(), folder: m.path.clone() });
        std::iter::once(root).chain(mapped).collect()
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

/// The key a build stores the template at `path` under: the deepest root's, or else the absolute path with `/`
/// separators, which is also how [`include_bif`] looks up a file that no root holds.
#[must_use]
pub fn key_for(roots: &[TemplateRoot], path: &Path) -> String {
    keys_for(roots, path).next().unwrap_or_else(|| path.to_string_lossy().replace('\\', "/"))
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
        // The path as it was resolved, then the real path it names on this machine: a task file can name a folder
        // through a link (`/var` is `/private/var` on macOS), while the roots are real folders.
        let real = real_path(resolved);
        [Some(resolved), real.as_deref()].into_iter().flatten().find_map(|path| {
            let direct = path.to_string_lossy().replace('\\', "/");
            keys_for(&roots, path).chain(std::iter::once(direct)).find_map(|key| self.chunks.get(&key.to_lowercase()))
        })
    }
}

/// `path` with the links of its longest existing folder resolved, or `None` when nothing of it exists or it has no
/// links. The file itself may be missing (the program was moved off the machine that built it): only the folders
/// that exist are resolved.
fn real_path(path: &Path) -> Option<PathBuf> {
    let mut rest = Vec::new();
    let mut folder = path;
    let real = loop {
        match std::fs::canonicalize(folder) {
            Ok(real) => break real,
            Err(_) => {
                rest.push(folder.file_name()?);
                folder = folder.parent()?;
            }
        }
    };
    // A Windows `\\?\` path keeps its prefix out of the key.
    let real = match real.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(plain) => PathBuf::from(plain),
        None => real,
    };
    let joined = rest.iter().rev().fold(real, |acc, part| acc.join(part));
    (joined != path).then_some(joined)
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

/// The folder `/` stands for in a program: its `/` mapping, or else the working folder (BoxLang's `${user-dir}`).
///
/// A build keys its templates from this folder and a running program looks them up from it, so a program run from
/// source and the same program built to a native binary read `include "/x.bxm"` the same way.
#[must_use]
pub fn root_folder(mappings: &[PathMapping]) -> PathBuf {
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
    include_packed(vm, args, true)
}

/// `__bxIncludeTemplate( path )` for a program with packed templates and no compiler: BoxLang's
/// `includeTemplate( path, externalOnly, forceRelative = false )`, which a scheduled task that runs a template
/// calls (see `__bxScheduleFetcher` in the prelude). It is [`include_bif`] without `forceRelative`, so an absolute
/// path that names a file is taken as it is, as in a program run from source.
///
/// # Errors
/// As [`include_bif`].
pub fn include_template_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    include_packed(vm, args, false)
}

/// The templates of each module loaded from a bundle, by lowercase module name, then by lowercase key. A bundle has
/// no folder, so its templates are keyed by the path they are included by: `/bxModules/<name>/<path>`.
static MODULES: RwLock<BTreeMap<String, Arc<HashMap<String, crate::Chunk>>>> = RwLock::new(BTreeMap::new());

/// Serve the templates a bundle of `module` carries (see [`MODULES`]). A module without templates is not registered.
pub fn use_module_packed(module: &str, templates: Templates) {
    if !templates.chunks.is_empty() {
        let chunks = templates.chunks.into_iter().map(|(key, chunk)| (key.to_lowercase(), chunk)).collect();
        MODULES.write().unwrap_or_else(|e| e.into_inner()).insert(module.to_lowercase(), Arc::new(chunks));
    }
}

/// The packed template a resolved include path names, for a program whose `/` stands for `run_root` (see
/// [`root_folder`]): one the program was built with, else one a module bundle carries. `None` when nothing packed
/// is there.
#[must_use]
pub fn packed_template(resolved: &Path, run_root: &Path) -> Option<crate::Chunk> {
    if let Some(chunk) = packed().and_then(|store| store.find(resolved, run_root).cloned()) {
        return Some(chunk);
    }
    let key = module_key(resolved);
    MODULES.read().unwrap_or_else(|e| e.into_inner()).values().find_map(|chunks| chunks.get(&key).cloned())
}

/// The [`MODULES`] key a resolved include path is looked up by: lowercase, with `/` separators and without a
/// Windows drive, so `C:\bxModules\greet\x.bxm` (the resolver anchors `/bxModules/...` to the current drive)
/// finds `/bxmodules/greet/x.bxm`.
fn module_key(resolved: &Path) -> String {
    use std::path::Component;
    let mut key = String::new();
    for component in resolved.components() {
        match component {
            Component::Prefix(_) => {}
            Component::RootDir => key.push('/'),
            Component::CurDir => {}
            other => {
                if !key.is_empty() && !key.ends_with('/') {
                    key.push('/');
                }
                key.push_str(&other.as_os_str().to_string_lossy());
            }
        }
    }
    key.to_lowercase()
}

/// Resolves and runs the include named by `args[0]` from the packed store; `force_relative` is BoxLang's flag.
fn include_packed(vm: &mut dyn BxVM, args: &[BxValue], force_relative: bool) -> Result<BxValue, String> {
    let path = args.first().map(|v| vm.to_string(*v)).ok_or("include() expects 1 argument")?;
    let root = root_folder(&vm.path_mappings());
    let in_store = |candidate: &Path| packed_template(candidate, &root).is_some();
    let target = crate::paths::resolve_include_for_vm(vm, &path, force_relative, &in_store)?;
    if !target.is_template {
        let text = std::fs::read_to_string(&target.path).map_err(|e| format!("Failed to read include file {}: {e}", target.path.display()))?;
        vm.write_output(&text);
        return Ok(BxValue::new_null());
    }
    let chunk = packed_template(&target.path, &root)
        .ok_or_else(|| format!("Template {} is not compiled into this program: a native build packs the templates under the entry script's folder and its mappings", target.path.display()))?;
    vm.run_template(chunk)?;
    Ok(BxValue::new_null())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots() -> Vec<TemplateRoot> {
        Templates::roots_for(Path::new("/build/app"), &[PathMapping::new("/lib", "/elsewhere/lib", true), PathMapping::new("/", "/ignored", true)])
    }

    #[test]
    fn module_keys_are_lowercase_with_forward_slashes() {
        assert_eq!(module_key(Path::new("/bxModules/greet/views/Hello.bxm")), "/bxmodules/greet/views/hello.bxm");
    }

    #[cfg(windows)]
    #[test]
    fn module_keys_drop_the_windows_drive() {
        assert_eq!(module_key(Path::new(r"C:\bxModules\greet\views\hello.bxm")), "/bxmodules/greet/views/hello.bxm");
    }

    #[test]
    fn keys_are_the_root_name_and_the_rest_of_the_path() {
        let roots = roots();
        assert_eq!(key_for(&roots, Path::new("/build/app/views/page.bxm")), "/views/page.bxm");
        assert_eq!(key_for(&roots, Path::new("/elsewhere/lib/x.bxm")), "/lib/x.bxm");
        assert_eq!(key_for(&roots, Path::new("/nowhere/x.bxm")), "/nowhere/x.bxm", "outside every root: the absolute path");
    }

    #[test]
    fn the_deepest_folder_names_the_key() {
        let roots = Templates::roots_for(Path::new("/build/app"), &[PathMapping::new("/lib", "/build/app/lib", true)]);
        assert_eq!(key_for(&roots, Path::new("/build/app/lib/x.bxm")), "/lib/x.bxm");
    }

    #[cfg(unix)]
    #[test]
    fn a_path_through_a_link_finds_the_template_of_the_real_folder() {
        let dir = std::env::temp_dir().join(format!("matchbox-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let real = {
            std::fs::create_dir_all(dir.join("real")).unwrap();
            std::fs::canonicalize(&dir).unwrap().join("real")
        };
        std::os::unix::fs::symlink(&real, real.parent().unwrap().join("link")).unwrap();
        let mut chunks = HashMap::new();
        chunks.insert("/job.bxs".to_string(), crate::Chunk::new("/job.bxs"));
        let store = Packed { roots: vec![TemplateRoot { name: "/".into(), folder: real.clone() }], chunks };
        let run = Path::new("/somewhere/else");
        // the file is not on disk, as in a program moved off the machine that built it
        assert!(store.find(&real.parent().unwrap().join("link/job.bxs"), run).is_some());
        assert!(store.find(&real.parent().unwrap().join("link/other.bxs"), run).is_none());
        let _ = std::fs::remove_dir_all(&dir);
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
