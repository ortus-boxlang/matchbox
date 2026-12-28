//! Parses the path expressions a data navigator accepts, such as `boxlang.settings.hello`, `items[1]`, `..key`,
//! `list[*]`, `list[1:3]` and `items[?(@.active == true)]`, into [`Segment`]s.
//!
//! The rules copy BoxLang's `DataNavigator.parsePath`: a filter joins conditions with `&&` and `||` (`&&` binds
//! tighter, no parentheses), and the first `]` closes a bracket. [`super::walk`] evaluates the segments against data.

/// One step of a parsed path.
#[derive(Debug, Clone, PartialEq)]
pub enum Segment {
    /// A struct key: `name` or `.name`.
    Key(String),
    /// A 1-based array index: `[2]`.
    Index(i32),
    /// The first value under this key anywhere below, depth first: `..name`. `query()` collects every one.
    Recursive(String),
    /// Every value of a struct or element of an array: `.*` or `[*]`.
    Wildcard,
    /// A 1-based, inclusive array slice: `[2:4]`, `[2:]` or `[:3]`. A missing bound means the start or the end.
    Slice {
        /// The first index, or `None` for the start of the array.
        start: Option<i32>,
        /// The last index, or `None` for the end of the array.
        end: Option<i32>,
    },
    /// The array elements that are structs and pass the filter: `[?(@.key op value && ...)]`.
    Filter(Filter),
}

/// A filter: groups of conditions joined by `||`, each group's conditions joined by `&&`. An element passes when every
/// condition of at least one group passes.
#[derive(Debug, Clone, PartialEq)]
pub struct Filter {
    /// The groups joined by `||`; each holds the conditions joined by `&&`.
    pub any_of: Vec<Vec<Condition>>,
}

/// One filter condition: `@.key op value`, `@.key` alone to test that the key exists, or `!@.key` to test that it
/// does not.
#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    /// The key of the element to test, without the `@.` prefix.
    pub key: String,
    /// The comparison.
    pub op: FilterOp,
    /// The value on the right of the operator; [`FilterValue::Null`] for [`FilterOp::Exists`].
    pub value: FilterValue,
    /// Whether an [`FilterOp::Exists`] condition is negated (`!@.key`).
    pub negated: bool,
}

/// The comparison a [`Filter`] makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterOp {
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// No operator: the key exists, whatever its value.
    Exists,
}

/// A literal on the right of a filter operator.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterValue {
    /// A quoted string, `'x'` or `"x"`, or any text that is not another literal.
    Text(String),
    /// `true` or `false`.
    Bool(bool),
    /// `null`.
    Null,
    /// A number, which BoxLang holds as a Java `Double`.
    Number(f64),
}

/// Whether a single navigator argument is a path expression rather than a plain key: it contains `.` or `[` after
/// trimming.
///
/// # Examples
///
/// ```
/// use matchbox_vm::bifs::data_navigator::path::is_path_expression;
/// assert!(is_path_expression(" a.b "));
/// assert!(is_path_expression("list[1]"));
/// assert!(!is_path_expression("name"));
/// ```
pub fn is_path_expression(key: &str) -> bool {
    let key = key.trim();
    key.contains('.') || key.contains('[')
}

/// Parses a path expression into its segments. Surrounding and in-between whitespace is ignored.
///
/// # Errors
///
/// Fails for a `[` with no `]` after it, an index or slice bound that is not a whole number, and a malformed filter.
///
/// # Examples
///
/// ```
/// use matchbox_vm::bifs::data_navigator::path::{parse, Segment};
/// assert_eq!(
///     parse("a.list[2]").unwrap(),
///     vec![Segment::Key("a".into()), Segment::Key("list".into()), Segment::Index(2)]
/// );
/// assert_eq!(parse("..name").unwrap(), vec![Segment::Recursive("name".into())]);
/// assert_eq!(parse("list[2:]").unwrap(), vec![Segment::Key("list".into()), Segment::Slice { start: Some(2), end: None }]);
/// assert!(parse("list[1").is_err());
/// ```
pub fn parse(path: &str) -> Result<Vec<Segment>, String> {
    let path = path.trim();
    let bytes = path.as_bytes();
    let mut segments = Vec::new();
    let mut i = 0;
    // Reads a key from `start` up to the next `.` or `[`, and returns it trimmed with the index after it.
    let read_key = |start: usize| -> (&str, usize) {
        let end = path[start..].find(['.', '[']).map_or(path.len(), |offset| start + offset);
        (path[start..end].trim(), end)
    };
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c == b'.' && bytes.get(i + 1) == Some(&b'.') {
            let (key, next) = read_key(i + 2);
            if !key.is_empty() {
                segments.push(Segment::Recursive(key.to_string()));
            }
            i = next;
        } else if c == b'[' {
            let end = path[i..].find(']').map(|offset| i + offset).ok_or_else(|| format!("Unclosed '[' in path expression: {path}"))?;
            segments.push(bracket(path[i + 1..end].trim())?);
            i = end + 1;
        } else {
            let (key, next) = read_key(if c == b'.' { i + 1 } else { i });
            if key == "*" {
                segments.push(Segment::Wildcard);
            } else if !key.is_empty() {
                segments.push(Segment::Key(key.to_string()));
            }
            i = next;
        }
    }
    Ok(segments)
}

