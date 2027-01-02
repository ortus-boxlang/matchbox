//! Collects what a class declares about itself ([`ClassMetadata`]) from its syntax tree and its source text.
//!
//! The parser drops comments, so a documentation block is read from the source just before its declaration.

use matchbox_vm::types::class_metadata::{Annotations, ClassMetadata, Documentation, MethodMetadata, PropertyMetadata};
use matchbox_vm::types::{Constant, box_string::BoxString};

use crate::ast::{ClassMember, Expression, ExpressionKind, Literal, PropertyDeclaration, StatementKind, StringPart};

/// Collects the metadata of one class.
///
/// `source` is the text the spans of `members` point into, and `start` the offset where the class declaration
/// starts in it. An empty `source` gives metadata without documentation.
pub(super) fn collect(source: &str, start: usize, annotations: Annotations, members: &[ClassMember]) -> ClassMetadata {
    let mut metadata = ClassMetadata { documentation: documentation_before(source, start), annotations, ..Default::default() };
    for member in members {
        match member {
            ClassMember::Property(property) => metadata.properties.push(property_metadata(source, property)),
            ClassMember::Statement(statement) => {
                let StatementKind::FunctionDecl { name, params, .. } = &statement.kind else { continue };
                let documentation = statement.span.map(|span| documentation_before(source, span.start)).unwrap_or_default();
                // A tag named like a parameter describes that parameter.
                let (parameters, documentation) = documentation.into_iter()
                    .partition(|(tag, _)| params.iter().any(|param| param.name.eq_ignore_ascii_case(tag)));
                metadata.methods.push(MethodMetadata { name: name.clone(), documentation, parameters });
            }
        }
    }
    metadata
}

/// An annotation value as a constant: a literal keeps its type, a bare name is text, no value is an empty string
/// and any other expression, which only running code could know, is null.
pub(super) fn annotation_value(value: Option<&Expression>) -> Constant {
    let text = |text: &str| Constant::String(BoxString::new(text));
    let Some(value) = value else { return text("") };
    match &value.kind {
        ExpressionKind::Literal(Literal::String(parts)) => parts
            .iter()
            .map(|part| match part { StringPart::Text(text) => Some(text.as_str()), _ => None })
            .collect::<Option<String>>()
            .map_or(Constant::Null, |joined| text(&joined)),
        ExpressionKind::Literal(Literal::Number(number)) => Constant::Number(*number),
        ExpressionKind::Literal(Literal::Boolean(flag)) => Constant::Boolean(*flag),
        ExpressionKind::Identifier(_) | ExpressionKind::MemberAccess { .. } => {
            value.dotted_name().map_or(Constant::Null, |name: String| text(&name))
        }
        _ => Constant::Null,
    }
}

/// The metadata of one property, in either form: `property name="x" type="y"` or `property y x`.
fn property_metadata(source: &str, property: &PropertyDeclaration) -> PropertyMetadata {
    let short = !property.annotations.iter().any(|annotation| annotation.key.eq_ignore_ascii_case("name"));
    let mut annotations = Annotations::new();
    for annotation in &property.annotations {
        if short && annotation.value.is_none() {
            // The bare words of the short form are the type and the name.
            if annotation.key != property.name {
                annotations.push(("type".to_string(), Constant::String(BoxString::new(&annotation.key))));
            }
        } else {
            annotations.push((annotation.key.clone(), annotation_value(annotation.value.as_ref())));
        }
    }
    for (key, value) in [
        ("name", Constant::String(BoxString::new(&property.name))),
        ("type", Constant::String(BoxString::new("any"))),
        ("default", Constant::Null),
    ] {
        if !annotations.iter().any(|(present, _)| present.eq_ignore_ascii_case(key)) {
            annotations.push((key.to_string(), value));
        }
    }
    PropertyMetadata { name: property.name.clone(), documentation: documentation_before(source, property.span.start), annotations }
}

/// Reads the documentation block that belongs to the declaration at `start`: the nearest `/** ... */` before it
/// with nothing but space and other comments in between. Empty when there is none.
fn documentation_before(source: &str, start: usize) -> Documentation {
    let mut before = source.get(..start).unwrap_or_default().trim_end();
    loop {
        if before.ends_with("*/") {
            let Some(open) = before.rfind("/*") else { return Documentation::new() };
            let block = &before[open..];
            if block.len() > "/***/".len() && block.starts_with("/**") {
                return parse_documentation(&block["/**".len()..block.len() - "*/".len()]);
            }
            before = before[..open].trim_end();
            continue;
        }
        let line = before.rfind('\n').map_or(0, |end| end + 1);
        if !before[line..].trim_start().starts_with("//") {
            return Documentation::new();
        }
        before = before[..line].trim_end();
    }
}

/// Splits the inside of a documentation block into its hint and its tags.
///
/// A line that starts with `@` opens a tag; the lines after it belong to that tag.
fn parse_documentation(block: &str) -> Documentation {
    let mut parts: Documentation = vec![("hint".to_string(), String::new())];
    for line in block.lines() {
        let line = line.trim();
        let line = line.strip_prefix('*').map_or(line, |rest| rest.strip_prefix(' ').unwrap_or(rest));
        if let Some(tag) = line.trim_start().strip_prefix('@') {
            let (name, value) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
            parts.push((name.to_string(), value.trim().to_string()));
        } else if let Some((_, text)) = parts.last_mut() {
            text.push('\n');
            text.push_str(line);
        }
    }
    for (_, text) in &mut parts {
        *text = text.trim().to_string();
    }
    if parts[0].1.is_empty() {
        parts.remove(0);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hint, tags and indented continuation lines come out as BoxLang reports them.
    #[test]
    fn splits_a_block_into_hint_and_tags() {
        let source = "/**\n * First. Second\n * line.\n *\n * Next.\n * @since 1.0\n *   more\n * @flag\n */\nclass {}";
        let parts = documentation_before(source, source.find("class").unwrap());
        let expected = [("hint", "First. Second\nline.\n\nNext."), ("since", "1.0\n  more"), ("flag", "")];
        assert_eq!(parts, expected.map(|(name, text)| (name.to_string(), text.to_string())));
    }

    /// Plain comments are skipped; code between the block and the declaration ends the search.
    #[test]
    fn finds_only_the_block_that_belongs_to_the_declaration() {
        let skipped = "/** Far. */\n\n// note\n/* other */ function x() {}";
        assert_eq!(documentation_before(skipped, skipped.find("function").unwrap())[0].1, "Far.");
        let taken = "/** Mine. */ a = 1;\nfunction x() {}";
        assert!(documentation_before(taken, taken.find("function").unwrap()).is_empty());
        assert!(documentation_before("/**/ class {}", 5).is_empty());
    }
}
