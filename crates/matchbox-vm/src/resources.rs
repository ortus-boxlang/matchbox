//! Resources: files that travel with a program (data, templates, pictures), read with
//! `resourceRead( path )`, `resourceReadBinary( path )`, `resourceExists( path )`,
//! `resourceInfo( path )` and `resourceList( [dir] )`.
//!
//! The folders are a `resources/` folder next to the program plus each `--resources DIR`.
//! A file's path is its path inside its folder, with `/` separators (`catalog/apps.json`).
//! Run from source, the folders are read from disk; a native build packs every file into the
//! binary (`bundle::Application::resources`) and the runner serves them from memory, so a
//! program behaves the same both ways.
//!
//! Paths are matched case-insensitively, as BoxLang matches mappings, and are returned in the
//! spelling the file has (`Catalog/Apps.json` is found as `catalog/apps.json`). Two files, or two
//! folders, whose paths differ only by case are an error, like two folders holding the same path.
//!
//! A folder on disk is read the way `directoryList( folder, true )` reads it in BoxLang: a symbolic link to a
//! file is that file, and a symbolic link to a folder is not walked into (BoxLang's default `followLinks = false`),
//! so a link can neither pull in files from outside the folder nor loop. See [`walk`].
//!
//! Folders are not stored: they are the directories implied by the paths (`catalog` exists because
//! `catalog/apps.json` does), so an empty folder on disk is not a resource. Everything is read
//! through one [`Index`] of those paths, built from the folders on disk or from the packed files,
//! which is why both serve the same answers. A packed file has no modification time; a file read
//! from a folder has one.
//!
//! A module's files live in its own `resources/` folder and are read with the module's name, the way a
//! class is: `resourceRead( "templates/hello.html@greeter" )`. They never mix with the program's files,
//! so two modules (or a module and the program) may use the same path. A `.bxb` module bundle packs the
//! folder; a module loaded from source reads it from disk, with the same result.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

/// The files of a program, by resource path.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Resources {
    pub files: BTreeMap<String, Vec<u8>>,
}

/// One file or folder of the resources, as `resourceList()` and `resourceInfo()` describe it.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// The path inside its scope, in the spelling the file has, without any `@module` suffix.
    pub path: String,
    /// Whether the entry is a folder implied by the paths of the files under it.
    pub is_dir: bool,
    /// The size in bytes; a folder has none (0).
    pub size: u64,
    /// The last modification time, known only for a file read from a folder (a packed file has none).
    pub modified: Option<SystemTime>,
    /// The module this entry belongs to, as the caller wrote it (`greeter` for `x@greeter`), if any.
    pub module: Option<String>,
}

impl Entry {
    /// The last path component (`apps.json` for `catalog/apps.json`).
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    /// The path to hand back to `resourceRead()`: [`Entry::path`] plus `@module` for a module's entry.
    pub fn full_path(&self) -> String {
        with_module(&self.path, self.module.as_deref())
    }

    /// The folder holding this entry (empty at the top), with the `@module` suffix a module's entries carry.
    pub fn directory(&self) -> String {
        let parent = self.path.rsplit_once('/').map_or("", |(parent, _)| parent);
        with_module(parent, self.module.as_deref())
    }
}

/// `path` with `@module` appended when `module` is given.
fn with_module(path: &str, module: Option<&str>) -> String {
    match module {
        Some(module) => format!("{path}@{module}"),
        None => path.to_string(),
    }
}

/// One file offered to an [`Index`].
struct Item {
    /// The path of the file inside its folder.
    rel: String,
    size: u64,
    modified: Option<SystemTime>,
    /// The file on disk, when it is read from a folder.
    source: Option<PathBuf>,
    /// The resource folder the file is in, for the messages about two folders.
    folder: Option<PathBuf>,
}

/// A file or folder in an [`Index`].
#[derive(Debug, Clone)]
struct Node {
    path: String,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
    source: Option<PathBuf>,
    folder: Option<PathBuf>,
}

/// Every file and implied folder of one scope, by lowercase path. Matching on the lowercase path is
/// what makes lookups case-insensitive; the node keeps the real spelling.
#[derive(Debug, Clone, Default)]
struct Index {
    nodes: BTreeMap<String, Node>,
}

