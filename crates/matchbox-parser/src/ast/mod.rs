use crate::tokenizer::Span;

#[derive(Debug, Clone, PartialEq)]
pub struct Statement {
    pub kind: StatementKind,
    pub line: u32,
    pub span: Option<Span>,
    pub body_span: Option<Span>,
    pub incomplete: bool,
}

impl Statement {
    pub fn new(kind: StatementKind, line: u32) -> Self {
        Self { kind, line, span: None, body_span: None, incomplete: false }
    }

    pub fn with_span(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FunctionParam {
    pub name: String,
    pub type_name: Option<String>,
    pub required: bool,
    pub default_value: Option<Expression>,
    /// Annotations written after the parameter, such as `required string title hint="..."`, in source order.
    pub annotations: Vec<Attribute>,
}

/// One annotation: `@name( value )` before a declaration, or `name=value` or `name` after it.
#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    /// The name as written.
    pub name: String,
    /// The values, none for an annotation without one. Only the `@name( ... )` form can have several.
    pub args: Vec<Argument>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct FunctionModifiers {
    pub access: Option<String>,
    pub is_static: bool,
    pub is_abstract: bool,
    pub is_final: bool,
    /// The annotations of the function in source order: `@name( value )` before it, then `name=value` after its
    /// parameter list.
    pub annotations: Vec<Attribute>,
    /// The return type as written (`string function f()`), when there is one.
    pub return_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClassModifiers {
    pub is_abstract: bool,
    pub is_final: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StatementKind {
    /// Statements executed once for the class rather than once per instance.
    StaticInitializer(Vec<Statement>),
    /// A final binding protects the name, not the value stored under it.
    FinalDecl { name: String, value: Expression },
    Import {
        path: String,
        alias: Option<String>,
    },
    ClassDecl {
        name: String,
        attributes: Vec<Attribute>,
        modifiers: ClassModifiers,
        extends: Option<String>,
        accessors: bool,
        implements: Vec<String>,
        members: Vec<ClassMember>,
    },
    InterfaceDecl {
        name: String,
        annotations: Vec<Attribute>,
        extends: Vec<String>,
        members: Vec<Statement>,
    },
    FunctionDecl {
        name: String,
        modifiers: FunctionModifiers,
        return_type: Option<String>,
        params: Vec<FunctionParam>,
        body: FunctionBody,
    },
    ForLoop {
        item: String,
        index: Option<String>,
        collection: Expression,
        body: Vec<Statement>,
    },
    ForClassic {
        init: Option<Box<Statement>>,
        condition: Option<Expression>,
        update: Option<Expression>,
        body: Vec<Statement>,
    },
    WhileLoop {
        condition: Expression,
        body: Vec<Statement>,
    },
    DoWhile {
        body: Vec<Statement>,
        condition: Expression,
    },
    If {
        condition: Expression,
        then_branch: Vec<Statement>,
        else_branch: Option<Vec<Statement>>,
    },
    Switch {
        value: Expression,
        cases: Vec<SwitchCase>,
        default_case: Option<Vec<Statement>>,
    },
    Return(Option<Expression>),
    Throw(Option<Expression>),
    Continue(Option<String>),
    Break(Option<String>),
    /// `label: for ( ... )`; `body` holds the single labeled loop.
    Labeled {
        label: String,
        body: Vec<Statement>,
    },
    /// A bare `{ ... }` block of statements. BoxLang has no block scope, so it only groups statements.
    Block(Vec<Statement>),
    Rethrow,
    Assert {
        condition: Expression,
        message: Option<Expression>,
    },
    Param {
        name: String,
        default: Option<Expression>,
    },
    Not(Expression),
    Include(Expression),
    Destructure {
        kind: DestructureKind,
        source: Expression,
        bindings: Vec<(String, Option<String>)>, // (source_name, local_name?)
        rest: Option<String>,                    // `...rest` target, always last
    },
    BufferOutput(Expression), // Write expression to output buffer (templates)
    TryCatch {
        try_branch: Vec<Statement>,
        catches: Vec<CatchBlock>,
        finally_branch: Option<Vec<Statement>>,
    },
    VariableDecl {
        name: String,
        value: Expression,
    },
    Component {
        name: String,
        attributes: Vec<(Expression, Expression)>,
        body: Option<Vec<Statement>>,
    },
    Expression(Expression),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitchCase {
    pub value: Expression,
    pub body: Vec<Statement>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CatchBlock {
    /// Empty for an untyped catch.
    pub types: Vec<String>,
    pub exception_var: String,
    pub body: Vec<Statement>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DestructureKind {
    Object,
    Array,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClassMember {
    Property(PropertyDeclaration),
    Statement(Statement),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PropertyDeclaration {
    pub name: String,
    /// The `@name( value )` annotations before the property.
    pub leading_annotations: Vec<Attribute>,
    /// The annotations after the word `property`, its type and name included.
    pub annotations: Vec<PropertyAnnotation>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PropertyAnnotation {
    pub key: String,
    pub key_span: Span,
    pub value: Option<Expression>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expression {
    pub kind: ExpressionKind,
    pub line: u32,
    pub span: Option<Span>,
    pub incomplete: bool,
}

impl Expression {
    pub fn new(kind: ExpressionKind, line: u32) -> Self {
        Self { kind, line, span: None, incomplete: false }
    }

    pub fn with_span(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }

    /// Returns a dotted identifier path, or `None` for a computed expression.
    pub fn dotted_name(&self) -> Option<String> {
        match &self.kind {
            ExpressionKind::Identifier(name) => Some(name.clone()),
            ExpressionKind::MemberAccess { base, member } => Some(format!("{}.{member}", base.dotted_name()?)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Argument {
    pub name: Option<String>,
    pub value: Expression,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExpressionKind {
    /// A qualified class name to the left of `::`, not a chain of property reads.
    QualifiedClass(String),
    DynamicNew {
        class_name: Box<Expression>,
        args: Vec<Argument>,
    },
    New {
        class_path: String,
        args: Vec<Argument>,
    },
    Assignment {
        target: AssignmentTarget,
        value: Box<Expression>,
    },
    Binary {
        left: Box<Expression>,
        operator: String,
        right: Box<Expression>,
    },
    UnaryNot(Box<Expression>),
    UnaryBitwiseNot(Box<Expression>),
    Ternary {
        condition: Box<Expression>,
        then_expr: Box<Expression>,
        else_expr: Box<Expression>,
    },
    Elvis {
        left: Box<Expression>,
        right: Box<Expression>,
    },
    FunctionCall {
        base: Box<Expression>,
        args: Vec<Argument>,
    },
    ArrayAccess {
        base: Box<Expression>,
        index: Box<Expression>,
    },
    MemberAccess {
        base: Box<Expression>,
        member: String,
    },
    SafeMemberAccess {
        base: Box<Expression>,
        member: String,
    },
    Prefix {
        operator: String,
        target: AssignmentTarget,
    },
    Postfix {
        base: Box<Expression>,
        operator: String,
    },
    Spread(Box<Expression>),
    Identifier(String),
    Literal(Literal),
}

#[derive(Debug, Clone, PartialEq)]
pub enum AssignmentTarget {
    Identifier(String),
    Member {
        base: Box<Expression>,
        member: String,
    },
    Index {
        base: Box<Expression>,
        index: Box<Expression>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    String(Vec<StringPart>),
    Number(f64),
    Boolean(bool),
    Null,
    Array(Vec<Expression>),
    Struct(Vec<(Expression, Expression)>),
    /// `[ "z": 1, a: 2 ]`: a struct that keeps its keys in the order they were written, as `structNew( "ordered" )` does.
    OrderedStruct(Vec<(Expression, Expression)>),
    Function {
        params: Vec<FunctionParam>,
        /// Annotations between the parameter list and the body: `function( a ) hint="..." {}`.
        annotations: Vec<Attribute>,
        body: FunctionBody,
        is_lambda: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum FunctionBody {
    Block(Vec<Statement>),
    Component(Vec<Statement>),
    Expression(Box<Expression>),
    Abstract,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StringPart {
    Text(String),
    Expression(Expression),
}
