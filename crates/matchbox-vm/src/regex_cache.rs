//! Compiled regular expressions, built once and shared by every BIF.
//!
//! Compiling a pattern costs far more than matching with it, and scripts call `reFind`, `reReplace` and `reMatch`
//! with the same few patterns again and again. This module keeps the compiled programs so that no caller compiles
//! the same pattern twice:
//!
//! - [`boxlang`] compiles a pattern written for the BoxLang regex BIFs (POSIX classes, literal braces) and caches it.
//! - [`plain`] compiles a pattern in the Rust `regex` syntax, exactly as written, and caches it.
//! - [`common`] holds the fixed patterns the runtime itself needs, compiled on first use.
//!
//! The cache keeps compiled programs only, never request text, captures or VM values. It is per thread, so it
//! needs no lock. Callers get a shared [`Arc`] handle, not a clone: a cloned `Regex` starts with an empty matcher
//! scratch pool, which would throw away the warmed state the cache exists to keep.

use regex::{Regex, RegexBuilder};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// The most ordinary patterns one thread keeps. The oldest one is dropped when a new one needs the room.
const CAPACITY: usize = 256;

/// The most large patterns one thread keeps. A large pattern is one whose compiled program is over the size limits
/// (a Unicode class such as `\w{5}` is), so it costs far more memory than an ordinary one and gets a small tier of its own.
const LARGE_CAPACITY: usize = 16;

/// The longest pattern (in bytes) that is cached. Longer ones are compiled for each call.
const MAX_CACHED_PATTERN_LENGTH: usize = 1024;

/// The compiled program size (in bytes) an ordinary pattern may have. A pattern over it is large.
const CACHED_PROGRAM_SIZE_LIMIT: usize = 64 * 1024;

/// The lazy matcher memory (in bytes) an ordinary pattern may use.
const CACHED_MATCHER_SIZE_LIMIT: usize = 16 * 1024;

/// Which syntax a cached pattern was written in. The same text can mean two things, so it is part of the key.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Syntax {
    /// The BoxLang regex BIFs: POSIX classes are expanded, braces that are not quantifiers are literal, and `.` matches a line break.
    BoxLang,
    /// The Rust `regex` syntax as written, with its default flags.
    Plain,
}

/// What identifies a compiled pattern besides its text: the syntax and the case flag. It picks one of four maps, so a
/// lookup borrows the pattern and never allocates.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Variant {
    /// The syntax the pattern is written in.
    syntax: Syntax,
    /// True when the match ignores case.
    no_case: bool,
}

impl Variant {
    /// The position of this variant in the four maps of a tier.
    fn slot(self) -> usize {
        (self.syntax as usize) * 2 + usize::from(self.no_case)
    }
}

/// One tier of the cache: compiled patterns that are dropped oldest first when `capacity` is reached.
struct Tier {
    /// The most patterns this tier keeps, over all variants.
    capacity: usize,
    /// The compiled programs, one map per [`Variant`].
    entries: [HashMap<String, Arc<Regex>>; 4],
    /// The patterns in the order they were added, to know which one to drop.
    order: VecDeque<(Variant, String)>,
}

impl Tier {
    /// An empty tier that keeps up to `capacity` patterns.
    fn new(capacity: usize) -> Self {
        Self { capacity, entries: Default::default(), order: VecDeque::new() }
    }

    /// The number of patterns the tier holds.
    fn len(&self) -> usize {
        self.order.len()
    }

    /// The compiled form of `pattern`, when the tier holds it.
    fn get(&self, variant: Variant, pattern: &str) -> Option<&Arc<Regex>> {
        self.entries[variant.slot()].get(pattern)
    }

    /// Remembers `regex` for `pattern`, dropping the oldest entry when the tier is full.
    fn insert(&mut self, variant: Variant, pattern: &str, regex: Arc<Regex>) {
        if self.len() >= self.capacity {
            if let Some((oldest_variant, oldest)) = self.order.pop_front() {
                self.entries[oldest_variant.slot()].remove(&oldest);
            }
        }
        self.order.push_back((variant, pattern.to_string()));
        self.entries[variant.slot()].insert(pattern.to_string(), regex);
    }
}

/// The compiled patterns of one thread: ordinary ones and, apart so they cannot crowd the others out, large ones.
struct Cache {
    /// Patterns whose program fits the size limits.
    ordinary: Tier,
    /// Patterns whose program is over the size limits.
    large: Tier,
}

thread_local! {
    /// The cache of this thread.
    static CACHE: RefCell<Cache> = RefCell::new(Cache { ordinary: Tier::new(CAPACITY), large: Tier::new(LARGE_CAPACITY) });
}