impl Index {
    /// Builds the index of `items`.
    ///
    /// # Errors
    /// Returns an error when a path is in two folders, when two paths differ only by case, or when a
    /// path is both a file and a folder.
    fn build(items: Vec<Item>) -> Result<Self, String> {
        let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
        for item in items {
            let parts: Vec<&str> = item.rel.split('/').collect();
            let mut prefix = String::new();
            for (depth, part) in parts.iter().enumerate() {
                if depth > 0 {
                    prefix.push('/');
                }
                prefix.push_str(part);
                let is_dir = depth + 1 < parts.len();
                let node = if is_dir {
                    Node { path: prefix.clone(), is_dir, size: 0, modified: None, source: None, folder: item.folder.clone() }
                } else {
                    Node { path: prefix.clone(), is_dir, size: item.size, modified: item.modified, source: item.source.clone(), folder: item.folder.clone() }
                };
                match nodes.get(&prefix.to_lowercase()) {
                    None => {
                        nodes.insert(prefix.to_lowercase(), node);
                    }
                    Some(old) => Self::check_same(old, &node)?,
                }
            }
        }
        Ok(Self { nodes })
    }

    /// Accepts `new` next to `old` (the same folder seen again) or says why the two cannot coexist.
    fn check_same(old: &Node, new: &Node) -> Result<(), String> {
        if old.path != new.path {
            return Err(format!("Resources {} and {} differ only by case; resource paths are matched case-insensitively", old.path, new.path));
        }
        if old.is_dir != new.is_dir {
            return Err(format!("Resource {} is both a file and a folder", old.path));
        }
        if !old.is_dir {
            return Err(match (&old.folder, &new.folder) {
                (Some(a), Some(b)) => format!("Resource {} is in two folders: {} and {}", old.path, a.display(), b.display()),
                _ => format!("Resource {} is listed twice", old.path),
            });
        }
        Ok(())
    }

    /// The index of the files of `resources`.
    fn from_resources(resources: &Resources) -> Result<Self, String> {
        Self::build(
            resources
                .files
                .iter()
                .map(|(rel, bytes)| Item { rel: rel.clone(), size: bytes.len() as u64, modified: None, source: None, folder: None })
                .collect(),
        )
    }

    /// The index of the files under `folders`, read from disk (only their sizes and times, not their content).
    fn from_folders(folders: &[PathBuf]) -> Result<Self, String> {
        let mut items = Vec::new();
        for folder in folders.iter().filter(|f| f.is_dir()) {
            let mut found = Vec::new();
            walk(folder, folder, &mut found)?;
            for (rel, file) in found {
                let metadata = std::fs::metadata(&file).map_err(|e| format!("Cannot read resource {}: {e}", file.display()))?;
                items.push(Item { rel, size: metadata.len(), modified: metadata.modified().ok(), source: Some(file), folder: Some(folder.clone()) });
            }
        }
        Self::build(items)
    }

    /// The node at `rel` (a normalized path), whatever its case.
    fn get(&self, rel: &str) -> Option<&Node> {
        self.nodes.get(&rel.to_lowercase())
    }

    /// The entries under the folder `dir` ("" for the top): its direct children, or everything below it
    /// when `recurse` is true. A path that is not a folder lists nothing.
    fn list(&self, dir: &str, module: Option<&str>, recurse: bool) -> Vec<Entry> {
        if !dir.is_empty() && !self.get(dir).is_some_and(|n| n.is_dir) {
            return Vec::new();
        }
        let prefix = if dir.is_empty() { String::new() } else { format!("{}/", dir.to_lowercase()) };
        self.nodes
            .iter()
            .filter_map(|(key, node)| {
                let below = key.strip_prefix(prefix.as_str())?;
                (recurse || !below.contains('/')).then(|| node.entry(module))
            })
            .collect()
    }
}

impl Node {
    /// The public description of this node.
    fn entry(&self, module: Option<&str>) -> Entry {
        Entry { path: self.path.clone(), is_dir: self.is_dir, size: self.size, modified: self.modified, module: module.map(str::to_string) }
    }
}

/// A set of packed files and the index that serves them.
struct Packed {
    resources: Resources,
    /// The index, or why the files cannot be served (two paths differing only by case).
    index: Result<Index, String>,
}

