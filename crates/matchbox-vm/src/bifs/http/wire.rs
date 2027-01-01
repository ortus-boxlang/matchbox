//! Pure rules for reading an HTTP response the way BoxLang does, ported from `HttpResponseHelper`,
//! `HttpStatusReasons` and `FileSystemUtil.isBinaryMimeType`. Nothing here touches the VM; [`super::result`]
//! turns these answers into the result struct.

/// The reason phrase BoxLang gives a status code, `Unknown Status` for a code it does not list.
pub(super) fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocol",
        102 => "Processing",
        103 => "Early Hints",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        207 => "Multi Status",
        208 => "Already Reported",
        226 => "IM Used",
        300 => "Multiple Choice",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        305 => "Use Proxy",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Payload Too Long",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        417 => "Expectation Failed",
        418 => "I'm a Teapot",
        421 => "Misdirected Request",
        422 => "Unprocessable Entity",
        423 => "Locked",
        424 => "Failed Dependency",
        425 => "Too Early",
        426 => "Upgrade Required",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        451 => "Unavailable for Legal Reasons",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        506 => "Variant Also Negotiates",
        507 => "Insufficient Storage",
        508 => "Loop Detected",
        510 => "Not Extended",
        511 => "Network Authentication Required",
        _ => "Unknown Status",
    }
}

/// Response headers grouped by name, in the order the names first appeared, each with its values in order.
pub(super) type HeaderGroups = Vec<(String, Vec<String>)>;

/// Groups raw `(name, value)` pairs by case-insensitive name, skipping the HTTP/2 `:status` pseudo-header.
pub(super) fn group_headers(pairs: &[(String, String)]) -> HeaderGroups {
    let mut groups: HeaderGroups = Vec::new();
    for (name, value) in pairs {
        if name == ":status" {
            continue;
        }
        match groups.iter_mut().find(|(existing, _)| existing.eq_ignore_ascii_case(name)) {
            Some((_, values)) => values.push(value.clone()),
            None => groups.push((name.clone(), vec![value.clone()])),
        }
    }
    groups
}

/// The first value of the header `name`, matched case-insensitively.
pub(super) fn first_header<'a>(groups: &'a HeaderGroups, name: &str) -> Option<&'a str> {
    groups
        .iter()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
        .and_then(|(_, values)| values.first())
        .map(String::as_str)
}

/// The `header` string of a result: the status line, then every `Name: value` pair sorted by name, joined by
/// spaces. `groups` already holds the `HTTP_Version`, `status_code` and `explanation` entries BoxLang adds.
pub(super) fn header_string(status_line: &str, groups: &HeaderGroups) -> String {
    let mut sorted: Vec<&(String, Vec<String>)> = groups.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let pairs: Vec<String> = sorted
        .iter()
        .map(|(name, values)| values.iter().map(|value| format!("{name}: {value}")).collect::<Vec<_>>().join(" "))
        .collect();
    format!("{status_line} {}", pairs.join(" "))
}

