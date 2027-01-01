#[cfg(feature = "bif-zip")]
use crate::types::{BxVM, BxValue};
#[cfg(feature = "bif-zip")]
use std::fs;
#[cfg(feature = "bif-zip")]
use std::io::Read;
#[cfg(feature = "bif-zip")]
use std::io::Write;
#[cfg(feature = "bif-zip")]
use std::path::Path;

#[cfg(feature = "bif-zip")]
pub fn zip_extract(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("extract() expects format, source, and destination".to_string());
    }
    let format = args
        .first()
        .filter(|value| !value.is_null())
        .map(|value| vm.to_string(*value))
        .unwrap_or_default();
    let zip_file_str = vm.to_string(args[1]);
    let dest_dir_str = vm.to_string(args[2]);

    if !format.is_empty() {
        if !is_zip_format(&format) {
            extract_tar_like(&zip_file_str, &dest_dir_str, &format)?;
            return Ok(BxValue::new_bool(true));
        }
    } else if !is_zip_format(&zip_file_str) {
        extract_tar_like(&zip_file_str, &dest_dir_str, "")?;
        return Ok(BxValue::new_bool(true));
    }

    let entry_paths = entry_paths_arg(vm, args.get(6).copied());
    let file =
        fs::File::open(&zip_file_str).map_err(|e| format!("Failed to open zip file: {}", e))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Invalid zip archive: {}", e))?;

    for i in 0..archive.len() {
        let mut file = archive
            .by_index(i)
            .map_err(|e| format!("Failed to read file from zip: {}", e))?;
        if !entry_paths.is_empty()
            && !entry_paths.iter().any(|path| entry_matches(file.name(), path))
        {
            continue;
        }
        let outpath = match file.enclosed_name() {
            Some(path) => Path::new(&dest_dir_str).join(path),
            None => continue,
        };

        if (*file.name()).ends_with('/') {
            fs::create_dir_all(&outpath)
                .map_err(|e| format!("Failed to create directory: {}", e))?;
        } else {
            if let Some(p) = outpath.parent() {
                if !p.exists() {
                    fs::create_dir_all(p)
                        .map_err(|e| format!("Failed to create directory: {}", e))?;
                }
            }
            let mut outfile =
                fs::File::create(&outpath).map_err(|e| format!("Failed to create file: {}", e))?;
            std::io::copy(&mut file, &mut outfile)
                .map_err(|e| format!("Failed to copy file: {}", e))?;
        }

        // Get and Set permissions
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(mode) = file.unix_mode() {
                fs::set_permissions(&outpath, fs::Permissions::from_mode(mode))
                    .map_err(|e| format!("Failed to set permissions: {}", e))?;
            }
        }
    }

    Ok(BxValue::new_bool(true))
}

/// The `entryPaths` of `extract()`: one path or an array of paths, as in BoxLang. None (or null) extracts every entry.
#[cfg(feature = "bif-zip")]
fn entry_paths_arg(vm: &mut dyn BxVM, value: Option<BxValue>) -> Vec<String> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Vec::new();
    };
    let items: Vec<String> = match value.as_gc_id() {
        Some(id) if vm.is_array_value(value) => (0..vm.array_len(id))
            .map(|index| {
                let item = vm.array_get(id, index);
                vm.to_string(item)
            })
            .collect(),
        _ => vec![vm.to_string(value)],
    };
    items
        .into_iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

/// Whether the zip entry `name` is `path` or lies inside the folder `path`.
///
/// # Examples
/// `entry_matches( "data/sub/c.txt", "data/sub" )` and `entry_matches( "data/a.txt", "data/a.txt" )` are true;
/// `entry_matches( "data/subway.txt", "data/sub" )` is false.
#[cfg(feature = "bif-zip")]
fn entry_matches(name: &str, path: &str) -> bool {
    let folder = path.trim_end_matches('/');
    name == path || name.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
}