impl Packed {
    fn new(resources: Resources) -> Self {
        let index = Index::from_resources(&resources);
        Self { resources, index }
    }
}

enum Store {
    /// running from source: these folders, in order
    Folders(Vec<PathBuf>),
    /// a native binary: the files packed into it
    Packed(Arc<Packed>),
}

static STORE: RwLock<Option<Store>> = RwLock::new(None);

/// Each module's `resources/` files by lowercase module name (module names are case-insensitive).
/// Loading a module packs its folder, so a module from source and one from a bundle read the same way.
static MODULES: RwLock<BTreeMap<String, Arc<Packed>>> = RwLock::new(BTreeMap::new());

/// Serve the `resources` of `module`. A module without files is not registered, so `x@module` stays a plain path.
pub fn use_module_packed(module: &str, resources: Resources) {
    if !resources.files.is_empty() {
        MODULES.write().unwrap().insert(module.to_lowercase(), Arc::new(Packed::new(resources)));
    }
}

/// Forget every module's resources (tests that load modules one after another).
#[cfg(test)]
fn clear_modules() {
    MODULES.write().unwrap().clear();
}

/// Reads `resources/` of a module folder as packable files, by path inside the folder.
///
/// # Errors
/// Returns an error when a file cannot be listed or read, or when two paths differ only by case.
pub fn collect_folder(folder: &Path) -> Result<Resources, String> {
    let mut found = Vec::new();
    walk(folder, folder, &mut found)?;
    let mut files = BTreeMap::new();
    for (rel, file) in found {
        let bytes = std::fs::read(&file).map_err(|e| format!("Cannot read resource {}: {e}", file.display()))?;
        files.insert(rel, bytes);
    }
    let resources = Resources { files };
    Index::from_resources(&resources)?;
    Ok(resources)
}

/// Splits `templates/hello.html@greeter` into the normalized path, the lowercase module name and the
/// module name as written. The suffix counts as a module only when that module has resources, so a
/// file named `icon@2x.png` stays a plain path.
fn split_module(path: &str) -> Result<Option<(String, String, String)>, String> {
    let Some((rel, written)) = path.rsplit_once('@') else { return Ok(None) };
    let module = written.to_lowercase();
    if module.is_empty() || !MODULES.read().unwrap().contains_key(&module) {
        return Ok(None);
    }
    Ok(Some((normalize(rel)?, module, written.to_string())))
}

/// The hint added to a not-found error when the path ends in `@something` that is not a module with resources.
fn module_hint(rel: &str) -> String {
    match rel.rsplit_once('@') {
        Some((_, module)) if !module.is_empty() && !module.contains('/') => {
            format!("; no module named {module} with resources is loaded")
        }
        _ => String::new(),
    }
}


/// Serve resources from these folders (running from source, and what a native build packs).
pub fn use_folders(folders: Vec<PathBuf>) {
    *STORE.write().unwrap() = Some(Store::Folders(folders));
}

/// Serve the files packed into a native binary.
pub fn use_packed(resources: Resources) {
    *STORE.write().unwrap() = Some(Store::Packed(Arc::new(Packed::new(resources))));
}

/// The folders for a program: `resources/` next to it (when it exists), then the `--resources` ones.
pub fn folders_for(program: Option<&Path>, extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(dir) = program.and_then(|p| p.parent()) {
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        let default = dir.join("resources");
        if default.is_dir() {
            out.push(default);
        }
    }
    for folder in extra {
        if !out.iter().any(|f| same_dir(f, folder)) {
            out.push(folder.clone());
        }
    }
    out
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// `catalog/apps.json`, `/catalog/apps.json` and `./catalog\apps.json` are one path; `..` is refused.
pub fn normalize(path: &str) -> Result<String, String> {
    let mut parts = Vec::new();
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return Err(format!("Resource path {path} may not contain ..")),
            p => parts.push(p),
        }
    }
    Ok(parts.join("/"))
}

