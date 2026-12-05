//! Key filters: wildcard, regex and session prefix.

use super::key::CacheKey;
use regex::{Regex, RegexBuilder};

/// Separator BoxLang puts between an application name and a session id.
const SESSION_ID_CONCATENATOR: &str = ":";

/// A predicate over cache keys, built from the three filter kinds BoxLang has.
///
/// The regex dialect is Rust's `regex` crate, which matches Java for the common syntax (classes,
/// groups, quantifiers, `\d`) but has no look-around or back-references.
#[derive(Debug, Clone)]
pub struct KeyFilter {
    /// Which kind of filter this is, for `getClass().getSimpleName()` parity.
    kind: FilterKind,
    /// The compiled pattern, anchored so it must match the whole key.
    pattern: Regex,
}

/// The filter kinds, named like BoxLang's classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterKind {
    /// Glob style filter (`*`, `?`, sets, `\` escapes).
    Wildcard,
    /// Regular expression filter.
    Regex,
    /// Wildcard filter for `prefix:*` session keys.
    SessionPrefix,
}

impl FilterKind {
    /// The BoxLang class name.
    pub fn class_name(self) -> &'static str {
        match self {
            FilterKind::Wildcard => "WildcardFilter",
            FilterKind::Regex => "RegexFilter",
            FilterKind::SessionPrefix => "SessionPrefixFilter",
        }
    }
}

impl KeyFilter {
    /// A wildcard filter. `*` matches any run, `?` one character, `[abc]`, `[a-c]` and `[!abc]`
    /// are sets and `\` escapes the next character. Comma lists are not supported, like BoxLang.
    ///
    /// # Errors
    ///
    /// Returns `Invalid wildcard: <text>` when the translated pattern does not compile.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::cache::{CacheKey, KeyFilter};
    /// let f = KeyFilter::wildcard("user_?", true).unwrap();
    /// assert!(f.test(&CacheKey::new("User_1")));
    /// assert!(!f.test(&CacheKey::new("user_22")));
    /// ```
    pub fn wildcard(wildcard: &str, ignore_case: bool) -> Result<Self, String> {
        Self::build(FilterKind::Wildcard, &to_regex(wildcard), ignore_case)
            .map_err(|_| format!("Invalid wildcard: {wildcard}"))
    }

    /// A regex filter. The pattern must match the whole key.
    ///
    /// # Errors
    ///
    /// Returns `Invalid regex: <text>` when the pattern does not compile.
    pub fn regex(pattern: &str, ignore_case: bool) -> Result<Self, String> {
        Self::build(FilterKind::Regex, pattern, ignore_case).map_err(|_| format!("Invalid regex: {pattern}"))
    }

    /// A wildcard filter for `<prefix>:*`.
    ///
    /// # Errors
    ///
    /// Returns `Invalid wildcard: <text>` when the translated pattern does not compile.
    pub fn session_prefix(prefix: &str, ignore_case: bool) -> Result<Self, String> {
        let mut filter = Self::wildcard(&format!("{prefix}{SESSION_ID_CONCATENATOR}*"), ignore_case)?;
        filter.kind = FilterKind::SessionPrefix;
        Ok(filter)
    }

    /// Compiles `pattern` anchored at both ends.
    fn build(kind: FilterKind, pattern: &str, ignore_case: bool) -> Result<Self, regex::Error> {
        let anchored = format!(r"\A(?:{pattern})\z");
        let pattern = RegexBuilder::new(&anchored).case_insensitive(ignore_case).build()?;
        Ok(Self { kind, pattern })
    }

    /// The kind of filter.
    pub fn kind(&self) -> FilterKind {
        self.kind
    }

    /// True when the key (in its stored spelling) matches.
    pub fn test(&self, key: &CacheKey) -> bool {
        self.pattern.is_match(key.name())
    }
}

/// Translates a wildcard into a regex, mirroring BoxLang's `WildcardFilter.toRegex`.
fn to_regex(wildcard: &str) -> String {
    let chars: Vec<char> = wildcard.chars().collect();
    let mut regex = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '*' => {
                while i + 1 < chars.len() && chars[i + 1] == '*' {
                    i += 1;
                }
                regex.push_str(".*");
            }
            '?' => regex.push('.'),
            '\\' => {
                // The next character is literal, a trailing backslash is a literal backslash.
                if i + 1 < chars.len() {
                    i += 1;
                }
                push_literal(&mut regex, chars[i]);
            }
            '[' => match find_set_end(&chars, i) {
                Some(close) => {
                    push_set(&mut regex, &chars[i + 1..close]);
                    i = close;
                }
                None => push_literal(&mut regex, c),
            },
            _ => push_literal(&mut regex, c),
        }
        i += 1;
    }
    regex
}

