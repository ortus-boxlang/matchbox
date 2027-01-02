//! What a class declares about itself beyond its code: documentation, annotations and properties.
//!
//! The compiler stores one [`ClassMetadata`] per class in the constant pool of the class's constructor, and
//! `$bx.meta` and `getMetadata()` read it from there.

use serde::{Deserialize, Serialize};

/// The parts of a `/** ... */` block: `hint` for the text before the first tag, then one entry per `@tag`.
pub type Documentation = Vec<(String, String)>;

/// The value of an annotation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AnnotationValue {
    /// A string or a bare word. Empty for an annotation without a value.
    Text(String),
    /// A number.
    Number(f64),
    /// `true` or `false`.
    Boolean(bool),
    /// `null`.
    Null,
    /// An array, or the several values of `@name( 1, 2 )`.
    Array(Vec<AnnotationValue>),
    /// A struct, its members in source order.
    Struct(Vec<(String, AnnotationValue)>),
}

/// Declared annotations in source order. When a name repeats, the last value counts.
pub type Annotations = Vec<(String, AnnotationValue)>;

/// Whether `annotations` say `output=false`.
pub fn is_silent(annotations: &Annotations) -> bool {
    annotations.iter().rev().find(|(name, _)| name.eq_ignore_ascii_case("output")).is_some_and(|(_, value)| match value {
        AnnotationValue::Boolean(flag) => !flag,
        AnnotationValue::Text(text) => text.eq_ignore_ascii_case("false"),
        _ => false,
    })
}

/// What the source of a class says about the class, its properties and its methods.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ClassMetadata {
    /// The class's documentation block.
    pub documentation: Documentation,
    /// The annotations on the class line, `extends` and `implements` included.
    pub annotations: Annotations,
    /// The properties, in source order.
    pub properties: Vec<PropertyMetadata>,
    /// The methods written in the class, in source order. Generated accessors are not among them.
    pub methods: Vec<MethodMetadata>,
}

impl ClassMetadata {
    /// Removes every documentation text. Annotations, properties and method names stay, because code reads them.
    pub fn strip_documentation(&mut self) {
        self.documentation = Documentation::new();
        for property in &mut self.properties {
            property.documentation = Documentation::new();
        }
        for method in &mut self.methods {
            method.documentation = Documentation::new();
            method.parameters = Vec::new();
        }
    }
}

/// One `property` of a class.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PropertyMetadata {
    /// The property name as written.
    pub name: String,
    /// The property's documentation block.
    pub documentation: Documentation,
    /// All annotations, `name`, `type` and `default` included.
    pub annotations: Annotations,
}

impl PropertyMetadata {
    /// The literal value of an annotation, or `None` when the property does not have it.
    pub fn annotation(&self, name: &str) -> Option<&AnnotationValue> {
        self.annotations.iter().rev().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value)
    }
}

/// The documentation of one method; its signature is kept with the class's other signatures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MethodMetadata {
    /// The method name as written.
    pub name: String,
    /// The method's documentation block, without the tags that describe a parameter.
    pub documentation: Documentation,
    /// The documentation of each parameter, in the order of the signature. Empty when the program was built without
    /// documentation.
    pub parameters: Vec<Documentation>,
}