/// Parses the trimmed text inside `[` and `]`.
///
/// # Errors
///
/// Fails for an index or bound that is not a whole number, and for a malformed filter.
fn bracket(inner: &str) -> Result<Segment, String> {
    if inner == "*" {
        Ok(Segment::Wildcard)
    } else if let Some((start, end)) = inner.split_once(':') {
        let bound = |text: &str| -> Result<Option<i32>, String> {
            let text = text.trim();
            if text.is_empty() { Ok(None) } else { integer(text).map(Some) }
        };
        Ok(Segment::Slice { start: bound(start)?, end: bound(end)? })
    } else if inner.starts_with('?') {
        filter(inner).map(Segment::Filter)
    } else {
        integer(inner).map(Segment::Index)
    }
}

/// Parses `?( ... )` into a [`Filter`]: conditions split on `||`, then on `&&`, ignoring separators inside quotes.
///
/// # Errors
///
/// Fails when the text is too short to hold `?(` and `)`.
fn filter(inner: &str) -> Result<Filter, String> {
    let expr = inner.get(2..inner.len().saturating_sub(1)).filter(|_| inner.len() >= 3).ok_or_else(|| format!("Invalid filter expression: [{inner}]"))?.trim();
    let any_of = split_outside_quotes(expr, "||")
        .into_iter()
        .map(|alternative| split_outside_quotes(alternative, "&&").into_iter().map(|part| condition(part.trim())).collect())
        .collect();
    Ok(Filter { any_of })
}

/// Parses one condition: `!@.key`, `@.key op value`, or a bare `@.key`. Operators are tried longest first, only
/// outside quotes, and only after the first character, as in BoxLang.
fn condition(expr: &str) -> Condition {
    let strip = |key: &str| key.strip_prefix("@.").unwrap_or(key).to_string();
    if let Some(rest) = expr.strip_prefix('!') {
        return Condition { key: strip(rest.trim()), op: FilterOp::Exists, value: FilterValue::Null, negated: true };
    }
    const OPS: [(&str, FilterOp); 6] =
        [("==", FilterOp::Eq), ("!=", FilterOp::Ne), (">=", FilterOp::Ge), ("<=", FilterOp::Le), (">", FilterOp::Gt), ("<", FilterOp::Lt)];
    for (symbol, op) in OPS {
        if let Some(index) = index_outside_quotes(expr, symbol, 0).filter(|index| *index > 0) {
            let key = strip(expr[..index].trim());
            let value = filter_value(expr[index + symbol.len()..].trim());
            return Condition { key, op, value, negated: false };
        }
    }
    Condition { key: strip(expr), op: FilterOp::Exists, value: FilterValue::Null, negated: false }
}

/// The byte index of the first `token` at or after `from` that is not inside single or double quotes, or `None`.
fn index_outside_quotes(text: &str, token: &str, from: usize) -> Option<usize> {
    let mut quote = None;
    for (index, c) in text.char_indices().filter(|(index, _)| *index >= from) {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if text[index..].starts_with(token) => return Some(index),
            None => {}
        }
    }
    None
}

/// Splits `text` on `token` where it is not inside quotes. The parts are not trimmed.
///
/// # Examples
///
/// ```
/// use matchbox_vm::bifs::data_navigator::path::split_outside_quotes;
/// assert_eq!(split_outside_quotes("a && 'b && c' && d", "&&"), vec!["a ", " 'b && c' ", " d"]);
/// ```
pub fn split_outside_quotes<'a>(text: &'a str, token: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut start = 0;
    while let Some(index) = index_outside_quotes(text, token, start) {
        parts.push(&text[start..index]);
        start = index + token.len();
    }
    parts.push(&text[start..]);
    parts
}

/// Reads a filter literal: a quoted string, `true`, `false`, `null` or a number, and otherwise the text as it is.
///
/// # Examples
///
/// ```
/// use matchbox_vm::bifs::data_navigator::path::{filter_value, FilterValue};
/// assert_eq!(filter_value("'a b'"), FilterValue::Text("a b".into()));
/// assert_eq!(filter_value("true"), FilterValue::Bool(true));
/// assert_eq!(filter_value("2.5"), FilterValue::Number(2.5));
/// assert_eq!(filter_value("word"), FilterValue::Text("word".into()));
/// ```
pub fn filter_value(text: &str) -> FilterValue {
    let quoted = text.len() >= 2 && ((text.starts_with('"') && text.ends_with('"')) || (text.starts_with('\'') && text.ends_with('\'')));
    match text {
        _ if quoted => FilterValue::Text(text[1..text.len() - 1].to_string()),
        "true" => FilterValue::Bool(true),
        "false" => FilterValue::Bool(false),
        "null" => FilterValue::Null,
        _ => java_double(text).map_or_else(|| FilterValue::Text(text.to_string()), FilterValue::Number),
    }
}

