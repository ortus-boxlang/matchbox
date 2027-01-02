//! Compiled, sourceless module bundles (`.bxb` module files) and the folder an app loads them from.
//!
//! A bundle is one file: a module, its nested modules and (for Rust-backed modules) its native library
//! for one target, compiled by `matchbox --build-module`. An app built with a modules home loads every
//! `*.bxb` in that folder at startup, so modules can be installed after the app was built and the small
//! runner never needs the compiler. Reading a bundle touches no file system, so a WebAssembly host can
//! pass the bytes in with [`ModuleBundle::from_bytes`].

use crate::bundle::{MAGIC, Module};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

/// The first bytes of every module bundle. The last byte is the file format version.
pub const BUNDLE_MAGIC: &[u8; 8] = b"MBMODB\0\x04"; // \x02: module templates, \x03: packed code tables, \x04: no source text, typed annotations

/// The MatchBox version a bundle must have been built with. Bytecode changes between releases, so a
/// bundle only loads in a runtime of the same version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The environment variable that replaces the modules home an app was built with.
pub const MODULES_HOME_ENV: &str = "MATCHBOX_MODULES_HOME";

/// A module and its nested modules, compiled and ready to load.
#[derive(Clone, Serialize, Deserialize)]
pub struct ModuleBundle {
    /// [`VERSION`] of the compiler that wrote the bundle.
    pub matchbox_version: String,
    /// The target the native libraries were built for; `None` when no module has one, which makes the
    /// bundle load on every target.
    pub target: Option<String>,
    /// The module first, then its nested modules, parents before children.
    pub modules: Vec<Module>,
}

impl ModuleBundle {
    /// Wraps compiled modules, recording the target of their native libraries.
    pub fn new(modules: Vec<Module>) -> Self {
        let target = modules.iter().find_map(|m| m.artifact.as_ref().map(|a| a.target.clone()));
        Self { matchbox_version: VERSION.to_owned(), target, modules }
    }

    /// The bundle as the bytes of a `.bxb` module file.
    ///
    /// # Errors
    /// Returns an error when the modules cannot be encoded.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut bytes = BUNDLE_MAGIC.to_vec();
        bytes.extend(crate::types::shared::encode(self)?);
        Ok(bytes)
    }

    /// Reads a module bundle and checks that this runtime can load it.
    ///
    /// # Errors
    /// Returns an error when the bytes are not a module bundle (a program `.bxb` gets its own message),
    /// when the bundle was built by another MatchBox version or for another target, or when a native
    /// library does not match its recorded hash.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if !bytes.starts_with(BUNDLE_MAGIC) {
            if bytes.starts_with(&BUNDLE_MAGIC[..6]) {
                bail!("module bundle format version {} is not supported; rebuild it with this MatchBox", bytes.get(7).copied().unwrap_or(0));
            }
            // A program is either an app envelope or a bare bytecode chunk.
            if bytes.ends_with(MAGIC) || crate::types::shared::decode::<crate::Chunk>(bytes).is_ok() {
                bail!("this is a program built with --build or --target, not a module bundle; build a module with --build-module");
            }
            bail!("not a MatchBox module bundle");
        }
        let bundle: Self = crate::types::shared::decode(&bytes[BUNDLE_MAGIC.len()..])
            .context("the module bundle is corrupt or truncated")?;
        if bundle.matchbox_version != VERSION {
            bail!("built with MatchBox {}, but this is MatchBox {VERSION}; rebuild the module with this version", bundle.matchbox_version);
        }
        if let Some(target) = &bundle.target {
            if target != crate::bundle::TARGET {
                bail!("built for {target}, but this runs on {}; build the module with --target {}", crate::bundle::TARGET, crate::bundle::TARGET);
            }
        }
        for module in &bundle.modules {
            if let Some(artifact) = &module.artifact {
                artifact.validate().with_context(|| format!("module {}", module.name))?;
            }
        }
        Ok(bundle)
    }
}

/// The folder an app loads modules from: `MATCHBOX_MODULES_HOME` when set, otherwise the path the app
/// was built with. A relative path is taken from the user's configuration folder.
pub fn modules_home(declared: Option<&str>) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(MODULES_HOME_ENV).filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let declared = Path::new(declared?);
    if declared.is_absolute() {
        return Some(declared.to_path_buf());
    }
    Some(config_dir()?.join(declared))
}

