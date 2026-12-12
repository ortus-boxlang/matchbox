//! The `include` function: the BIF behind `include expr;` when the path is not a string literal
//! (a literal path is read and compiled into the program at build time).
//!
//! It lives here, with the parser and the compiler it needs, so that the CLI and the native runner
//! stub share one implementation: a template that is written or chosen while the program runs
//! (a view compiled to a temp folder, a page picked by name) works the same from source and from a
//! `--target native` binary.
//!
//! A path is looked up, in order, next to the including file (or the working folder), as an absolute
//! path, and then among the program's `resources/` (`resourceRead`), which is what a native binary
//! carries its templates in. `.bx` and `.bxs` are tried when the path has no extension.
use crate::compiler::Compiler;
use crate::parser;
use matchbox_vm::resources;
use matchbox_vm::types::{BxValue, BxVM};
use std::fs;
use std::path::{Path, PathBuf};

/// Compile and run the template named by the first argument in the current VM.
///
/// # Errors
/// Returns an error when the template cannot be found, parsed or compiled, or when it fails to run.
pub fn include_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("include() expects 1 argument".to_string());
    }

    let include_path = vm.to_string(args[0]);
    let current_file = vm
        .current_chunk()
        .and_then(|chunk| {
            let chunk = chunk.borrow();
            if chunk.filename.is_empty() { None } else { Some(PathBuf::from(&chunk.filename)) }
        })
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let base_dir = current_file.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));

    let (source, source_path) = match find_on_disk(&include_path, &base_dir) {
        Some(file) => (
            fs::read_to_string(&file).map_err(|e| format!("Failed to read include file {}: {e}", file.display()))?,
            file.to_string_lossy().to_string(),
        ),
        None => match find_resource(&include_path) {
            Some(rel) => {
                let bytes = resources::read(&rel)?;
                (String::from_utf8(bytes).map_err(|_| format!("Include resource {rel} is not UTF-8 text"))?, format!("resources/{rel}"))
            }
            None => return Err(format!("Include file not found: {}", base_dir.join(&include_path).display())),
        },
    };

    let is_template = source_path.ends_with(".bxm");
    let ast = if is_template { parser::parse_bxm(&source, Some(&source_path)) } else { parser::parse(&source, Some(&source_path)) }
        .map_err(|e| format!("Parse error in include {source_path}: {e}"))?;
    let chunk = Compiler::new(&source_path)
        .compile(&ast, &source)
        .map_err(|e| format!("Compile error in include {source_path}: {e}"))?;

    vm.interpret_chunk_with_receiver(chunk, None)?;
    Ok(BxValue::new_null())
}

fn with_default_extension(path: &Path) -> Option<PathBuf> {
    if path.exists() {
        return Some(path.to_path_buf());
    }
    if path.extension().is_none() {
        return ["bxs", "bx"].iter().map(|ext| path.with_extension(ext)).find(|p| p.exists());
    }
    None
}

fn find_on_disk(include_path: &str, base_dir: &Path) -> Option<PathBuf> {
    let raw = Path::new(include_path);
    if raw.is_absolute() {
        return with_default_extension(raw);
    }
    with_default_extension(&base_dir.join(raw)).or_else(|| with_default_extension(&std::env::current_dir().ok()?.join(raw)))
}

/// The resource path of an include that is not on disk, with `.bxs` and `.bx` tried like on disk.
fn find_resource(include_path: &str) -> Option<String> {
    let path = include_path.trim_start_matches('/');
    let mut candidates = vec![path.to_string()];
    if Path::new(path).extension().is_none() {
        candidates.push(format!("{path}.bxs"));
        candidates.push(format!("{path}.bx"));
    }
    candidates.into_iter().find(|c| resources::info(c).is_ok_and(|entry| !entry.is_dir))
}