/// Returns the compiled form of `pattern`, building it with `build` and caching it when it is not there.
///
/// `build` gets the pattern, the case flag and whether to apply the size limits. A pattern the limits refuse is built
/// again without them and kept in the large tier. A pattern over [`MAX_CACHED_PATTERN_LENGTH`] is built for the call
/// and not kept.
fn cached(
    variant: Variant,
    pattern: &str,
    build: impl Fn(&str, bool, bool) -> Result<Regex, regex::Error>,
) -> Result<Arc<Regex>, regex::Error> {
    let found = CACHE.with(|cache| {
        let cache = cache.borrow();
        cache.ordinary.get(variant, pattern).or_else(|| cache.large.get(variant, pattern)).cloned()
    });
    if let Some(regex) = found {
        return Ok(regex);
    }
    let keep = pattern.len() <= MAX_CACHED_PATTERN_LENGTH;
    if let Ok(regex) = build(pattern, variant.no_case, true) {
        let regex = Arc::new(regex);
        if keep {
            CACHE.with(|cache| cache.borrow_mut().ordinary.insert(variant, pattern, regex.clone()));
        }
        return Ok(regex);
    }
    let regex = Arc::new(build(pattern, variant.no_case, false)?);
    if keep {
        CACHE.with(|cache| cache.borrow_mut().large.insert(variant, pattern, regex.clone()));
    }
    Ok(regex)
}

/// Compiles a pattern for the BoxLang regex BIFs (`reFind`, `reReplace`, `reMatch` and their `NoCase` forms).
///
/// POSIX classes such as `[[:alpha:]]` are expanded, a `{` or `}` that is not part of a quantifier is literal,
/// and `.` matches a line break. The result is cached by the pattern as written.
///
/// # Errors
///
/// Returns `Invalid regex: <reason>` when the pattern does not compile.
///
/// # Examples
///
/// ```
/// let digits = matchbox_vm::regex_cache::boxlang("[[:digit:]]+", false).unwrap();
/// assert_eq!(digits.find("ab123").map(|found| found.as_str()), Some("123"));
/// ```
pub fn boxlang(pattern: &str, no_case: bool) -> Result<Arc<Regex>, String> {
    cached(Variant { syntax: Syntax::BoxLang, no_case }, pattern, |pattern, no_case, limited| {
        let prepared = prepare(pattern, no_case);
        let mut builder = RegexBuilder::new(&prepared);
        builder.case_insensitive(no_case).dot_matches_new_line(true);
        if limited {
            builder.size_limit(CACHED_PROGRAM_SIZE_LIMIT).dfa_size_limit(CACHED_MATCHER_SIZE_LIMIT);
        }
        builder.build()
    })
    .map_err(|error| format!("Invalid regex: {}", error))
}

/// Compiles a pattern in the Rust `regex` syntax, exactly as written, with the default flags.
///
/// Use it for patterns the runtime builds itself (a wildcard turned into a regex, a keyword with word borders).
/// The result is cached by the pattern as written.
///
/// # Errors
///
/// Returns the `regex` error when the pattern does not compile.
///
/// # Examples
///
/// ```
/// let word = matchbox_vm::regex_cache::plain(r"\bbox\b", true).unwrap();
/// assert!(word.is_match("A Box"));
/// ```
pub fn plain(pattern: &str, no_case: bool) -> Result<Arc<Regex>, regex::Error> {
    cached(Variant { syntax: Syntax::Plain, no_case }, pattern, |pattern, no_case, limited| {
        let mut builder = RegexBuilder::new(pattern);
        builder.case_insensitive(no_case);
        if limited {
            builder.size_limit(CACHED_PROGRAM_SIZE_LIMIT).dfa_size_limit(CACHED_MATCHER_SIZE_LIMIT);
        }
        builder.build()
    })
}

/// Turns a BoxLang pattern into one the `regex` crate accepts.
///
/// `no_case` decides how `[:lower:]` and `[:upper:]` are read.
fn prepare(pattern: &str, no_case: bool) -> String {
    let pattern = expand_posix_classes(pattern, no_case);
    escape_literal_braces(&pattern)
}

