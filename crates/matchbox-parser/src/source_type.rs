//! The four kinds of source the frontend reads, and how a file name and its text pick one.
//!
//! It mirrors the JVM's `BoxSourceType` and `Parser.detectFile`: the extension decides, except for `.cfc`, which is
//! script or tags and is told apart by its first line of code. [`parser::parse_as`](crate::parser::parse_as) turns a
//! [`SourceType`] into a parse.

/// What a piece of source is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceType {
    /// BoxLang script (`.bx`, `.bxs`).
    BoxScript,
    /// BoxLang template (`.bxm`).
    BoxTemplate,
    /// CFML script (`.cfs`, and a `.cfc` written as script).
    CfScript,
    /// CFML tags (`.cfm`, and a `.cfc` written as tags).
    CfTemplate,
}

/// Picks the [`SourceType`] of a source from its file name and text.
///
/// `.bx` and `.bxs` are script and `.bxm` is a template. `.cfs` is CFML script, `.cfm` and `.cfml` are CFML tags,
/// and `.cfc` is told apart by [`guess_cfc_type`]. Any other extension, and a source with no file name, is BoxLang
/// script. The JVM reads an unknown extension such as `.inc` as CFML tags; MatchBox keeps script, which every caller
/// of [`parser::parse`](crate::parser::parse) already assumes.
///
/// # Examples
///
/// ```
/// use matchbox_parser::source_type::{source_type_of, SourceType};
/// assert_eq!(source_type_of(Some("a/B.bx"), ""), SourceType::BoxScript);
/// assert_eq!(source_type_of(Some("a.cfc"), "<cfcomponent>"), SourceType::CfTemplate);
/// assert_eq!(source_type_of(None, "x = 1"), SourceType::BoxScript);
/// ```
pub fn source_type_of(filename: Option<&str>, source: &str) -> SourceType {
    let extension = filename
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, extension)| extension.to_ascii_lowercase());
    match extension.as_deref() {
        Some("bxm") => SourceType::BoxTemplate,
        Some("cfs") => SourceType::CfScript,
        Some("cfm" | "cfml") => SourceType::CfTemplate,
        Some("cfc") => guess_cfc_type(source),
        _ => SourceType::BoxScript,
    }
}

/// Tells a script `.cfc` from a tag `.cfc` by its first line of code.
///
/// Comments (`//`, `/* */`, `<!--- --->`) and leading byte-order marks are skipped. A first code line starting with
/// `component` or `interface` (optionally after `abstract` or `final`) is [`SourceType::CfScript`]. One starting with
/// `<cfcomponent`, `<cfinterface` or `<cfscript` is [`SourceType::CfTemplate`]. When nothing decides it, the answer
/// is [`SourceType::CfScript`], as on the JVM.
///
/// # Examples
///
/// ```
/// use matchbox_parser::source_type::{guess_cfc_type, SourceType};
/// assert_eq!(guess_cfc_type("/* hi */\ncomponent {}"), SourceType::CfScript);
/// assert_eq!(guess_cfc_type("<!--- hi --->\n<cfcomponent>"), SourceType::CfTemplate);
/// ```
pub fn guess_cfc_type(source: &str) -> SourceType {
    let mut in_comment = false;
    for raw in source.lines() {
        let mut line = raw.trim_start_matches('\u{feff}').trim().to_ascii_lowercase();
        if !in_comment && line.starts_with("//") { continue; }
        if line.starts_with("<!---") || line.starts_with("/*") { in_comment = true; }
        else if !in_comment {
            if let Some(kind) = classify(&line) { return kind; }
        }
        if line.contains("<!---") || line.contains("/*") { in_comment = true; }
        if line.contains("--->") || line.contains("*/") {
            in_comment = false;
            let html = line.find("--->");
            let block = line.find("*/");
            line = match (html, block) {
                (Some(h), b) if b.is_none_or(|b| h < b) => line[h + 4..].trim().to_string(),
                (_, Some(b)) => line[b + 2..].trim().to_string(),
                _ => line,
            };
        }
        if in_comment { continue; }
        if let Some(kind) = classify(&line) { return kind; }
    }
    SourceType::CfScript
}

/// Classifies one trimmed, lower-cased line, or returns `None` when it does not say which form the file is.
fn classify(line: &str) -> Option<SourceType> {
    let script = line.starts_with("component")
        || line.starts_with("interface")
        || ((line.starts_with("abstract") || line.starts_with("final")) && line.contains("component"));
    if script { return Some(SourceType::CfScript); }
    let tags = ["<cfcomponent", "<cfinterface", "<cfscript"].iter().any(|tag| line.starts_with(tag));
    tags.then_some(SourceType::CfTemplate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extension_decides_except_for_cfc() {
        for (name, kind) in [
            ("a.bx", SourceType::BoxScript), ("a.BXS", SourceType::BoxScript), ("a.bxm", SourceType::BoxTemplate),
            ("a.cfs", SourceType::CfScript), ("a.cfm", SourceType::CfTemplate), ("a.cfml", SourceType::CfTemplate),
            ("a.inc", SourceType::BoxScript),
        ] {
            assert_eq!(source_type_of(Some(name), "component {}"), kind, "{name}");
        }
        assert_eq!(source_type_of(Some("noext"), ""), SourceType::BoxScript);
    }

    #[test]
    fn a_cfc_is_sniffed() {
        let cases = [
            ("component {}", SourceType::CfScript),
            ("\u{feff}\u{feff}component {}", SourceType::CfScript),
            ("interface {}", SourceType::CfScript),
            ("abstract component {}", SourceType::CfScript),
            ("final component {}", SourceType::CfScript),
            ("<cfcomponent>", SourceType::CfTemplate),
            ("<cfinterface>", SourceType::CfTemplate),
            ("<cfscript>", SourceType::CfTemplate),
            ("// c\n/* a\n<cfcomponent>\n*/\ncomponent {}", SourceType::CfScript),
            ("<!--- a\n component\n--->\n<cfcomponent>", SourceType::CfTemplate),
            ("/* x */ component {}", SourceType::CfScript),
            ("", SourceType::CfScript),
            ("nothing to see", SourceType::CfScript),
        ];
        for (source, kind) in cases {
            assert_eq!(guess_cfc_type(source), kind, "{source:?}");
        }
    }
}
