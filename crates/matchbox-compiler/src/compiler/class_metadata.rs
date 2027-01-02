//! Collects what a class declares about itself ([`ClassMetadata`]) from its syntax tree and its source text.
//!
//! The parser drops comments, so a documentation block is read from the source just before its declaration.

use matchbox_vm::types::class_metadata::{AnnotationValue, Annotations, ClassMetadata, Documentation, MethodMetadata, PropertyMetadata};

use crate::ast::{Attribute, ClassMember, Expression, ExpressionKind, FunctionParam, Literal, PropertyDeclaration, StatementKind, StringPart};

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
                metadata.methods.push(method_metadata(name, documentation, params));
            }
        }
    }
    metadata
}

/// The documentation of one method. The tag `@title` describes the parameter `title`, and `@title.since` is the tag
/// `since` of that parameter.
fn method_metadata(name: &str, documentation: Documentation, params: &[FunctionParam]) -> MethodMetadata {
    let mut metadata = MethodMetadata { name: name.to_string(), documentation: Documentation::new(), parameters: vec![Documentation::new(); params.len()] };
    for (tag, text) in documentation {
        if let Some(index) = parameter_named(&tag, params) {
            metadata.parameters[index].push(("hint".to_string(), text));
        } else if let Some((index, rest)) = parameter_part(&tag, params) {
            metadata.parameters[index].push((rest.to_string(), text));
        } else {
            metadata.documentation.push((tag, text));
        }
    }
    metadata
}

/// The position of the parameter called `name`.
fn parameter_named(name: &str, params: &[FunctionParam]) -> Option<usize> {
    params.iter().position(|param| param.name.eq_ignore_ascii_case(name))
}

/// Splits `title.hint` into the position of the parameter `title` and `hint`.
fn parameter_part<'a>(name: &'a str, params: &[FunctionParam]) -> Option<(usize, &'a str)> {
    let (parameter, rest) = name.split_once('.')?;
    Some((parameter_named(parameter, params)?, rest))
}

/// The annotations of a function and of each of its parameters. An annotation of the function named after a
/// parameter, such as `@title.hint( "..." )`, belongs to that parameter and wins over the one written in the
/// parameter list.
pub(super) fn function_annotations(attributes: &[Attribute], params: &[FunctionParam]) -> (Annotations, Vec<Annotations>) {
    let mut own = Annotations::new();
    let mut parameters = parameter_annotations(params);
    for (name, value) in declared_annotations(attributes) {
        match parameter_part(&name, params) {
            Some((index, rest)) => parameters[index].push((rest.to_string(), value)),
            None => own.push((name, value)),
        }
    }
    (own, parameters)
}

/// The annotations written after each parameter.
pub(super) fn parameter_annotations(params: &[FunctionParam]) -> Vec<Annotations> {
    params.iter().map(|param| declared_annotations(&param.annotations).collect()).collect()
}

/// What BoxLang reports for an annotation value that only running code could know.
const RUNTIME_EXPRESSION: &str = "<Runtime Expression>";

/// The annotations of a declaration as metadata, without the ones the compiler adds for itself. Several values,
/// as in `@name( 1, 2 )`, are an array.
pub(super) fn declared_annotations(attributes: &[Attribute]) -> impl Iterator<Item = (String, AnnotationValue)> + '_ {
    attributes
        .iter()
        .filter(|attribute| attribute.name != super::SOURCE_FILE_ATTRIBUTE && attribute.name != crate::BUILTIN_ATTRIBUTE)
        .map(|attribute| {
            let value = match attribute.args.as_slice() {
                [] => AnnotationValue::Text(String::new()),
                [argument] => annotation_value(&argument.value),
                several => AnnotationValue::Array(several.iter().map(|argument| annotation_value(&argument.value)).collect()),
            };
            (attribute.name.clone(), value)
        })
}

/// An annotation value as metadata: a literal keeps its type, a bare name is text and any other expression is
/// [`RUNTIME_EXPRESSION`].
fn annotation_value(value: &Expression) -> AnnotationValue {
    let bare_name = match &value.kind {
        ExpressionKind::Identifier(_) | ExpressionKind::MemberAccess { .. } => value.dotted_name(),
        _ => None,
    };
    bare_name.map(AnnotationValue::Text)
        .or_else(|| literal_value(value))
        .unwrap_or_else(|| AnnotationValue::Text(RUNTIME_EXPRESSION.to_string()))
}

/// The value of a literal expression, `None` when it is not a literal or holds something that is not one.
fn literal_value(value: &Expression) -> Option<AnnotationValue> {
    let ExpressionKind::Literal(literal) = &value.kind else { return None };
    Some(match literal {
        Literal::String(parts) => AnnotationValue::Text(literal_text(parts)?),
        Literal::Number(number) => AnnotationValue::Number(*number),
        Literal::Boolean(flag) => AnnotationValue::Boolean(*flag),
        Literal::Null => AnnotationValue::Null,
        Literal::Array(items) => AnnotationValue::Array(items.iter().map(literal_value).collect::<Option<_>>()?),
        Literal::Struct(members) | Literal::OrderedStruct(members) => AnnotationValue::Struct(
            members.iter().map(|(key, value)| Some((key_text(key)?, literal_value(value)?))).collect::<Option<_>>()?,
        ),
        Literal::Function { .. } => return None,
    })
}

/// The name a struct literal gives a key: a word, a string or a number.
fn key_text(key: &Expression) -> Option<String> {
    match &key.kind {
        ExpressionKind::Identifier(name) => Some(name.clone()),
        ExpressionKind::Literal(Literal::String(parts)) => literal_text(parts),
        ExpressionKind::Literal(Literal::Number(number)) => Some(number.to_string()),
        _ => None,
    }
}

/// The text of a string literal, `None` when it has an expression inside.
fn literal_text(parts: &[StringPart]) -> Option<String> {
    parts.iter().map(|part| match part { StringPart::Text(text) => Some(text.as_str()), _ => None }).collect()
}

/// The metadata of one property, in either form: `property name="x" type="y"` or `property y x`.
fn property_metadata(source: &str, property: &PropertyDeclaration) -> PropertyMetadata {
    let text = |text: &str| AnnotationValue::Text(text.to_string());
    let short = !property.annotations.iter().any(|annotation| annotation.key.eq_ignore_ascii_case("name"));
    let mut annotations = Annotations::new();
    for annotation in &property.annotations {
        match &annotation.value {
            // The bare words of the short form are the type and the name.
            None if short => {
                if annotation.key != property.name {
                    annotations.push(("type".to_string(), text(&annotation.key)));
                }
            }
            value => annotations.push((annotation.key.clone(), value.as_ref().map_or_else(|| text(""), annotation_value))),
        }
    }
    annotations.extend(declared_annotations(&property.leading_annotations));
    for (key, value) in [("name", text(&property.name)), ("type", text("any")), ("default", AnnotationValue::Null)] {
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