/// Index of the `]` closing the set opened at `open`. The first set character may itself be `]`.
fn find_set_end(chars: &[char], open: usize) -> Option<usize> {
    let mut start = open + 1;
    if matches!(chars.get(start), Some('!' | '^')) {
        start += 1;
    }
    (start + 1..chars.len()).find(|&i| chars[i] == ']')
}

/// Appends a character class for the set body between the brackets.
fn push_set(regex: &mut String, set: &[char]) {
    regex.push('[');
    let mut start = 0;
    if matches!(set.first(), Some('!' | '^')) {
        regex.push('^');
        start = 1;
    }
    for &c in &set[start..] {
        // A dash stays unescaped so it still makes a range.
        if matches!(c, '\\' | '[' | ']' | '&' | '^') {
            regex.push('\\');
        }
        regex.push(c);
    }
    regex.push(']');
}

/// Appends `c` as a literal, escaping regex metacharacters.
fn push_literal(regex: &mut String, c: char) {
    if ".[]{}()*+-?^$|\\".contains(c) {
        regex.push('\\');
    }
    regex.push(c);
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: [&str; 8] = ["user_1", "user_22", "User_3", "order_1", "order-2", "x.y", "session_a", "bx.session.b"];

    fn matching(filter: &KeyFilter, keys: &[&str]) -> Vec<String> {
        let mut out: Vec<String> = keys.iter().filter(|k| filter.test(&CacheKey::new(**k))).map(|k| k.to_string()).collect();
        out.sort();
        out
    }

    fn wild(w: &str, keys: &[&str]) -> Vec<String> {
        matching(&KeyFilter::wildcard(w, true).unwrap(), keys)
    }

    /// Mirrors oracle case 09.
    #[test]
    fn wildcard_matches_oracle() {
        assert_eq!(wild("user_*", &KEYS), ["User_3", "user_1", "user_22"]);
        assert_eq!(wild("*_1", &KEYS), ["order_1", "user_1"]);
        assert_eq!(wild("*r_2*", &KEYS), ["user_22"]);
        assert_eq!(wild("user_?", &KEYS), ["User_3", "user_1"]);
        assert!(wild("user_1,order_1", &KEYS).is_empty());
        assert_eq!(wild("x.y", &KEYS), ["x.y"]);
        assert!(wild("nothing*", &KEYS).is_empty());
    }

    #[test]
    fn wildcard_sets_and_escapes_match_oracle() {
        let keys = ["x.y", "xzy", "a(b)", "a+b", "aab", "helloaworld", "hellodworld", "hello[abc]world", "a*b", "aXXb", "a]b", "axb"];
        assert_eq!(wild("x.y", &keys), ["x.y"]);
        assert_eq!(wild("a(b)", &keys), ["a(b)"]);
        assert_eq!(wild("a+b", &keys), ["a+b"]);
        assert_eq!(wild("hello[abc]world", &keys), ["helloaworld"]);
        assert_eq!(wild("hello[!abc]world", &keys), ["hellodworld"]);
        assert_eq!(wild("hello[^abc]world", &keys), ["hellodworld"]);
        assert_eq!(wild("hello[a-c]world", &keys), ["helloaworld"]);
        assert_eq!(wild(r"a\*b", &keys), ["a*b"]);
        assert_eq!(wild(r"hello\[abc]world", &keys), ["hello[abc]world"]);
        assert_eq!(wild("a[]x]b", &keys), ["a]b", "axb"]);
        assert!(wild("a[b", &keys).is_empty());
    }

    #[test]
    fn regex_matches_oracle() {
        let f = KeyFilter::regex(r"^order[_-]\d$", true).unwrap();
        assert_eq!(f.kind().class_name(), "RegexFilter");
        assert_eq!(matching(&f, &KEYS), ["order-2", "order_1"]);
        assert_eq!(matching(&KeyFilter::regex(r"^user_\d+$", true).unwrap(), &KEYS), ["User_3", "user_1", "user_22"]);
        assert_eq!(matching(&KeyFilter::regex(r"x\.y", true).unwrap(), &KEYS), ["x.y"]);
        assert_eq!(KeyFilter::regex("(", true).unwrap_err(), "Invalid regex: (");
    }

    #[test]
    fn case_sensitive_and_session_prefix() {
        assert_eq!(matching(&KeyFilter::wildcard("user_*", false).unwrap(), &KEYS), ["user_1", "user_22"]);
        let f = KeyFilter::session_prefix("app", true).unwrap();
        assert_eq!(f.kind().class_name(), "SessionPrefixFilter");
        assert_eq!(matching(&f, &["app:1", "APP:2", "app1", "other:1"]), ["APP:2", "app:1"]);
    }
}