/// Parses text the way Java's `Double.parseDouble` accepts it for ordinary numbers: digits with an optional sign,
/// fraction and exponent. Rust's extra spellings (`inf`, `nan`) are refused, as Java spells those differently.
fn java_double(text: &str) -> Option<f64> {
    let numeric = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'));
    if numeric { text.parse().ok() } else { None }
}

/// Reads a whole number the way BoxLang's `IntegerCaster` reads text, with its error messages.
///
/// # Errors
///
/// Fails for text that is not a number, has a fraction, or is outside the range of `i32`.
///
/// # Examples
///
/// ```
/// use matchbox_vm::bifs::data_navigator::path::integer;
/// assert_eq!(integer(" 3 "), Ok(3));
/// assert_eq!(integer("x"), Err("Can't cast [x] to a int.".to_string()));
/// ```
pub fn integer(text: &str) -> Result<i32, String> {
    let number: f64 = java_double(text.trim()).ok_or_else(|| format!("Can't cast [{text}] to a int."))?;
    if number.fract() != 0.0 {
        return Err(format!("Can't cast [{text}] to a int."));
    }
    if number < f64::from(i32::MIN) || number > f64::from(i32::MAX) {
        return Err(format!("Can't cast [{text}] to a int. Value is outside the range of valid integers."));
    }
    Ok(number as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shorthand for a key segment.
    fn key(name: &str) -> Segment {
        Segment::Key(name.to_string())
    }

    #[test]
    fn parses_keys_indexes_and_wildcards() {
        assert_eq!(parse("a.b").unwrap(), vec![key("a"), key("b")]);
        assert_eq!(parse("a.*").unwrap(), vec![key("a"), Segment::Wildcard]);
        assert_eq!(parse("a[*].n").unwrap(), vec![key("a"), Segment::Wildcard, key("n")]);
        assert_eq!(parse(" a . b [ 2 ] ").unwrap(), vec![key("a"), key("b"), Segment::Index(2)]);
        assert_eq!(parse("a..b").unwrap(), vec![key("a"), Segment::Recursive("b".into())]);
        assert_eq!(parse("a[:2]").unwrap(), vec![key("a"), Segment::Slice { start: None, end: Some(2) }]);
    }

    /// Shorthand for a filter condition.
    fn cond(key: &str, op: FilterOp, value: FilterValue) -> Condition {
        Condition { key: key.to_string(), op, value, negated: false }
    }

    #[test]
    fn parses_filters_like_boxlang() {
        let parsed = parse("items[?(@.pr >= 3)]").unwrap();
        assert_eq!(parsed[1], Segment::Filter(Filter { any_of: vec![vec![cond("pr", FilterOp::Ge, FilterValue::Number(3.0))]] }));
        let parsed = parse("items[?(@.tags)]").unwrap();
        assert_eq!(parsed[1], Segment::Filter(Filter { any_of: vec![vec![cond("tags", FilterOp::Exists, FilterValue::Null)]] }));
    }

    #[test]
    fn parses_and_or_and_negation() {
        let parsed = parse("items[?(@.a == true && @.b > 2 || !@.c)]").unwrap();
        let expected = Filter {
            any_of: vec![
                vec![cond("a", FilterOp::Eq, FilterValue::Bool(true)), cond("b", FilterOp::Gt, FilterValue::Number(2.0))],
                vec![Condition { key: "c".into(), op: FilterOp::Exists, value: FilterValue::Null, negated: true }],
            ],
        };
        assert_eq!(parsed[1], Segment::Filter(expected));
    }

    #[test]
    fn ignores_operators_inside_quotes() {
        let parsed = parse("items[?(@.n != 'a==b' || @.t == \"x&&y\")]").unwrap();
        let expected = Filter {
            any_of: vec![
                vec![cond("n", FilterOp::Ne, FilterValue::Text("a==b".into()))],
                vec![cond("t", FilterOp::Eq, FilterValue::Text("x&&y".into()))],
            ],
        };
        assert_eq!(parsed[1], Segment::Filter(expected));
    }

    #[test]
    fn reports_boxlang_errors() {
        assert_eq!(parse("a.b[x]"), Err("Can't cast [x] to a int.".to_string()));
        assert_eq!(parse("a.b[1"), Err("Unclosed '[' in path expression: a.b[1".to_string()));
        assert_eq!(integer("9999999999"), Err("Can't cast [9999999999] to a int. Value is outside the range of valid integers.".to_string()));
    }
}
