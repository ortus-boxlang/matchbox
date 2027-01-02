//! The `multipart/form-data` body of a request with files, built as BoxLang's `HttpRequestMultipartBody` builds it.

/// One part of a multipart body.
pub(super) enum Part {
    /// A form field: sent as `text/plain; charset=UTF-8`.
    Field {
        /// The field name.
        name: String,
        /// The field value.
        value: String,
    },
    /// A file: its bytes with its MIME type and file name.
    File {
        /// The field name.
        name: String,
        /// The file name sent in `Content-Disposition`.
        filename: String,
        /// The MIME type, `application/octet-stream` when unknown.
        content_type: String,
        /// The file's bytes.
        bytes: Vec<u8>,
    },
}

/// Builds the body of `parts` with a random boundary and returns `( content type, body )`.
pub(super) fn build(parts: &[Part]) -> (String, Vec<u8>) {
    let boundary = uuid::Uuid::new_v4().simple().to_string();
    (format!("multipart/form-data; boundary={boundary}"), build_with(parts, &boundary))
}

/// [`build`] with a fixed boundary.
fn build_with(parts: &[Part], boundary: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match part {
            Part::Field { name, value } => {
                out.extend_from_slice(format!("Content-Disposition: form-data; name=\"{name}\"\r\n").as_bytes());
                out.extend_from_slice(b"Content-Type: text/plain; charset=UTF-8\r\n\r\n");
                out.extend_from_slice(value.as_bytes());
            }
            Part::File { name, filename, content_type, bytes } => {
                out.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\n").as_bytes(),
                );
                out.extend_from_slice(format!("Content-Type: {content_type}\r\n").as_bytes());
                out.extend_from_slice(b"Content-Transfer-Encoding: binary\r\n\r\n");
                out.extend_from_slice(bytes);
            }
        }
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fields and files are written in order with BoxLang's part headers.
    #[test]
    fn body_layout() {
        let parts = vec![
            Part::File {
                name: "f".into(),
                filename: "a.txt".into(),
                content_type: "text/plain".into(),
                bytes: b"hi".to_vec(),
            },
            Part::Field { name: "x".into(), value: "1".into() },
        ];
        let body = String::from_utf8(build_with(&parts, "B")).unwrap();
        assert_eq!(
            body,
            "--B\r\nContent-Disposition: form-data; name=\"f\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\
             Content-Transfer-Encoding: binary\r\n\r\nhi\r\n--B\r\nContent-Disposition: form-data; name=\"x\"\r\n\
             Content-Type: text/plain; charset=UTF-8\r\n\r\n1\r\n--B--\r\n"
        );
        let (content_type, _) = build(&parts);
        assert!(content_type.starts_with("multipart/form-data; boundary="));
    }
}