/// Implements `compress( format, source, destination, includeBaseFolder, overwrite, prefix, filter, recurse, compressionLevel, modified )`.
///
/// Entries are added in path order, so the same files always give the same entry order. The MatchBox extension at position 10,
/// `modified` (a date, epoch milliseconds or an RFC 3339 string), makes the archive reproducible: every entry carries that time,
/// files get mode 0644 (0755 when executable on Unix) and folders 0755, and tar entries get owner and group 0 with no names. The
/// same files and the same `modified` then give the same bytes on every run.
///
/// # Errors
/// Fails when the source is missing, the destination exists without `overwrite`, `modified` is not a date (or is before 1980 for
/// a zip, which cannot store it), the format is unknown, or a file cannot be read or written.
#[cfg(feature = "bif-zip")]
pub fn zip_compress(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("compress() expects format, source, and destination".to_string());
    }
    let format = args
        .first()
        .filter(|value| !value.is_null())
        .map(|value| vm.to_string(*value))
        .unwrap_or_default();
    let source_str = vm.to_string(args[1]);
    let dest_str = vm.to_string(args[2]);
    let include_base_folder = args.get(3).map(|value| value.as_bool()).unwrap_or(true);
    let overwrite = args.get(4).map(|value| value.as_bool()).unwrap_or(false);
    let modified = match args.get(9).filter(|value| !value.is_null()) {
        Some(value) => {
            let text = vm.to_string(*value);
            if text.is_empty() {
                None
            } else {
                Some(
                    super::parse_datetime_input(&text, None, None)
                        .map_err(|e| format!("compress() modified is not a date: {}", e))?
                        .timestamp(),
                )
            }
        }
        None => None,
    };

    let source_path = Path::new(&source_str);
    if !source_path.exists() {
        return Err(format!("Source path does not exist: {}", source_str));
    }

    let dest_path = Path::new(&dest_str);
    if dest_path.exists() && !overwrite {
        return Err(format!("Destination already exists: {}", dest_str));
    }

    let format = if format.is_empty() {
        archive_format_from_path(&dest_str)
    } else {
        format.to_ascii_lowercase()
    };

    if !is_zip_format(&format) {
        if is_raw_bzip_format(&format) {
            write_bzip_file(source_path, dest_path)?;
            return Ok(BxValue::new_ptr(vm.string_new(dest_str)));
        }
        write_tar_archive(
            source_path,
            dest_path,
            include_base_folder,
            modified,
            &format,
        )?;
        return Ok(BxValue::new_ptr(vm.string_new(dest_str)));
    }

    let entries = archive_entries(source_path, include_base_folder)?;
    let modified = modified.map(zip_time).transpose()?;
    let file =
        fs::File::create(&dest_path).map_err(|e| format!("Failed to create zip file: {}", e))?;
    let mut zip = zip::ZipWriter::new(file);
    for entry in entries.iter().filter(|entry| !entry.directory) {
        // fs::metadata follows a link, so a linked file is sized by what it points at
        let size = fs::metadata(&entry.path)
            .map_err(|e| format!("Failed to read file: {}", e))?
            .len();
        let mut options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(needs_zip64(size));
        if let Some(time) = modified {
            options = options
                .last_modified_time(time)
                .unix_permissions(entry_mode(entry));
        }
        zip.start_file(entry.name.as_str(), options)
            .map_err(|e| format!("Failed to start file in zip: {}", e))?;
        // Copy the file through in pieces so a large file is never held in memory whole.
        let mut source_file =
            fs::File::open(&entry.path).map_err(|e| format!("Failed to read file: {}", e))?;
        std::io::copy(&mut source_file, &mut zip)
            .map_err(|e| format!("Failed to write to zip: {}", e))?;
    }

    zip.finish()
        .map_err(|e| format!("Failed to finalize zip: {}", e))?;
    Ok(BxValue::new_ptr(vm.string_new(dest_str)))
}

