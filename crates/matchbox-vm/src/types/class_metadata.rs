//! What a class declares about itself beyond its code: documentation, annotations and properties.
//!
//! The compiler stores one [`ClassMetadata`] per class in the constant pool of the class's constructor, and
//! `$bx.meta` and `getMetadata()` read it from there.

use serde::{Deserialize, Serialize};

use super::Constant;

/// The parts of a `/** ... */` block: `hint` for the text before the first tag, then one entry per `@tag`.
pub type Documentation = Vec<(String, String)>;

/// Declared annotations in source order, with literal values. One without a value is an empty string.
pub type Annotations = Vec<(String, Constant)>;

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
    pub fn annotation(&self, name: &str) -> Option<&Constant> {
        self.annotations.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value)
    }
}

/// The documentation of one method; its signature is kept with the class's other signatures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MethodMetadata {
    /// The method name as written.
    pub name: String,
    /// The method's documentation block, without the tags that describe a parameter.
    pub documentation: Documentation,
    /// The description of each parameter that has one, by parameter name.
    pub parameters: Vec<(String, String)>,
}