/// Replaces the POSIX classes (`[:alpha:]` and the others) with the ranges they stand for.
///
/// `no_case` makes `[:lower:]` and `[:upper:]` both mean any letter.
fn expand_posix_classes(expression: &str, no_case: bool) -> String {
    let mut return_expression = expression.to_string();
    let replacements = [
        ("[:alnum:]", "a-zA-Z0-9"),
        ("[:alpha:]", "a-zA-Z"),
        ("[:blank:]", " \\t"),
        ("[:cntrl:]", "\\x00-\\x1F\\x7F"),
        ("[:digit:]", "0-9"),
        ("[:graph:]", "\\x21-\\x7E"),
        ("[:lower:]", if no_case { "a-zA-Z" } else { "a-z" }),
        ("[:print:]", "\\x20-\\x7E"),
        ("[:punct:]", "!\"#$%&'()*+,-./:;<=>?@\\[\\]^_`{|}~"),
        ("[:space:]", "\\s"),
        ("[:upper:]", if no_case { "a-zA-Z" } else { "A-Z" }),
        ("[:xdigit:]", "0-9a-fA-F"),
    ];
    for (needle, replacement) in replacements {
        return_expression = return_expression.replace(needle, replacement);
        return_expression =
            return_expression.replace(&format!("[{}]", needle), &format!("[{}]", replacement));
    }
    return_expression
}

/// Escapes every `{` and `}` that is not part of a quantifier such as `{3}`, `{2,}` or `{1,4}`.
fn escape_literal_braces(input: &str) -> String {
    let mut escaped = String::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            if i + 1 < chars.len() {
                escaped.push(c);
                escaped.push(chars[i + 1]);
                i += 2;
                continue;
            }
        }
        if c == '{' {
            let mut j = i + 1;
            let mut has_digit = false;
            while j < chars.len() && chars[j].is_ascii_digit() {
                has_digit = true;
                j += 1;
            }
            if has_digit {
                if j < chars.len() && chars[j] == ',' {
                    j += 1;
                    while j < chars.len() && chars[j].is_ascii_digit() {
                        j += 1;
                    }
                }
                if j < chars.len() && chars[j] == '}' {
                    escaped.extend(chars[i..=j].iter());
                    i = j + 1;
                    continue;
                }
            }
            escaped.push_str("\\{");
        } else if c == '}' {
            escaped.push_str("\\}");
        } else {
            escaped.push(c);
        }
        i += 1;
    }
    escaped
}

/// Patterns the runtime itself needs, each compiled on first use.
///
/// Add a pattern here when a BIF would otherwise compile the same fixed text on every call.
pub mod common {
    use regex::Regex;
    use std::sync::LazyLock;

    /// Compiles a pattern that is written in the source and known to be valid.
    fn fixed(pattern: &str) -> Regex {
        Regex::new(pattern).expect("a fixed pattern in the source compiles")
    }