/// Every file under the configured folders, read from disk (what a native build packs).
///
/// # Errors
/// Returns an error when a folder is missing, a file cannot be read, a path is in two folders, or two
/// paths differ only by case.
pub fn collect() -> Result<Resources, String> {
    let folders = match STORE.read().unwrap().as_ref() {
        Some(Store::Folders(f)) => f.clone(),
        Some(Store::Packed(r)) => return Ok(r.resources.clone()),
        None => Vec::new(),
    };
    if let Some(missing) = folders.iter().find(|f| !f.is_dir()) {
        return Err(format!("Resource folder {} does not exist", missing.display()));
    }
    let index = Index::from_folders(&folders)?;
    let mut files = BTreeMap::new();
    for node in index.nodes.values().filter(|n| !n.is_dir) {
        let file = node.source.as_ref().expect("a folder index keeps the file it came from");
        let bytes = std::fs::read(file).map_err(|e| format!("Cannot read resource {}: {e}", file.display()))?;
        files.insert(node.path.clone(), bytes);
    }
    Ok(Resources { files })
}

/// Adds the files under `dir` to `out`, finding what `directoryList( dir, true )` lists as a file in BoxLang
/// (its default `followLinks = false`).
///
/// - A real folder is walked.
/// - A symbolic link to a file counts as that file, wherever the file is, with the size and time of its target.
/// - A symbolic link to a folder is not walked into. BoxLang lists the link itself as an empty folder; a resource
///   folder is only ever implied by the files under it, so the link is simply not there. That keeps a link to a
///   folder outside `root`, or back up to a folder being walked, from adding files or looping.
/// - A link to nothing is not a file and is left out.
///
/// `root` itself may be a symbolic link: the folder a link names is always resolved, as in BoxLang.
fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| format!("Cannot list {}: {e}", dir.display()))?
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        // `file_type` does not follow a link, so a linked folder is neither walked nor taken for a file.
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            walk(root, &path, out)?;
        } else if kind.is_file() || (kind.is_symlink() && path.is_file()) {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let rel = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
            out.push((rel, path));
        }
    }
    Ok(())
}

/// Where a resource path points: the index that answers for it and the words for a not-found error.
struct Scope {
    /// The packed files, or `None` when the index is built from folders (`built`).
    packed: Option<Arc<Packed>>,
    /// The index of the folders on disk, when not packed.
    built: Index,
    /// The normalized path inside the scope.
    rel: String,
    /// The module as the caller wrote it, for a `path@module`.
    module: Option<String>,
    /// How a not-found error names the path (`x` or `x@module`).
    display: String,
    /// Why a path is not found, for the error.
    why: String,
}

impl Scope {
    /// The scope `path` names: a module's resources for `x@module`, else the program's.
    ///
    /// # Errors
    /// Returns an error when the path holds `..`, or when the files cannot be indexed (two folders
    /// with the same path, two paths differing only by case).
    fn of(path: &str) -> Result<Self, String> {
        if let Some((rel, module, written)) = split_module(path)? {
            let packed = MODULES.read().unwrap().get(&module).cloned();
            return Ok(Self {
                packed,
                built: Index::default(),
                display: format!("{rel}@{module}"),
                rel,
                module: Some(written),
                why: "it is not in the module's resources".into(),
            });
        }
        let rel = normalize(path)?;
        let hint = module_hint(&rel);
        let (packed, built, why) = match STORE.read().unwrap().as_ref() {
            Some(Store::Packed(p)) => (Some(p.clone()), Index::default(), format!("it was not packed into this program{hint}")),
            Some(Store::Folders(folders)) => (None, Index::from_folders(folders)?, format!("looked in {}{hint}", describe(folders))),
            None => (None, Index::default(), format!("this program has no resource folders{hint}")),
        };
        Ok(Self { packed, built, display: rel.clone(), rel, module: None, why })
    }

    /// The index of the scope.
    ///
    /// # Errors
    /// Returns the reason the packed files cannot be indexed.
    fn index(&self) -> Result<&Index, String> {
        match &self.packed {
            Some(p) => p.index.as_ref().map_err(Clone::clone),
            None => Ok(&self.built),
        }
    }

    /// The node at the path of this scope, if any.
    fn node(&self) -> Result<Option<&Node>, String> {
        Ok(if self.rel.is_empty() { None } else { self.index()?.get(&self.rel) })
    }

    /// The error for a path that is nothing.
    fn not_found(&self) -> String {
        not_found(&self.display, &self.why)
    }
}