/// Whether a file of `size` bytes needs a ZIP64 entry.
///
/// A plain zip entry records sizes in 32 bits, so a file of 4 GiB or more must be written as ZIP64, or the zip
/// writer stops with "Large file option has not been set". Smaller files keep the plain entry every unzip reads.
#[cfg(feature = "bif-zip")]
fn needs_zip64(size: u64) -> bool {
    size >= u64::from(u32::MAX)
}

/// One file or folder that `compress()` puts in an archive.
#[cfg(feature = "bif-zip")]
struct ArchiveEntry {
    /// The entry's name in the archive, with `/` between folders.
    name: String,
    /// Where the entry is on disk.
    path: std::path::PathBuf,
    /// Whether the entry is a folder.
    directory: bool,
}

/// The entries of an archive made from `source`, sorted by name.
///
/// A file source is one entry named after the file. A folder source gives every folder and file below it; with
/// `include_base_folder` their names start with the folder's own name, and the folder itself is an entry too.
///
/// # Errors
/// Fails when the source has no file name or a path cannot be made relative to the source.
#[cfg(feature = "bif-zip")]
fn archive_entries(source: &Path, include_base_folder: bool) -> Result<Vec<ArchiveEntry>, String> {
    let mut entries = Vec::new();
    if source.is_file() {
        let name = source
            .file_name()
            .ok_or_else(|| "Archive source has no file name".to_string())?;
        entries.push(ArchiveEntry {
            name: name.to_string_lossy().to_string(),
            path: source.to_path_buf(),
            directory: false,
        });
        return Ok(entries);
    }
    let base = if include_base_folder {
        source.parent().unwrap_or(source)
    } else {
        source
    };
    for entry in walkdir::WalkDir::new(source)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if path == source && !include_base_folder {
            continue;
        }
        let relative = path
            .strip_prefix(base)
            .map_err(|e| format!("Path error: {}", e))?;
        let name = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("/");
        if name.is_empty() {
            continue;
        }
        entries.push(ArchiveEntry {
            name,
            path: path.to_path_buf(),
            directory: path.is_dir(),
        });
    }
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(entries)
}

/// The mode a reproducible archive gives an entry: 0755 for a folder or a file executable on Unix, otherwise 0644.
#[cfg(feature = "bif-zip")]
fn entry_mode(entry: &ArchiveEntry) -> u32 {
    if entry.directory {
        return 0o755;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(&entry.path)
            .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
        {
            return 0o755;
        }
    }
    0o644
}

/// The zip timestamp for `seconds` since the Unix epoch, in UTC.
///
/// # Errors
/// Fails for a time a zip cannot store (before 1980 or after 2107).
#[cfg(feature = "bif-zip")]
fn zip_time(seconds: i64) -> Result<zip::DateTime, String> {
    use chrono::{Datelike, Timelike};
    let time = chrono::DateTime::from_timestamp(seconds, 0)
        .ok_or_else(|| "compress() modified is out of range".to_string())?;
    zip::DateTime::from_date_and_time(
        time.year() as u16,
        time.month() as u8,
        time.day() as u8,
        time.hour() as u8,
        time.minute() as u8,
        time.second() as u8,
    )
    .map_err(|_| "compress() modified must be between 1980 and 2107 for a zip".to_string())
}

#[cfg(feature = "bif-zip")]
fn is_zip_format(format: &str) -> bool {
    let format = format.to_ascii_lowercase();
    format.is_empty() || format == "zip" || format.ends_with(".zip")
}

#[cfg(feature = "bif-zip")]
fn is_raw_bzip_format(format: &str) -> bool {
    matches!(format.to_ascii_lowercase().as_str(), "bzip" | "bzip2")
}

#[cfg(feature = "bif-zip")]
fn archive_format_from_path(path: &str) -> String {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        "tgz".to_string()
    } else if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") {
        "tbz2".to_string()
    } else if lower.ends_with(".tar.bz") || lower.ends_with(".tbz") {
        "tbz".to_string()
    } else if lower.ends_with(".tar") {
        "tar".to_string()
    } else if lower.ends_with(".bz2") {
        "bzip2".to_string()
    } else {
        "zip".to_string()
    }
}

