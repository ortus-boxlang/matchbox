//! The rules BoxLang uses to compare text, shared by the `==` and ordering operators of the
//! [`VM`](crate::vm::VM) and by the BIFs that search arrays and lists.

/// The boolean that a word stands for: `true`, `yes`, `false` or `no`, in any case and with or without
/// surrounding white space. `None` for any other text, numbers included.
///
/// # Examples
///
/// ```
/// use matchbox_vm::comparison::boolean_word;
/// assert_eq!(boolean_word(" YES "), Some(true));
/// assert_eq!(boolean_word("False"), Some(false));
/// assert_eq!(boolean_word("1"), None);
/// ```
pub fn boolean_word(text: &str) -> Option<bool> {
    let word = text.trim_matches(|character| character <= ' ');
    if word.eq_ignore_ascii_case("true") || word.eq_ignore_ascii_case("yes") {
        Some(true)
    } else if word.eq_ignore_ascii_case("false") || word.eq_ignore_ascii_case("no") {
        Some(false)
    } else {
        None
    }
}

/// Whether two texts are equal as BoxLang compares them: as numbers when both read as numbers, as
/// booleans when both are [`boolean_word`]s, and otherwise as text, with or without case.
///
/// # Examples
///
/// ```
/// use matchbox_vm::comparison::text_equals;
/// assert!(text_equals("1.0", "1", true));
/// assert!(text_equals("yes", "TRUE", true));
/// assert!(text_equals("abc", "ABC", false));
/// assert!(!text_equals("abc", "ABC", true));
/// ```
pub fn text_equals(left: &str, right: &str, case_sensitive: bool) -> bool {
    if let (Ok(left), Ok(right)) = (left.trim().parse::<f64>(), right.trim().parse::<f64>()) {
        return crate::number::near(left, right);
    }
    if let (Some(left), Some(right)) = (boolean_word(left), boolean_word(right)) {
        return left == right;
    }
    if case_sensitive {
        left == right
    } else {
        left.to_lowercase() == right.to_lowercase()
    }
}