    /// One argument of a command line: a bare word, or text in double or single quotes.
    pub static COMMAND_ARGUMENT: LazyLock<Regex> = LazyLock::new(|| fixed(r#"[^\s\"']+|\"[^\"]*\"|'[^']*'"#));

    /// A `{ts '...'}` or `{d '...'}` date literal.
    pub static DATE_LITERAL: LazyLock<Regex> = LazyLock::new(|| fixed(r"^\{\s*(?:ts|d)\s+'([^']*)'\s*\}$"));

    /// A time of day that reads `24:00`, with an optional zone.
    pub static MIDNIGHT: LazyLock<Regex> =
        LazyLock::new(|| fixed(r"^((?:.*[ T])?)24:00(:00(?:\.0+)?)?((?:Z|[+-]\d{2}:?\d{2})?)$"));

    /// A date written `yyyy-mm-dd` or `yyyy/mm/dd`.
    pub static YEAR_MONTH_DAY: LazyLock<Regex> = LazyLock::new(|| fixed(r"^(\d{4})([-/])(\d{1,2})[-/](\d{1,2})(.*)$"));

    /// A date written `m/d/yyyy`.
    pub static MONTH_DAY_YEAR: LazyLock<Regex> = LazyLock::new(|| fixed(r"^(\d{1,2})/(\d{1,2})/(\d{2}|\d{4})(.*)$"));

    /// A date written `Mon d, yyyy`.
    pub static NAMED_MONTH_DAY_YEAR: LazyLock<Regex> =
        LazyLock::new(|| fixed(r"^([A-Za-z]{3,9})\.? (\d{1,2}),? (\d{4})(.*)$"));

    /// A date written `d Mon yyyy`.
    pub static NAMED_DAY_MONTH_YEAR: LazyLock<Regex> =
        LazyLock::new(|| fixed(r"^(\d{1,2}) ([A-Za-z]{3,9})\.? (\d{4})(.*)$"));

    /// A run of one or more dashes.
    pub static DASH_RUN: LazyLock<Regex> = LazyLock::new(|| fixed("-+"));

    /// A run of white space.
    pub static WHITESPACE_RUN: LazyLock<Regex> = LazyLock::new(|| fixed(r"\s+"));

    /// A line break followed by an empty line (a line break, white space, a line break).
    pub static BLANK_LINE: LazyLock<Regex> = LazyLock::new(|| fixed(r"\n\s*\n"));

    /// A `${name}` or `${name:default}` placeholder.
    pub static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| fixed(r"\$\{([^:}]+)(?::([^}]+))?\}"));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pattern asked for twice gives the same answers and the cache holds it once.
    #[test]
    fn repeated_patterns_are_cached_once() {
        let first = boxlang("[[:alpha:]]+", false).unwrap();
        let second = boxlang("[[:alpha:]]+", false).unwrap();
        assert_eq!(first.find("12ab").unwrap().as_str(), second.find("12ab").unwrap().as_str());
        let held = CACHE.with(|cache| {
            cache.borrow().ordinary.order.iter().filter(|(_, pattern)| pattern == "[[:alpha:]]+").count()
        });
        assert_eq!(held, 1);
    }

    /// The same text in the two syntaxes and with the two case flags is four different entries.
    #[test]
    fn syntax_and_case_are_part_of_the_key() {
        assert!(boxlang("a.b", false).unwrap().is_match("a\nb"));
        assert!(!plain("a.b", false).unwrap().is_match("a\nb"));
        assert!(!boxlang("abc", false).unwrap().is_match("ABC"));
        assert!(boxlang("abc", true).unwrap().is_match("ABC"));
    }

    /// The cache never holds more than its capacity, and an old pattern still compiles after it was dropped.
    #[test]
    fn the_oldest_pattern_is_dropped_when_full() {
        for number in 0..(CAPACITY + 10) {
            plain(&format!("pattern{number}"), false).unwrap();
        }
        let held = CACHE.with(|cache| cache.borrow().ordinary.len());
        assert!(held <= CAPACITY);
        assert!(plain("pattern0", false).unwrap().is_match("pattern0"));
    }

    /// A pattern that does not compile reports the BoxLang error text and caches nothing.
    #[test]
    fn invalid_patterns_report_an_error() {
        let error = boxlang("(", false).unwrap_err();
        assert!(error.starts_with("Invalid regex: "));
        assert!(plain("(", false).is_err());
    }

    /// A pattern longer than the cache limit still compiles, and is not kept.
    #[test]
    fn long_patterns_compile_but_are_not_cached() {
        let long = "a".repeat(MAX_CACHED_PATTERN_LENGTH + 1);
        assert!(plain(&long, false).unwrap().is_match(&long));
        let held = CACHE.with(|cache| cache.borrow().ordinary.order.iter().any(|(_, pattern)| *pattern == long));
        assert!(!held);
    }

    /// Literal braces are escaped and quantifiers are kept.
    #[test]
    fn braces_that_are_not_quantifiers_are_literal() {
        assert!(boxlang("a{b}", false).unwrap().is_match("a{b}"));
        assert!(boxlang("a{2}", false).unwrap().is_match("aa"));
    }

    /// A pattern over the size limits is kept in the large tier, which holds a few, and keeps answering.
    #[test]
    fn large_patterns_are_kept_in_their_own_tier() {
        for width in 0..(LARGE_CAPACITY + 4) {
            let pattern = format!(r"\w{{{}}}", 5 + width);
            assert!(boxlang(&pattern, false).unwrap().is_match("abcdefghijklmnopqrstuvwxyz"));
        }
        let (ordinary, large) = CACHE.with(|cache| {
            let cache = cache.borrow();
            (cache.ordinary.len(), cache.large.len())
        });
        assert!(large <= LARGE_CAPACITY && large > 0, "large tier holds {large}");
        assert!(ordinary <= CAPACITY);
    }

    /// Every fixed pattern compiles.
    #[test]
    fn the_common_patterns_compile() {
        let _ = (
            &*common::COMMAND_ARGUMENT,
            &*common::DATE_LITERAL,
            &*common::MIDNIGHT,
            &*common::YEAR_MONTH_DAY,
            &*common::MONTH_DAY_YEAR,
            &*common::NAMED_MONTH_DAY_YEAR,
            &*common::NAMED_DAY_MONTH_YEAR,
            &*common::DASH_RUN,
            &*common::WHITESPACE_RUN,
            &*common::BLANK_LINE,
            &*common::PLACEHOLDER,
        );
    }
}