/// Writes a tar archive of the entries of `source` (see [`archive_entries`]) into `writer` and returns the writer.
///
/// Files are streamed from disk, so memory use does not grow with their size. With `modified` (seconds since the Unix epoch)
/// every entry carries that time, the mode from [`entry_mode`] and owner and group 0 with no names, so the same files give
/// the same bytes; without it entries keep what the file system says.
///
/// # Errors
/// Returns an error when an entry cannot be read or written.
#[cfg(feature = "bif-zip")]
fn write_tar<W: Write>(
    writer: W,
    source: &Path,
    include_base_folder: bool,
    modified: Option<i64>,
) -> Result<W, String> {
    let mut builder = tar::Builder::new(writer);
    for entry in archive_entries(source, include_base_folder)? {
        match modified {
            None if entry.directory => builder.append_dir(&entry.name, &entry.path),
            None => builder.append_path_with_name(&entry.path, &entry.name),
            Some(seconds) => {
                let mut header = tar::Header::new_gnu();
                header.set_mtime(seconds.max(0) as u64);
                header.set_mode(entry_mode(&entry));
                header.set_uid(0);
                header.set_gid(0);
                if entry.directory {
                    header.set_entry_type(tar::EntryType::Directory);
                    header.set_size(0);
                    builder.append_data(&mut header, &entry.name, std::io::empty())
                } else {
                    let file = fs::File::open(&entry.path)
                        .map_err(|e| format!("Failed to read file: {}", e))?;
                    let size = file
                        .metadata()
                        .map_err(|e| format!("Failed to read file: {}", e))?
                        .len();
                    header.set_entry_type(tar::EntryType::Regular);
                    header.set_size(size);
                    builder.append_data(&mut header, &entry.name, file)
                }
            }
        }
        .map_err(|e| format!("Failed to add archive entry: {}", e))?;
    }
    builder
        .into_inner()
        .map_err(|e| format!("Failed to finalize archive: {}", e))
}

/// Writes a tar archive of `source` to `destination`, compressed as `format` says (`tar`, gzip or bzip2).
///
/// The archive is streamed to the file, never built in memory.
///
/// # Errors
/// Returns an error for an unknown format, or when the archive cannot be written.
#[cfg(feature = "bif-zip")]
fn write_tar_archive(
    source: &Path,
    destination: &Path,
    include_base_folder: bool,
    modified: Option<i64>,
    format: &str,
) -> Result<(), String> {
    let format = format.to_ascii_lowercase();
    let create = || {
        fs::File::create(destination)
            .map(std::io::BufWriter::new)
            .map_err(|e| format!("Failed to create archive: {}", e))
    };
    let mut output = match format.as_str() {
        "tar" => write_tar(create()?, source, include_base_folder, modified)?,
        "tgz" | "gz" | "gzip" | "targz" => {
            use flate2::{Compression, write::GzEncoder};
            let encoder = GzEncoder::new(create()?, Compression::default());
            write_tar(encoder, source, include_base_folder, modified)?
                .finish()
                .map_err(|e| format!("Failed to finalize archive: {}", e))?
        }
        "tbz" | "tbz2" | "tar.bz" | "tar.bz2" | "bzip" | "bzip2" => {
            use bzip2::{Compression, write::BzEncoder};
            let encoder = BzEncoder::new(create()?, Compression::default());
            write_tar(encoder, source, include_base_folder, modified)?
                .finish()
                .map_err(|e| format!("Failed to finalize archive: {}", e))?
        }
        other => return Err(format!("Unsupported archive format: {}", other)),
    };
    output
        .flush()
        .map_err(|e| format!("Failed to finalize archive: {}", e))
}

