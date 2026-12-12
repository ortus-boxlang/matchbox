//! `resourceRead`, `resourceReadBinary`, `resourceExists`, `resourceInfo`, `resourceList`: the files
//! packed with the program (see `crate::resources`).
//!
//! They mirror the file BIFs, so code moves between the disk and the resources with the same
//! arguments: `resourceRead` is `fileRead`, `resourceReadBinary` is `fileReadBinary`,
//! `resourceExists` is `fileExists` and `directoryExists` in one, `resourceInfo` is `fileInfo` and
//! `resourceList` is `directoryList`.

use std::time::SystemTime;

use super::listing::{optional_bool, EntryFilter, SortDirective};
use crate::resources::{self, Entry};
use crate::types::{BxVM, BxValue};

fn path_arg(vm: &mut dyn BxVM, args: &[BxValue], bif: &str) -> Result<String, String> {
    if args.is_empty() {
        return Err(format!("{bif}() expects a resource path"));
    }
    Ok(vm.to_string(args[0]))
}

/// An optional text argument; a missing or null one is `default`.
fn optional_text(vm: &mut dyn BxVM, value: Option<&BxValue>, default: &str) -> String {
    value.filter(|v| !v.is_null()).map_or_else(|| default.to_string(), |v| vm.to_string(*v))
}

/// Implements `resourceRead( path, [charset] )`.
///
/// Returns the resource as text. Without `charset` the bytes must be UTF-8. With one (`UTF-8`,
/// `US-ASCII`, `ISO-8859-1`, `windows-1252`, ignoring case) they are decoded in that charset, and a
/// byte the charset cannot hold becomes U+FFFD, as `fileOpen()` reads do.
///
/// # Errors
/// Returns an error when no path is given, when the resource does not exist or is a folder, when it is
/// not valid UTF-8 and no other charset is given, or when the charset is unknown (or is not UTF-8 in a
/// build without `bif-io`).
pub fn resource_read(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let path = path_arg(vm, args, "resourceRead")?;
    let charset = optional_text(vm, args.get(1), "");
    let bytes = resources::read(&path)?;
    let text = decode(&path, bytes, charset.trim())?;
    Ok(BxValue::new_ptr(vm.string_new(text)))
}

/// Decodes the bytes of resource `path` as `charset` (`""` or UTF-8 is strict UTF-8).
///
/// # Errors
/// Returns an error when the bytes are not valid UTF-8 for a UTF-8 read, or the charset is unknown.
fn decode(path: &str, bytes: Vec<u8>, charset: &str) -> Result<String, String> {
    if charset.is_empty() || matches!(charset.to_ascii_lowercase().as_str(), "utf-8" | "utf8") {
        return String::from_utf8(bytes)
            .map_err(|_| format!("Resource {path} is not UTF-8 text; read it with resourceReadBinary() or give its charset"));
    }
    #[cfg(feature = "bif-io")]
    {
        use super::file_handle::Charset;
        let charset = Charset::from_name(charset)
            .ok_or_else(|| format!("The charset [{charset}] is not supported; use UTF-8, US-ASCII, ISO-8859-1 or windows-1252"))?;
        Ok(charset.decode_all(&bytes))
    }
    #[cfg(not(feature = "bif-io"))]
    {
        let _ = bytes;
        Err(format!("The charset [{charset}] needs a build with the bif-io feature; only UTF-8 is available"))
    }
}

/// Implements `resourceReadBinary( path )`: the resource as binary.
///
/// # Errors
/// Returns an error when no path is given, or the resource does not exist or is a folder.
pub fn resource_read_binary(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let path = path_arg(vm, args, "resourceReadBinary")?;
    let bytes = resources::read(&path)?;
    Ok(BxValue::new_ptr(vm.bytes_new(bytes)))
}

/// Implements `resourceExists( path )`: whether `path` is a resource file or a folder of resources.
///
/// The path is matched ignoring case. Use `resourceInfo( path ).is_directory` to tell a folder from a file.
///
/// # Errors
/// Returns an error when no path is given, or when the files cannot be indexed (see [`resources::exists`]).
pub fn resource_exists(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let path = path_arg(vm, args, "resourceExists")?;
    Ok(BxValue::new_bool(resources::exists(&path)?))
}

/// Implements `resourceInfo( path )`, the `fileInfo()` of a resource.
///
/// Returns a struct with `name`, `path` (the path to give `resourceRead()`, in the spelling the file
/// has), `size` in bytes (0 for a folder), `type` (`"Dir"` or `"File"`), `is_directory`, `is_file` and
/// `lastModified`. `lastModified` is a date for a file read from a folder, and null for a packed file
/// or a folder, which have no modification time.
///
/// # Errors
/// Returns an error when no path is given, or the path is not a resource or a folder of resources.
pub fn resource_info(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let path = path_arg(vm, args, "resourceInfo")?;
    let entry = resources::info(&path)?;
    let info = vm.struct_new();
    let name = vm.string_new(entry.name().to_string());
    vm.struct_set(info, "name", BxValue::new_ptr(name));
    let full = vm.string_new(entry.full_path());
    vm.struct_set(info, "path", BxValue::new_ptr(full));
    vm.struct_set(info, "size", BxValue::new_number(entry.size as f64));
    let kind = vm.string_new(if entry.is_dir { "Dir" } else { "File" }.to_string());
    vm.struct_set(info, "type", BxValue::new_ptr(kind));
    vm.struct_set(info, "is_directory", BxValue::new_bool(entry.is_dir));
    vm.struct_set(info, "is_file", BxValue::new_bool(!entry.is_dir));
    let modified = match entry.modified {
        Some(time) => BxValue::new_ptr(vm.datetime_new(time.into())),
        None => BxValue::new_null(),
    };
    vm.struct_set(info, "lastModified", modified);
    Ok(BxValue::new_ptr(info))
}