/// The `charset=` parameter of a `Content-Type` value: letters, digits and hyphens only, as BoxLang's pattern.
pub(super) fn charset_of(content_type: &str) -> Option<String> {
    let start = content_type.find("charset=")? + "charset=".len();
    let charset: String =
        content_type[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    (!charset.is_empty()).then_some(charset)
}

/// The MIME type of a `Content-Type` value: the part before the first `;`.
pub(super) fn mime_of(content_type: &str) -> &str {
    content_type.split(';').next().unwrap_or("").trim_end()
}

/// Whether BoxLang treats a response as text (`result.text`): no content type, or one that starts with `text`
/// or `message`, or is exactly `application/octet-stream`.
pub(super) fn is_text(content_type: Option<&str>) -> bool {
    match content_type {
        None | Some("") => true,
        Some(value) => {
            let lower = value.to_ascii_lowercase();
            lower.starts_with("text") || lower.starts_with("message") || lower == "application/octet-stream"
        }
    }
}

/// Whether a content type is binary, as `FileSystemUtil.isBinaryMimeType`: it has a subtype, its type is not
/// `text` or `message`, and its subtype does not start with a text suffix such as `json` or `xml`.
pub(super) fn is_binary_mime(content_type: Option<&str>) -> bool {
    const TEXT_SUFFIXES: [&str; 7] = ["json", "xml", "javascript", "plain", "pkcs", "x-x509", "x-pem"];
    let Some(value) = content_type else { return false };
    let mime = value.split(';').next().unwrap_or("");
    let Some((kind, subtype)) = mime.split_once('/') else { return false };
    let kind = kind.to_ascii_lowercase();
    let subtype = subtype.to_ascii_lowercase();
    kind != "text" && kind != "message" && !TEXT_SUFFIXES.iter().any(|suffix| subtype.starts_with(suffix))
}

/// One `Set-Cookie` value read into the columns of `result.cookies`: name, value, path, domain, expires, secure,
/// httpOnly and samesite. `None` when the first part is not exactly one `name=value`.
///
/// As in BoxLang, a flag attribute such as `Secure` reads as `true` and `Max-Age` becomes `expires` in days.
pub(super) fn parse_cookie(text: &str) -> Option<Vec<(String, CookieCell)>> {
    let mut parts = text.split(';');
    let first = parts.next()?;
    let pieces: Vec<&str> = first.split('=').collect();
    if pieces.len() != 2 {
        return None;
    }
    let mut cells: Vec<(String, CookieCell)> =
        vec![("name".into(), CookieCell::Text(pieces[0].into())), ("value".into(), CookieCell::Text(pieces[1].into()))];
    let rest: Vec<&str> = parts.collect();
    if !rest.is_empty() {
        for column in COOKIE_COLUMNS {
            if !cells.iter().any(|(name, _)| name.eq_ignore_ascii_case(column)) {
                cells.push((column.to_string(), CookieCell::Text(String::new())));
            }
        }
    }
    for attribute in rest {
        let pieces: Vec<&str> = attribute.split('=').collect();
        let mut name = pieces[0].trim().to_string();
        let mut value = if pieces.len() == 2 { CookieCell::Text(pieces[1].into()) } else { CookieCell::Flag };
        if name.eq_ignore_ascii_case("max-age") {
            name = "expires".into();
            let seconds = match &value {
                CookieCell::Text(text) => text.trim().parse::<f64>().unwrap_or(f64::NAN),
                CookieCell::Flag => 1.0,
            };
            value = CookieCell::Text(java_double(seconds / 60.0 / 60.0 / 24.0));
        }
        match cells.iter_mut().find(|(existing, _)| existing.eq_ignore_ascii_case(&name)) {
            Some((_, cell)) => *cell = value,
            None => cells.push((name, value)),
        }
    }
    Some(cells)
}

/// The columns of `result.cookies`, in BoxLang's order.
pub(super) const COOKIE_COLUMNS: [&str; 8] =
    ["name", "value", "path", "domain", "expires", "secure", "httpOnly", "samesite"];

/// A cell of the cookies query: text, or `true` for a flag attribute with no value.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum CookieCell {
    /// The attribute's text.
    Text(String),
    /// A flag such as `Secure`, which BoxLang stores as the boolean `true`.
    Flag,
}

/// A double written as Java's `String.valueOf( double )` writes it: always with a decimal point.
fn java_double(value: f64) -> String {
    if value.is_nan() {
        "NaN".into()
    } else if value.fract() == 0.0 && value.abs() < 1e7 {
        format!("{value:.1}")
    } else {
        value.to_string()
    }
}

/// The file name a download is saved under: `outputFile` when set, else the `filename` of the
/// `Content-Disposition` header, else the last segment of the URL path. `None` when there is none.
///
/// A name the server chose keeps only its last path segment, and `.` or `..` is refused, so a response cannot
/// write outside the output directory. BoxLang uses the header's name as it is.
pub(super) fn output_filename(output_file: Option<&str>, disposition: Option<&str>, url_path: &str) -> Option<String> {
    if let Some(file) = output_file.filter(|file| !file.trim().is_empty()) {
        return Some(file.to_string());
    }
    if let Some(disposition) = disposition
        && let Some(start) = disposition.find("filename=")
    {
        let name: String = disposition[start + "filename=".len()..]
            .trim_start_matches('"')
            .chars()
            .take_while(|c| *c != '"' && *c != ';')
            .collect();
        if let Some(name) = plain_name(&name) {
            return Some(name);
        }
    }
    url_path.rsplit('/').find(|segment| !segment.is_empty()).and_then(plain_name)
}

/// The last segment of a server-supplied path, or `None` when it is empty, `.` or `..`.
fn plain_name(name: &str) -> Option<String> {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    (!last.is_empty() && last != "." && last != ".." && !last.contains(':')).then(|| last.to_string())
}