/// Compresses the single file `source` to `destination` with bzip2, streaming it through the encoder.
///
/// # Errors
/// Returns an error when the source cannot be read or the destination cannot be written.
#[cfg(feature = "bif-zip")]
fn write_bzip_file(source: &Path, destination: &Path) -> Result<(), String> {
    use bzip2::{Compression, write::BzEncoder};
    let mut input =
        fs::File::open(source).map_err(|e| format!("Failed to read source file: {}", e))?;
    let output = fs::File::create(destination)
        .map(std::io::BufWriter::new)
        .map_err(|e| format!("Failed to create archive: {}", e))?;
    let mut encoder = BzEncoder::new(output, Compression::default());
    std::io::copy(&mut input, &mut encoder)
        .map_err(|e| format!("Failed to compress archive: {}", e))?;
    encoder
        .finish()
        .map_err(|e| format!("Failed to finalize archive: {}", e))?
        .flush()
        .map_err(|e| format!("Failed to finalize archive: {}", e))
}

#[cfg(feature = "bif-zip")]
fn extract_tar_like(source: &str, destination: &str, format: &str) -> Result<(), String> {
    let bytes = fs::read(source).map_err(|e| format!("Failed to open archive: {}", e))?;
    let format = if format.is_empty() {
        archive_format_from_path(source)
    } else {
        format.to_ascii_lowercase()
    };
    if is_raw_bzip_format(&format) {
        use bzip2::read::BzDecoder;
        let mut decoded = Vec::new();
        BzDecoder::new(bytes.as_slice())
            .read_to_end(&mut decoded)
            .map_err(|e| format!("Failed to decompress archive: {}", e))?;
        fs::create_dir_all(destination)
            .map_err(|e| format!("Failed to create destination: {}", e))?;
        let name = Path::new(source)
            .file_stem()
            .ok_or_else(|| "Archive source has no file name".to_string())?;
        fs::write(Path::new(destination).join(name), decoded)
            .map_err(|e| format!("Failed to extract archive: {}", e))?;
        return Ok(());
    }
    let mut tar_bytes = Vec::new();
    match format.as_str() {
        "tar" => tar_bytes = bytes,
        "tgz" | "gz" | "gzip" | "targz" => {
            use flate2::read::GzDecoder;
            GzDecoder::new(bytes.as_slice())
                .read_to_end(&mut tar_bytes)
                .map_err(|e| format!("Failed to decompress archive: {}", e))?;
        }
        "tbz" | "tbz2" | "tar.bz" | "tar.bz2" | "bzip" | "bzip2" => {
            use bzip2::read::BzDecoder;
            BzDecoder::new(bytes.as_slice())
                .read_to_end(&mut tar_bytes)
                .map_err(|e| format!("Failed to decompress archive: {}", e))?;
        }
        other => return Err(format!("Unsupported archive format: {}", other)),
    }
    fs::create_dir_all(destination).map_err(|e| format!("Failed to create destination: {}", e))?;
    tar::Archive::new(tar_bytes.as_slice())
        .unpack(destination)
        .map_err(|e| format!("Failed to extract archive: {}", e))
}

#[cfg(feature = "bif-zip")]
pub fn zip_is_zip_file(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("isZipFile() expects 1 argument: (path)".to_string());
    }
    let path_str = vm.to_string(args[0]);
    let path = Path::new(&path_str);
    if !path.exists() {
        return Ok(BxValue::new_bool(false));
    }
    match fs::File::open(path) {
        Ok(file) => match zip::ZipArchive::new(file) {
            Ok(_) => Ok(BxValue::new_bool(true)),
            Err(_) => Ok(BxValue::new_bool(false)),
        },
        Err(_) => Ok(BxValue::new_bool(false)),
    }
}

#[cfg(all(test, feature = "bif-zip"))]
mod zip64_tests {
    use super::needs_zip64;

    #[test]
    fn files_of_four_gib_or_more_are_zip64() {
        assert!(!needs_zip64(0));
        assert!(!needs_zip64(u64::from(u32::MAX) - 1));
        assert!(needs_zip64(u64::from(u32::MAX)));
        assert!(needs_zip64(19_000 * 1024 * 1024));
    }
}