/// Implements `resourceList( [path], recurse, listInfo, filter, sort, type )`, the `directoryList()`
/// of the resources.
///
/// The folders listed are the ones implied by the resource paths. The arguments are
/// `directoryList()`'s, with these defaults:
///
/// - `path` (default `""`, the top) is the folder to list; `"@module"` or `"dir@module"` lists a module.
/// - `recurse` (default `false`) also lists what is in the folders below. It was always on before
///   `resourceList()` took arguments; pass `true` for the old result.
/// - `listInfo` (default `"path"`) is `"path"` or `"array"` (the paths to give `resourceRead()`),
///   `"name"` (the last path component) or `"query"` (columns `name`, `size`, `type`,
///   `dateLastModified`, `attributes`, `mode`, `directory`, as `directoryList()`; `dateLastModified`
///   is null for a packed file and `attributes` is `R`).
/// - `filter` is a glob string (`"*.bxm"`, `"*.json|*.toml"`) matched against the name, or a closure
///   called with the path; see [`EntryFilter`].
/// - `sort` (default `"name"`) is `name`, `size`, `date` or `type`, optionally followed by `asc` or
///   `desc`. Names compare case-sensitively and ties fall back to the path. A resource with no
///   modification time sorts as the oldest.
/// - `type` (default `"all"`) keeps only `"file"` or `"dir"` entries.
///
/// A path that is not a folder lists nothing.
///
/// # Errors
/// Returns an error when the path holds `..`, when the files cannot be indexed (two folders with the
/// same path, two paths differing only by case), when the filter is not a valid glob or its closure
/// fails, or when `listInfo` is `"query"` on `wasm32`.
pub fn resource_list(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let dir = optional_text(vm, args.first(), "");
    let recurse = optional_bool(args.get(1), false);
    let list_info = optional_text(vm, args.get(2), "path").to_lowercase();
    let filter = EntryFilter::from_argument(vm, args.get(3))?;
    let sort = SortDirective::parse(&optional_text(vm, args.get(4), "name"));
    let item_type = optional_text(vm, args.get(5), "all").to_lowercase();

    let mut entries = Vec::new();
    for entry in resources::list(&dir, recurse)? {
        let wanted = match item_type.as_str() {
            "file" => !entry.is_dir,
            "dir" | "directory" => entry.is_dir,
            _ => true,
        };
        if wanted && filter.matches(vm, entry.name(), &entry.full_path())? {
            entries.push(entry);
        }
    }
    entries.sort_by(|left, right| {
        sort.apply(match sort.column.as_str() {
            "size" => left.size.cmp(&right.size),
            "date" | "datelastmodified" => modified(left).cmp(&modified(right)),
            "type" => left.is_dir.cmp(&right.is_dir),
            _ => left.name().cmp(right.name()),
        })
        .then_with(|| left.path.cmp(&right.path))
    });

    if list_info == "query" {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let query = entries_to_query(&entries);
            let id = vm.native_object_new(std::rc::Rc::new(std::cell::RefCell::new(crate::datasource::BxQuery::from_result(query))));
            return Ok(BxValue::new_ptr(id));
        }
        #[cfg(target_arch = "wasm32")]
        {
            return Err("resourceList(query) is not available in this build".to_string());
        }
    }

    let array = vm.array_new();
    for entry in entries {
        let text = if list_info == "name" { entry.name().to_string() } else { entry.full_path() };
        let s = vm.string_new(text);
        vm.array_push(array, BxValue::new_ptr(s));
    }
    Ok(BxValue::new_ptr(array))
}

/// The modification time of `entry`, the Unix epoch when it has none.
fn modified(entry: &Entry) -> SystemTime {
    entry.modified.unwrap_or(SystemTime::UNIX_EPOCH)
}

/// The query of a listing, in the columns of `directoryList( listInfo = "query" )`.
#[cfg(not(target_arch = "wasm32"))]
fn entries_to_query(entries: &[Entry]) -> crate::datasource::traits::QueryResult {
    use super::listing::{listing_query, ListingRow};
    let rows = entries
        .iter()
        .map(|entry| ListingRow {
            name: entry.name().to_string(),
            size: entry.size,
            is_dir: entry.is_dir,
            modified: entry.modified.map(|time| chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339()),
            attributes: "R".to_string(),
            directory: entry.directory(),
        })
        .collect();
    listing_query(rows)
}