/// URL-encodes `text` as BoxLang's `EncryptionUtil.urlEncode`: Java's `URLEncoder` in UTF-8 with `+` turned
/// into `%20`. Letters, digits and `.-*_` stay as they are.
pub(super) fn url_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.as_bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-' | b'*' | b'_' => out.push(*byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Known and unknown status codes.
    #[test]
    fn reasons() {
        assert_eq!(reason(200), "OK");
        assert_eq!(reason(418), "I'm a Teapot");
        assert_eq!(reason(299), "Unknown Status");
    }

    /// Repeated headers keep their values; names match case-insensitively; `:status` is skipped.
    #[test]
    fn headers_group_by_name() {
        let pairs = vec![
            ("set-cookie".to_string(), "a=1".to_string()),
            (":status".to_string(), "200".to_string()),
            ("Set-Cookie".to_string(), "b=2".to_string()),
        ];
        let groups = group_headers(&pairs);
        assert_eq!(groups, vec![("set-cookie".to_string(), vec!["a=1".to_string(), "b=2".to_string()])]);
        assert_eq!(first_header(&groups, "SET-COOKIE"), Some("a=1"));
    }

    /// The header string sorts by name and repeats a name per value.
    #[test]
    fn header_string_sorts() {
        let groups = vec![("b".into(), vec!["2".into(), "3".into()]), ("a".into(), vec!["1".into()])];
        assert_eq!(header_string("HTTP/1.1 200 OK", &groups), "HTTP/1.1 200 OK a: 1 b: 2 b: 3");
    }

    /// Charset, MIME type and text detection.
    #[test]
    fn content_types() {
        assert_eq!(charset_of("text/html; charset=ISO-8859-1"), Some("ISO-8859-1".into()));
        assert_eq!(charset_of("text/html"), None);
        assert_eq!(mime_of("application/json; charset=utf-8"), "application/json");
        assert!(is_text(None));
        assert!(is_text(Some("text/plain")));
        assert!(!is_text(Some("application/json")));
        assert!(is_binary_mime(Some("image/png")));
        assert!(is_binary_mime(Some("application/octet-stream")));
        assert!(!is_binary_mime(Some("application/json")));
        assert!(!is_binary_mime(Some("text/html")));
        assert!(!is_binary_mime(Some("plain")));
    }

    /// Cookies read as BoxLang reads them, flags as true and Max-Age as days.
    #[test]
    fn cookies() {
        let cells = parse_cookie("sid=abc; Path=/; Secure; Max-Age=86400").unwrap();
        let get = |name: &str| cells.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, c)| c.clone());
        assert_eq!(get("name"), Some(CookieCell::Text("sid".into())));
        assert_eq!(get("path"), Some(CookieCell::Text("/".into())));
        assert_eq!(get("secure"), Some(CookieCell::Flag));
        assert_eq!(get("expires"), Some(CookieCell::Text("1.0".into())));
        assert_eq!(get("domain"), Some(CookieCell::Text(String::new())));
        assert!(parse_cookie("novalue").is_none());
        assert!(parse_cookie("a=b=c").is_none());
    }

    /// Output file names from the option, the disposition header or the URL.
    #[test]
    fn filenames() {
        assert_eq!(
            output_filename(Some("x.txt"), Some("attachment; filename=\"y.txt\""), "/z.txt"),
            Some("x.txt".into())
        );
        assert_eq!(output_filename(None, Some("attachment; filename=\"y.txt\""), "/z.txt"), Some("y.txt".into()));
        assert_eq!(output_filename(None, None, "/files/z.txt"), Some("z.txt".into()));
        assert_eq!(output_filename(None, None, "/"), None);
        assert_eq!(output_filename(None, Some("attachment; filename=\"../../etc/x.txt\""), "/z"), Some("x.txt".into()));
        assert_eq!(
            output_filename(None, Some("attachment; filename=\"C:\\\\evil.txt\""), "/z"),
            Some("evil.txt".into())
        );
        assert_eq!(output_filename(None, Some("attachment; filename=\"..\""), "/z.txt"), Some("z.txt".into()));
        assert_eq!(output_filename(None, None, "/a/.."), None);
    }

    /// URL encoding follows Java's URLEncoder with spaces as %20.
    #[test]
    fn url_encoding() {
        assert_eq!(url_encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
        assert_eq!(url_encode("A-z_0.9*"), "A-z_0.9*");
    }
}