/// The user's configuration folder: `XDG_CONFIG_HOME` or `~/.config`, `~/Library/Application Support`, `%APPDATA%`.
fn config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    return std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    return std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support"));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    return std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
}

/// Reads every `*.bxb` module bundle in `dir`, in file name order.
///
/// A missing folder holds no modules. A bundle whose module has the name of one in `builtin` is skipped
/// (the built-in module wins) with a note on stderr. A module folder with source is skipped with a warning,
/// because the runner has no compiler. A damaged bundle, or two bundles with the same module name, is an error.
///
/// # Errors
/// Returns an error naming the file when a bundle cannot be read or loaded, or when two bundles hold a
/// module of the same name.
pub fn read_home(dir: &Path, builtin: &[Module]) -> Result<Vec<Module>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("Reading modules home {}", dir.display())),
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    let builtin: HashSet<String> = builtin.iter().map(|m| m.name.to_lowercase()).collect();
    let mut owner: HashMap<String, String> = HashMap::new();
    let mut modules = Vec::new();
    for path in paths {
        if path.is_dir() {
            if path.join("ModuleConfig.bx").exists() {
                eprintln!(
                    "Skipping source module '{}' in {}: this app cannot compile modules; build it with matchbox --build-module",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    dir.display()
                );
            }
            continue;
        }
        if path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("bxb")) {
            continue;
        }
        let file = path.display().to_string();
        let bundle = ModuleBundle::from_bytes(&fs::read(&path).with_context(|| format!("Cannot read {file}"))?)
            .with_context(|| format!("Cannot load module bundle {file}"))?;
        if let Some(name) = bundle.modules.iter().map(|m| m.name.to_lowercase()).find(|n| builtin.contains(n)) {
            eprintln!("Skipping {file}: this app has its own module named {name}, which wins");
            continue;
        }
        for module in &bundle.modules {
            if let Some(first) = owner.insert(module.name.to_lowercase(), file.clone()) {
                bail!("Module {} is in two bundles: {first} and {file}", module.name);
            }
        }
        modules.extend(bundle.modules);
    }
    Ok(modules)
}

/// The order to load modules in: each module after every module it requires (its nested modules and its
/// dependencies). `nodes` pairs a module name with the names it requires; the result holds indexes into `nodes`.
///
/// # Errors
/// Returns an error for a duplicate name (names are case-insensitive), a missing required module, or a cycle.
pub fn dependency_order(nodes: &[(String, Vec<String>)]) -> Result<Vec<usize>> {
    let mut names = HashMap::new();
    for (index, (name, _)) in nodes.iter().enumerate() {
        if names.insert(name.to_lowercase(), index).is_some() {
            bail!("Duplicate module name: {name}");
        }
    }
    fn visit(index: usize, nodes: &[(String, Vec<String>)], names: &HashMap<String, usize>, states: &mut [u8], order: &mut Vec<usize>) -> Result<()> {
        match states[index] {
            2 => return Ok(()),
            1 => bail!("Circular module dependency involving {}", nodes[index].0),
            _ => {}
        }
        states[index] = 1;
        for required in &nodes[index].1 {
            let next = *names
                .get(&required.to_lowercase())
                .with_context(|| format!("Module {} requires missing module {required}", nodes[index].0))?;
            visit(next, nodes, names, states, order)?;
        }
        states[index] = 2;
        order.push(index);
        Ok(())
    }
    let mut states = vec![0; nodes.len()];
    let mut order = Vec::new();
    for index in 0..nodes.len() {
        visit(index, nodes, &names, &mut states, &mut order)?;
    }
    Ok(order)
}

/// Orders compiled modules for loading with [`dependency_order`].
///
/// # Errors
/// Returns the errors of [`dependency_order`].
pub fn order_modules(modules: Vec<Module>) -> Result<Vec<Module>> {
    let nodes: Vec<_> = modules
        .iter()
        .map(|m| (m.name.clone(), m.nested_modules.iter().chain(&m.dependencies).cloned().collect()))
        .collect();
    let mut slots: Vec<Option<Module>> = modules.into_iter().map(Some).collect();
    Ok(dependency_order(&nodes)?.into_iter().filter_map(|index| slots[index].take()).collect())
}