/// The bytes of one resource.
///
/// # Errors
/// Returns an error when the resource does not exist, is a folder, or cannot be read.
pub fn read(path: &str) -> Result<Vec<u8>, String> {
    let scope = Scope::of(path)?;
    let node = scope.node()?.ok_or_else(|| scope.not_found())?;
    if node.is_dir {
        return Err(format!("Resource {} is a folder, not a file", node.path));
    }
    match (&node.source, &scope.packed) {
        (Some(file), _) => std::fs::read(file).map_err(|e| format!("Cannot read resource {}: {e}", node.path)),
        (None, Some(packed)) => packed.resources.files.get(&node.path).cloned().ok_or_else(|| scope.not_found()),
        (None, None) => Err(scope.not_found()),
    }
}

fn not_found(rel: &str, why: &str) -> String {
    format!("Resource {rel} not found ({why})")
}

fn describe(folders: &[PathBuf]) -> String {
    if folders.is_empty() {
        return "no resource folders: add resources/ next to the program or pass --resources DIR".into();
    }
    folders.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ")
}

/// Whether `path` is a resource file or a folder of resources (matched ignoring case). A path with
/// `..` is not one.
///
/// # Errors
/// Returns an error when the files cannot be indexed (two folders with the same path, two paths
/// differing only by case), so a broken set of resources is not mistaken for a missing file.
pub fn exists(path: &str) -> Result<bool, String> {
    if path.split(['/', '\\', '@']).any(|part| part == "..") {
        return Ok(false);
    }
    Ok(Scope::of(path)?.node()?.is_some())
}

/// What is known of the file or folder at `path`.
///
/// # Errors
/// Returns an error when `path` is not a resource or a folder of resources.
pub fn info(path: &str) -> Result<Entry, String> {
    let scope = Scope::of(path)?;
    let node = scope.node()?.ok_or_else(|| scope.not_found())?;
    Ok(node.entry(scope.module.as_deref()))
}

