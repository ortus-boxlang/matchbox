//! The MIME type of a file, from its extension. `fileGetMimeType()` and `http()` file uploads share it.

/// The MIME type of a lowercase file extension, or `None` when the table does not know it.
pub(crate) fn for_extension(extension: &str) -> Option<&'static str> {
    match extension {
        "html" | "htm" => Some("text/html"),
        "css" => Some("text/css"),
        "js" | "mjs" => Some("application/javascript"),
        "json" => Some("application/json"),
        "xml" => Some("application/xml"),
        "txt" => Some("text/plain"),
        "csv" => Some("text/csv"),
        "pdf" => Some("application/pdf"),
        "zip" => Some("application/zip"),
        "gz" | "gzip" => Some("application/gzip"),
        "tar" => Some("application/x-tar"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "svg" => Some("image/svg+xml"),
        "webp" => Some("image/webp"),
        "ico" => Some("image/x-icon"),
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "mp4" => Some("video/mp4"),
        "webm" => Some("video/webm"),
        "woff" => Some("font/woff"),
        "woff2" => Some("font/woff2"),
        "ttf" => Some("font/ttf"),
        "otf" => Some("font/otf"),
        "doc" => Some("application/msword"),
        "docx" => Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
        "xls" => Some("application/vnd.ms-excel"),
        "xlsx" => Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        "ppt" => Some("application/vnd.ms-powerpoint"),
        "pptx" => Some("application/vnd.openxmlformats-officedocument.presentationml.presentation"),
        "bxs" | "bx" => Some("text/plain"),
        "rs" => Some("text/plain"),
        "java" => Some("text/plain"),
        "md" => Some("text/markdown"),
        "yaml" | "yml" => Some("application/x-yaml"),
        "toml" => Some("application/toml"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::for_extension;

    /// A known extension has its type and an unknown one has none.
    #[test]
    fn known_and_unknown_extensions() {
        assert_eq!(for_extension("png"), Some("image/png"));
        assert_eq!(for_extension("txt"), Some("text/plain"));
        assert_eq!(for_extension("nope"), None);
    }
}