/// The entries of the folder `dir` ("" or a module's `@name` for the top): its direct children, or
/// everything below it when `recurse` is true. They come in path order; a path that is not a folder
/// lists nothing.
///
/// # Errors
/// Returns an error when the path holds `..` or the files cannot be indexed.
pub fn list(dir: &str, recurse: bool) -> Result<Vec<Entry>, String> {
    let scope = Scope::of(dir)?;
    Ok(scope.index()?.list(&scope.rel, scope.module.as_deref(), recurse))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A set of packed files from `(path, content)` pairs.
    fn packed(files: &[(&str, &str)]) -> Resources {
        Resources { files: files.iter().map(|(p, c)| (p.to_string(), c.as_bytes().to_vec())).collect() }
    }

    /// The paths of the entries, in order, with a trailing `/` on folders.
    fn names(entries: &[Entry]) -> Vec<String> {
        entries.iter().map(|e| if e.is_dir { format!("{}/", e.path) } else { e.path.clone() }).collect()
    }

    #[test]
    fn paths_are_normalized_and_dot_dot_is_refused() {
        assert_eq!(normalize("/a/./b\\c.json").unwrap(), "a/b/c.json");
        assert!(normalize("a/../b").is_err());
    }

    #[test]
    fn module_resources_are_read_with_the_module_name_and_do_not_mix() {
        use_module_packed("Greeter", packed(&[("templates/hello.html", "hi"), ("icon@2x.png", "png")]));
        assert_eq!(read("templates/hello.html@greeter").unwrap(), b"hi");
        assert_eq!(read("/templates/HELLO.html@GREETER").unwrap(), b"hi");
        assert!(exists("icon@2x.png@greeter").unwrap());
        assert!(exists("templates@greeter").unwrap());
        assert!(!exists("templates/hello.html").unwrap());
        let all = list("@greeter", true).unwrap();
        assert_eq!(names(&all), vec!["icon@2x.png", "templates/", "templates/hello.html"]);
        assert_eq!(all[2].full_path(), "templates/hello.html@greeter");
        assert_eq!(all[2].directory(), "templates@greeter");
        assert_eq!(names(&list("templates@greeter", false).unwrap()), vec!["templates/hello.html"]);
        // an unknown module is a plain path, with a hint in the error
        let error = read("templates/hello.html@gretter").unwrap_err();
        assert!(error.contains("no module named gretter"), "{error}");
        clear_modules();
    }

    #[test]
    fn folders_are_implied_by_the_paths_and_listed_by_level() {
        let index = Index::from_resources(&packed(&[("catalog/apps.json", "[]"), ("catalog/deep/x.txt", "x"), ("extra.txt", "e")])).unwrap();
        assert_eq!(names(&index.list("", None, false)), vec!["catalog/", "extra.txt"]);
        assert_eq!(names(&index.list("", None, true)), vec!["catalog/", "catalog/apps.json", "catalog/deep/", "catalog/deep/x.txt", "extra.txt"]);
        assert_eq!(names(&index.list("catalog", None, false)), vec!["catalog/apps.json", "catalog/deep/"]);
        assert_eq!(names(&index.list("CATALOG/deep", None, false)), vec!["catalog/deep/x.txt"]);
        assert!(index.list("extra.txt", None, true).is_empty(), "a file is not a folder");
        assert!(index.list("nope", None, true).is_empty());
        assert!(index.get("catalog").unwrap().is_dir);
        assert_eq!(index.get("catalog/apps.json").unwrap().size, 2);
    }

    #[test]
    fn lookups_ignore_case_and_keep_the_spelling() {
        let index = Index::from_resources(&packed(&[("Catalog/Apps.json", "[]")])).unwrap();
        assert_eq!(index.get("catalog/APPS.JSON").unwrap().path, "Catalog/Apps.json");
        assert_eq!(names(&index.list("catalog", None, false)), vec!["Catalog/Apps.json"]);
    }

    #[test]
    fn paths_that_differ_only_by_case_are_an_error() {
        let files = Index::from_resources(&packed(&[("a/x.txt", "1"), ("a/X.txt", "2")])).unwrap_err();
        assert!(files.contains("differ only by case"), "{files}");
        let folders = Index::from_resources(&packed(&[("Docs/a.txt", "1"), ("docs/b.txt", "2")])).unwrap_err();
        assert!(folders.contains("Docs") && folders.contains("docs") && folders.contains("differ only by case"), "{folders}");
        let both = Index::from_resources(&packed(&[("a", "1"), ("a/b", "2")])).unwrap_err();
        assert!(both.contains("both a file and a folder"), "{both}");
    }

    /// A folder tree on disk and the same files packed list, size and read the same.
    #[test]
    fn a_folder_and_the_same_files_packed_give_the_same_index() {
        let dir = std::env::temp_dir().join(format!("matchbox-resources-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let files = [("catalog/apps.json", "[1]"), ("catalog/deep/x.txt", "xx"), ("extra.txt", "e")];
        for (rel, body) in files {
            let file = dir.join(rel);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, body).unwrap();
        }
        let from_disk = Index::from_folders(std::slice::from_ref(&dir)).unwrap();
        let from_pack = Index::from_resources(&packed(&files)).unwrap();
        for recurse in [false, true] {
            for under in ["", "catalog", "Catalog/DEEP"] {
                let (a, b) = (from_disk.list(under, None, recurse), from_pack.list(under, None, recurse));
                let strip = |v: Vec<Entry>| v.into_iter().map(|e| (e.path, e.is_dir, e.size)).collect::<Vec<_>>();
                assert_eq!(strip(a), strip(b), "{under} recurse={recurse}");
            }
        }
        assert!(from_disk.get("extra.txt").unwrap().modified.is_some());
        assert!(from_pack.get("extra.txt").unwrap().modified.is_none());
        // the same path in two folders is an error, even for a different case
        let other = dir.join("..").join(format!("matchbox-resources-unit-other-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&other);
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("EXTRA.txt"), "x").unwrap();
        let error = Index::from_folders(&[dir.clone(), other.clone()]).unwrap_err();
        assert!(error.contains("differ only by case"), "{error}");
        std::fs::write(other.join("extra.txt"), "x").unwrap();
        std::fs::remove_file(other.join("EXTRA.txt")).unwrap();
        let error = Index::from_folders(&[dir.clone(), other.clone()]).unwrap_err();
        assert!(error.contains("extra.txt is in two folders"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
    }
}
