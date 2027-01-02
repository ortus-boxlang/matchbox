use crate::ast::*;
use crate::tokenizer::*;
use anyhow::{bail, Result};
use crate::source_type::{source_type_of, SourceType};

pub mod template;

/// A user-facing BoxLang parse error.
///
/// Carries the optional filename, the source span where the error occurred,
/// a human-readable message, and (when available) a copy of the source text
/// so that `Display` can render a snippet with a caret pointing at the
/// offending column.
#[derive(Debug, Clone)]
pub struct ParseError {
    pub filename: Option<String>,
    pub span: Span,
    pub message: String,
    pub source: Option<String>,
}

impl ParseError {
    pub fn new(filename: Option<&str>, span: Span, message: impl Into<String>) -> Self {
        Self {
            filename: filename.map(|s| s.to_string()),
            span,
            message: message.into(),
            source: None,
        }
    }

    /// Attach source text so the rendered error can show a snippet.
    pub fn with_source(mut self, source: &str) -> Self {
        self.source = Some(source.to_string());
        self
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let location = match &self.filename {
            Some(name) => format!("{}:{}:{}", name, self.span.line, self.span.col),
            None => format!("line {}:{}", self.span.line, self.span.col),
        };
        write!(f, "error: {}\n  --> {}", self.message, location)?;
        if let Some(source) = &self.source {
            if let Some(snippet) = render_snippet(source, self.span) {
                write!(f, "\n{}", snippet)?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for ParseError {}

/// Render a `  | source line\n  |     ^^^ label` snippet for the given span, if
/// the line falls within `source`.
fn render_snippet(source: &str, span: Span) -> Option<String> {
    let line_idx = span.line.checked_sub(1)? as usize;
    let line = source.lines().nth(line_idx)?;
    let gutter_width = span.line.to_string().len();
    let pad = " ".repeat(gutter_width);
    let col = span.col.max(1) as usize;
    // Caret length: at least 1, capped by remaining line width.
    let span_len = span.end.saturating_sub(span.start).max(1) as usize;
    let caret_len = span_len.min(line.len().saturating_sub(col - 1).max(1));
    let caret_pad = " ".repeat(col - 1);
    let caret = "^".repeat(caret_len);
    Some(format!(
        "{pad} |\n{lineno} | {line}\n{pad} | {caret_pad}{caret}",
        pad = pad,
        lineno = span.line,
        line = line,
        caret_pad = caret_pad,
        caret = caret
    ))
}

pub type ParseResult<T> = std::result::Result<T, ParseError>;

pub fn parse_bxm(source: &str, filename: Option<&str>) -> Result<Vec<Statement>> {
    template::parse_template(source, filename)
}

pub fn parse(source: &str, filename: Option<&str>) -> Result<Vec<Statement>> {
    parse_script(source, filename, false)
}

/// Parses script, as CFML script when `cfml` is true.
pub(crate) fn parse_script(source: &str, filename: Option<&str>, cfml: bool) -> Result<Vec<Statement>> {
    let lexed = lex(source);
    if let Some((span, message)) = lexed.errors().first() {
        return Err(ParseError::new(filename, *span, message).with_source(source).into());
    }
    let mut parser = Parser::new(source, lexed.tokens(), filename);
    parser.cfml = cfml;
    match parser.parse_program() {
        Ok(stmts) => Ok(stmts),
        Err(err) => {
            // If the underlying error is a ParseError without source text,
            // attach the source so the rendered message can show a snippet.
            if let Some(parse_err) = err.downcast_ref::<ParseError>() {
                if parse_err.source.is_none() {
                    let mut enriched = parse_err.clone();
                    enriched.source = Some(source.to_string());
                    return Err(enriched.into());
                }
            }
            Err(err)
        }
    }
}

/// Parses `source` as the type its file name and text say, see [`source_type_of`].
///
/// # Errors
///
/// Fails like [`parse_as`].
pub fn parse_source(source: &str, filename: Option<&str>) -> Result<Vec<Statement>> {
    parse_as(source, filename, source_type_of(filename, source))
}

/// Parses `source` as the given [`SourceType`].
///
/// The BoxLang types call [`parse`] and [`parse_bxm`]. The CFML types need the `cfml` feature; without it they fail
/// with "CFML support is not built in". With it, CFML script uses the script parser and CFML tags are not supported
/// yet.
///
/// # Errors
///
/// Fails when the source does not parse, or when its type is CFML and the `cfml` feature is off or lacks the form.
pub fn parse_as(source: &str, filename: Option<&str>, kind: SourceType) -> Result<Vec<Statement>> {
    match kind {
        SourceType::BoxScript => parse(source, filename),
        SourceType::BoxTemplate => parse_bxm(source, filename),
        #[cfg(feature = "cfml")]
        SourceType::CfScript => parse_script(source, filename, true),
        #[cfg(feature = "cfml")]
        SourceType::CfTemplate => template::parse_cf_template(source, filename),
        #[cfg(not(feature = "cfml"))]
        SourceType::CfScript | SourceType::CfTemplate => anyhow::bail!("CFML support is not built in"),
    }
}

/// Editor inspection retains valid statements within their original scopes and reports recovered errors.
pub fn parse_recover(source: &str, filename: Option<&str>) -> (Vec<Statement>, Vec<ParseError>) {
    let lexed = lex(source);
    let mut errors: Vec<_> = lexed.errors().iter().map(|(span, message)|
        ParseError::new(filename, *span, message).with_source(source)).collect();
    let tokens: Vec<_> = lexed.tokens().iter().copied().filter(|token|
        !lexed.errors().iter().any(|(span, _)| token.span.start >= span.start && token.span.start < span.end)).collect();
    let mut parser = Parser::new(source, &tokens, filename);
    parser.issues = Some(Vec::new());
    let statements = parser.parse_program().expect("recovery records statement errors");
    errors.extend(parser.issues.take().unwrap());
    (statements, errors)
}

/// Parse `source` as if it began at `line_offset` blank lines. Used by the
/// template parser so that script-island parse errors report line numbers
/// relative to the template rather than relative to the island's content.
///
/// The implementation prepends `line_offset` newlines so the lexer assigns
/// the same text the right line numbers while preserving column offsets.
/// Any returned `ParseError` has its `source` field cleared so the caller
/// (the template parser) can attach the *full template* source instead of
/// the padded reparse input — otherwise snippets would show leading blank
/// lines.
pub fn parse_with_line_offset(
    source: &str,
    filename: Option<&str>,
    line_offset: u32,
) -> Result<Vec<Statement>> {
    parse_script_with_line_offset(source, filename, line_offset, false)
}

/// [`parse_with_line_offset`] for CFML script when `cfml` is true.
pub(crate) fn parse_script_with_line_offset(
    source: &str,
    filename: Option<&str>,
    line_offset: u32,
    cfml: bool,
) -> Result<Vec<Statement>> {
    if line_offset == 0 {
        return parse_script(source, filename, cfml);
    }
    let mut padded = String::with_capacity(source.len() + line_offset as usize);
    for _ in 0..line_offset {
        padded.push('\n');
    }
    padded.push_str(source);
    match parse_script(&padded, filename, cfml) {
        Ok(stmts) => Ok(stmts),
        Err(err) => {
            // Strip the padded source so the caller can reattach the real
            // template source for snippet rendering.
            if let Some(parse_err) = err.downcast_ref::<ParseError>() {
                let mut stripped = parse_err.clone();
                stripped.source = None;
                Err(stripped.into())
            } else {
                Err(err)
            }
        }
    }
}

struct Parser<'a> {
    source: &'a str,
    tokens: &'a [SyntaxToken],
    pos: usize,
    filename: Option<&'a str>,
    issues: Option<Vec<ParseError>>,
    unclosed_blocks: usize,
    /// Whether the source is CFML script, which differs from BoxLang script in a few small places.
    cfml: bool,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str, tokens: &'a [SyntaxToken], filename: Option<&'a str>) -> Self {
        Self { source, tokens, pos: 0, filename, issues: None, unclosed_blocks: 0, cfml: false }
    }

    fn kind(&self, offset: usize) -> Option<TokenKind> {
        self.tokens.get(self.pos + offset).map(|t| t.kind)
    }

    fn peek_kind(&self) -> Option<TokenKind> {
        self.kind(0)
    }

    fn peek_lexeme(&self) -> Option<&str> {
        self.tokens.get(self.pos).map(|t| &self.source[t.span.start..t.span.end])
    }

    /// In a declaration's name slot BoxLang keywords (e.g. `boolean include`)
    /// are names, not the start of statements.
    fn name_at(&self, offset: usize) -> bool {
        self.tokens.get(self.pos + offset).is_some_and(|t| {
            let text = &self.source[t.span.start..t.span.end];
            text.chars().next().is_some_and(|ch| ch.is_alphabetic() || ch == '_' || ch == '$')
                && text.chars().all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$')
        })
    }

    /// Whether the token `offset` ahead is a plain name: an identifier or a keyword BoxLang also accepts as one
    /// (see [`TokenKind::is_soft_keyword`]).
    fn is_name(&self, offset: usize) -> bool {
        self.kind(offset).is_some_and(|kind| kind == TokenKind::Identifier || kind.is_soft_keyword())
    }

    /// Consumes a plain name (see [`Parser::is_name`]) and returns its spelling.
    ///
    /// Fails when the token is neither an identifier nor a soft keyword.
    fn expect_name(&mut self) -> ParseResult<String> {
        if self.is_name(0) { Ok(self.advance_lexeme().unwrap_or_default()) } else { Err(self.error_expected(TokenKind::Identifier)) }
    }

    /// Whether the statement under the cursor starts with a soft keyword used as a variable, as in `include = 1;`,
    /// `class++;` or `default.x = 2;`. A keyword followed by an assignment, an increment, a member access or an index
    /// is a name; followed by anything else it is the keyword (`if (`, `include "x";`, `class Foo {`).
    /// Whether the cursor is on the `function` of an anonymous function (`function( x ) { ... }`), rather than a
    /// variable named `function`.
    fn starts_function_literal(&self) -> bool {
        self.kind(0) == Some(TokenKind::Function) && self.kind(1) == Some(TokenKind::LeftParen)
    }

    /// Whether the cursor is on an operator spelled as a word (`and`, `or`, `eq`, `is`, `contains`, ...) that is
    /// called as a function, as in `and( 1, 2 )`. In the position of an operand such a word cannot be the operator,
    /// so BoxLang reads a call to the function of that name. `not` is left out: BoxLang rejects `not()`.
    fn is_operator_word_call(&self) -> bool {
        let is_operator = matches!(
            self.kind(0),
            Some(
                TokenKind::AmpAmp | TokenKind::PipePipe | TokenKind::EqualEqual | TokenKind::BangEqual
                    | TokenKind::Greater | TokenKind::GreaterEqual | TokenKind::Less | TokenKind::LessEqual
                    | TokenKind::Xor | TokenKind::Eqv | TokenKind::InstanceOf | TokenKind::Contains
                    | TokenKind::CastAs
            )
        );
        is_operator
            && self.kind(1) == Some(TokenKind::LeftParen)
            && self.tokens.get(self.pos).is_some_and(|token| {
                self.source[token.span.start..token.span.end].chars().all(|ch| ch.is_alphabetic() || ch == '_')
            })
    }

    fn statement_starts_with_name(&self) -> bool {
        let Some(keyword) = self.kind(0).filter(|kind| kind.is_soft_keyword() && *kind != TokenKind::Static) else {
            return false;
        };
        let assigns = matches!(
            self.kind(1),
            Some(
                TokenKind::Equal | TokenKind::PlusEqual | TokenKind::MinusEqual | TokenKind::StarEqual
                    | TokenKind::SlashEqual | TokenKind::PercentEqual | TokenKind::AmpEqual
            )
        );
        // `assert ++x`, `throw [ 1 ]` and `include [ x ]` start a statement with an operand, so only an assignment
        // makes these keywords names.
        let takes_operand = matches!(
            keyword,
            TokenKind::Assert | TokenKind::Throw | TokenKind::Include | TokenKind::Param | TokenKind::Import
                | TokenKind::Var | TokenKind::Final | TokenKind::Rethrow | TokenKind::Case | TokenKind::Default
        );
        // BoxLang reads `include(` as a call to a function named `include`, not as the statement.
        let is_call = keyword == TokenKind::Include && self.kind(1) == Some(TokenKind::LeftParen);
        assigns
            || is_call
            || (!takes_operand
                && matches!(
                    self.kind(1),
                    Some(TokenKind::PlusPlus | TokenKind::MinusMinus | TokenKind::Dot | TokenKind::LeftBracket)
                ))
    }

    fn declared_name(&mut self) -> ParseResult<String> {
        if self.name_at(0) { Ok(self.advance_lexeme().unwrap()) } else { Err(self.error_expected(TokenKind::Identifier)) }
    }

    fn peek_line(&self) -> u32 {
        self.tokens.get(self.pos).map(|t| t.span.line).unwrap_or(0)
    }

    /// Span of the token under the cursor. Falls back to a zero-length span at
    /// end of source when no token is available (EOF). For EOF, the position
    /// is one past the end of the last token so the caret sits at true
    /// end-of-input rather than re-pointing at the previously-consumed token.
    fn current_span(&self) -> Span {
        self.tokens.get(self.pos).map(|token| token.span)
            .unwrap_or_else(|| Span::at(self.source, self.source.len(), self.source.len()))
    }

    fn span_since(&self, start: usize) -> Span {
        let mut span = self.tokens.get(start).map(|token| token.span)
            .unwrap_or_else(|| self.current_span());
        if self.pos > start {
            if let Some(last) = self.tokens.get(self.pos.saturating_sub(1)) { span.end = last.span.end; }
        }
        span
    }

    fn span_from(&self, mut span: Span) -> Span {
        if let Some(last) = self.tokens.get(self.pos.saturating_sub(1)) { span.end = last.span.end; }
        span
    }

    fn peek_is(&self, kind: TokenKind) -> bool {
        self.peek_kind() == Some(kind)
    }

    fn advance(&mut self) -> Option<TokenKind> {
        let kind = self.tokens.get(self.pos).map(|t| t.kind);
        self.pos += 1;
        kind
    }

    fn advance_lexeme(&mut self) -> Option<String> {
        let lexeme = self
            .tokens
            .get(self.pos)
            .map(|t| self.source[t.span.start..t.span.end].to_string());
        self.pos += 1;
        lexeme
    }

    /// Build a parse error at the current token's span.
    fn error_current(&self, message: impl Into<String>) -> ParseError {
        let span = self.current_span();
        ParseError::new(self.filename, span, message).with_source(self.source)
    }

    /// Build a parse error describing "expected X, found Y" at the current
    /// token. Uses `TokenKind`'s human-readable `Display`, not Rust Debug.
    fn error_expected(&self, expected: TokenKind) -> ParseError {
        let found_kind = self.peek_kind();
        let found_desc = match found_kind {
            Some(k) => k.to_string(),
            None => "end of input".to_string(),
        };
        let span = self.current_span();
        ParseError::new(
            self.filename,
            span,
            format!("expected {}, found {}", expected, found_desc),
        )
        .with_source(self.source)
    }

    fn binary_operator_lexeme(&self, kind: TokenKind, raw: &str) -> String {
        match kind {
            TokenKind::PipePipe => "||".to_string(),
            TokenKind::AmpAmp => "&&".to_string(),
            TokenKind::EqualEqual => "==".to_string(),
            TokenKind::EqualEqualEqual => "===".to_string(),
            TokenKind::BangEqual => "!=".to_string(),
            TokenKind::BangEqualEqual => "!==".to_string(),
            TokenKind::Less => "<".to_string(),
            TokenKind::Greater => ">".to_string(),
            TokenKind::LessEqual => "<=".to_string(),
            TokenKind::GreaterEqual => ">=".to_string(),
            TokenKind::Contains => "contains".to_string(),
            TokenKind::InstanceOf => "instanceof".to_string(),
            TokenKind::CastAs => "castas".to_string(),
            TokenKind::Xor => "xor".to_string(),
            TokenKind::Eqv => "eqv".to_string(),
            TokenKind::Identifier if raw.eq_ignore_ascii_case("mod") => "%".to_string(),
            _ => raw.to_string(),
        }
    }

    // `mod` is only an operator between operands, so it stays usable as an identifier.
    fn is_mod_operator(&self) -> bool {
        self.token_text_lower(0).as_deref() == Some("mod")
            && !matches!(self.kind(1), Some(TokenKind::Equal) | Some(TokenKind::Dot) | Some(TokenKind::LeftParen))
    }

    fn token_text_lower(&self, offset: usize) -> Option<String> {
        self.tokens
            .get(self.pos + offset)
            .map(|t| self.source[t.span.start..t.span.end].to_ascii_lowercase())
    }

    fn phrase_operator(&self) -> Option<(u8, String, usize)> {
        let current = self.peek_kind()?;
        let current_text = self.token_text_lower(0)?;
        match current {
            TokenKind::Not => {
                if matches!(self.kind(1), Some(TokenKind::Contains)) {
                    Some((3, "not contains".to_string(), 2))
                } else {
                    None
                }
            }
            TokenKind::Identifier if current_text == "does" => {
                if matches!(self.kind(1), Some(TokenKind::Not))
                    && matches!(self.kind(2), Some(TokenKind::Contains) | Some(TokenKind::Identifier))
                    && self.token_text_lower(2).as_deref().is_some_and(|t| t == "contain" || t == "contains")
                {
                    Some((3, "not contains".to_string(), 3))
                } else {
                    None
                }
            }
            TokenKind::Identifier if current_text == "less" || current_text == "greater" => {
                if self.token_text_lower(1).as_deref() != Some("than") {
                    return None;
                }
                let base_op = if current_text == "less" { "<" } else { ">" };
                if self.token_text_lower(2).as_deref() == Some("or")
                    && matches!(self.kind(3), Some(TokenKind::EqualEqual))
                    && self.token_text_lower(3).as_deref().is_some_and(|t| t == "eq" || t == "equal" || t == "is")
                    && self.token_text_lower(4).as_deref() == Some("to")
                {
                    Some((3, format!("{base_op}="), 5))
                } else {
                    Some((3, base_op.to_string(), 2))
                }
            }
            TokenKind::EqualEqual if current_text == "is" => {
                if matches!(self.kind(1), Some(TokenKind::Not)) {
                    Some((3, "!=".to_string(), 2))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn advance_line(&mut self) -> u32 {
        let line = self.peek_line();
        self.pos += 1;
        line
    }

    fn expect(&mut self, kind: TokenKind) -> ParseResult<()> {
        if self.peek_kind() == Some(kind) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.error_expected(kind))
        }
    }

    fn expect_get(&mut self, kind: TokenKind) -> ParseResult<String> {
        if self.peek_kind() == Some(kind) {
            let lexeme = self.peek_lexeme().unwrap_or("").to_string();
            self.pos += 1;
            Ok(lexeme)
        } else {
            Err(self.error_expected(kind))
        }
    }

    fn parse_program(&mut self) -> Result<Vec<Statement>> {
        let mut stmts = Vec::new();
        while self.peek_kind().is_some() {
            let start = self.pos;
            match self.parse_statement() {
                Ok(statement) => stmts.push(statement),
                Err(error) => self.recover_statement(error, start, false)?,
            }
        }
        Ok(stmts)
    }

    fn record_issue(&mut self, error: anyhow::Error) -> Result<()> {
        if self.issues.is_none() { return Err(error); }
        let issue = error.downcast_ref::<ParseError>().cloned()
            .unwrap_or_else(|| self.error_current(error.to_string()));
        self.issues.as_mut().unwrap().push(issue);
        Ok(())
    }

    fn recover_statement(&mut self, error: anyhow::Error, start: usize, in_block: bool) -> Result<()> {
        self.record_issue(error)?;
        // Rescan the failed statement so consumed delimiters cannot steal the enclosing brace.
        self.pos = start;
        let mut braces = 0usize;
        let mut parens = 0usize;
        let mut brackets = 0usize;
        while let Some(kind) = self.peek_kind() {
            if braces == 0 && kind == TokenKind::RightBrace {
                if !in_block { self.pos += 1; }
                break;
            }
            if braces == 0 && parens == 0 && brackets == 0 {
                if kind == TokenKind::Semicolon { self.pos += 1; break; }
                if self.pos > start && matches!(kind, TokenKind::Function | TokenKind::Class | TokenKind::Var | TokenKind::Return) { break; }
            }
            match kind {
                TokenKind::LeftBrace => braces += 1,
                TokenKind::RightBrace => braces = braces.saturating_sub(1),
                TokenKind::LeftParen => parens += 1,
                TokenKind::RightParen => parens = parens.saturating_sub(1),
                TokenKind::LeftBracket => brackets += 1,
                TokenKind::RightBracket => brackets = brackets.saturating_sub(1),
                _ => {},
            }
            self.pos += 1;
        }
        Ok(())
    }

    fn parse_statement(&mut self) -> Result<Statement> {
        let start = self.pos;
        let unclosed = self.unclosed_blocks;
        let mut statement = self.parse_statement_inner()?;
        let mut span = self.span_since(start);
        statement.incomplete = self.unclosed_blocks > unclosed;
        if statement.incomplete {
            span.end = self.source.len();
            if let Some(body) = statement.body_span.as_mut() { body.end = self.source.len(); }
        }
        Ok(statement.with_span(span))
    }

    fn parse_statement_inner(&mut self) -> Result<Statement> {
        let line = self.peek_line();

        let bare_abort = self.peek_lexeme().is_some_and(|name| name.eq_ignore_ascii_case("abort"))
            && (self.kind(1) == Some(TokenKind::Semicolon)
                || self.tokens.get(self.pos + 1).is_some_and(|token| { let name = &self.source[token.span.start..token.span.end]; name.eq_ignore_ascii_case("type") || name.eq_ignore_ascii_case("showerror") }));
        if bare_abort || self.is_script_component_start() || (self.peek_lexeme().is_some_and(|name| name.eq_ignore_ascii_case("bx")) && self.kind(1) == Some(TokenKind::Colon)) {
            return self.parse_component_statement(line);
        }
        if self.kind(1) == Some(TokenKind::Colon)
            && matches!(self.kind(2), Some(TokenKind::For) | Some(TokenKind::While) | Some(TokenKind::Do))
            && self.peek_kind() == Some(TokenKind::Identifier)
        {
            let label = self.advance_lexeme().unwrap_or_default();
            self.pos += 1; // :
            let body = self.parse_statement()?;
            return Ok(Statement::new(StatementKind::Labeled { label, body: vec![body] }, line));
        }
        if self.statement_starts_with_name() {
            let expr = self.parse_expression()?;
            if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
            return Ok(Statement::new(StatementKind::Expression(expr), line));
        }
        match self.peek_kind() {
            Some(TokenKind::Semicolon) => {
                self.pos += 1;
                Ok(Statement::new(StatementKind::Block(Vec::new()), line))
            }
            Some(TokenKind::Import) => self.parse_import(line),
            Some(TokenKind::Class) | Some(TokenKind::Abstract) | Some(TokenKind::Final) | Some(TokenKind::At)
                if self.is_class_decl() =>
            {
                self.parse_class(line)
            }
            Some(TokenKind::Identifier | TokenKind::Abstract | TokenKind::Final) if self.is_cf_component_start() => self.parse_class(line),
            Some(TokenKind::Interface) => self.parse_interface(line),
            Some(TokenKind::Function) | Some(TokenKind::At) | Some(TokenKind::Identifier)
            | Some(TokenKind::Public) | Some(TokenKind::Private)
            | Some(TokenKind::Remote) | Some(TokenKind::Package)
            | Some(TokenKind::Static) | Some(TokenKind::Abstract) | Some(TokenKind::Final)
                if self.is_function_decl() =>
            {
                self.parse_function_decl(line)
            }
            Some(TokenKind::Final) if self.is_name(1) && self.kind(2) == Some(TokenKind::Equal) => {
                self.pos += 1;
                let name = self.expect_name()?;
                self.expect(TokenKind::Equal)?;
                let value = self.parse_expression()?;
                if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
                Ok(Statement::new(StatementKind::FinalDecl { name, value }, line))
            }
            Some(TokenKind::For) => self.parse_for(line),
            Some(TokenKind::While) => self.parse_while(line),
            Some(TokenKind::Do) => self.parse_do_while(line),
            Some(TokenKind::If) => self.parse_if(line),
            Some(TokenKind::Try) => self.parse_try(line),
            Some(TokenKind::Return) => self.parse_return(line),
            Some(TokenKind::Throw) => self.parse_throw(line),
            Some(TokenKind::Rethrow) => self.parse_rethrow(line),
            Some(TokenKind::Assert) if !self.cfml => self.parse_assert(line),
            Some(TokenKind::Param) if matches!(self.kind(1), Some(TokenKind::Identifier | TokenKind::Static)) => self.parse_param(line),
            Some(TokenKind::Include) => self.parse_include(line),
            Some(TokenKind::Not) => self.parse_not_stmt(line),
            Some(TokenKind::Continue) => self.parse_continue(line),
            Some(TokenKind::Break) => self.parse_break(line),
            Some(TokenKind::Switch) => self.parse_switch(line),
            Some(TokenKind::Var) => self.parse_var_decl(line),
            Some(TokenKind::LeftBrace) | Some(TokenKind::LeftBracket)
                if self.is_destructure_assignment() =>
            {
                return self.parse_destructure_assignment(line);
            }
            Some(TokenKind::LeftBrace) if self.bare_block_ahead() => {
                self.pos += 1; // {
                let body = self.parse_block()?;
                Ok(Statement::new(StatementKind::Block(body), line))
            }
            Some(_) => {
                let expr = self.parse_expression()?;
                // Consume optional semicolon
                if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
                Ok(Statement::new(StatementKind::Expression(expr), line))
            }
            None => return Err(self.error_current("unexpected end of input").into()),
        }
    }

    fn declaration_start(&self) -> usize {
        let mut i = self.pos;
        while self.tokens.get(i).is_some_and(|t| t.kind == TokenKind::At) {
            i += 2; // @ and annotation name
            if self.tokens.get(i).is_some_and(|t| t.kind == TokenKind::LeftParen) {
                let mut depth = 0;
                while let Some(token) = self.tokens.get(i) {
                    i += 1;
                    match token.kind {
                        TokenKind::LeftParen => depth += 1,
                        TokenKind::RightParen => {
                            depth -= 1;
                            if depth == 0 { break; }
                        }
                        _ => (),
                    }
                }
            }
            while self.tokens.get(i).is_some_and(|t| t.kind == TokenKind::Semicolon) { i += 1; }
        }
        i
    }

    fn parse_attributes(&mut self) -> Result<Vec<Attribute>> {
        let mut attributes = Vec::new();
        while self.peek_is(TokenKind::At) {
            self.pos += 1;
            let name = self.expect_name()?;
            let args = if self.peek_is(TokenKind::LeftParen) {
                self.pos += 1;
                let args = self.parse_args()?;
                self.expect(TokenKind::RightParen)?;
                args
            } else {
                vec![]
            };
            attributes.push(Attribute { name, args });
            while self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        }
        Ok(attributes)
    }

    fn is_function_decl(&self) -> bool {
        let mut i = self.declaration_start();
        while i < self.tokens.len() {
            match self.tokens[i].kind {
                TokenKind::At | TokenKind::Public | TokenKind::Private | TokenKind::Remote
                | TokenKind::Package | TokenKind::Static | TokenKind::Abstract | TokenKind::Final => {
                    i += 1;
                    continue;
                }
                TokenKind::Function => return true,
                TokenKind::Identifier => {
                    i += 1;
                    // A dotted type: `testbox.system.TestResult function f()`.
                    while self.tokens.get(i).is_some_and(|t| t.kind == TokenKind::Dot)
                        && self.tokens.get(i + 1).is_some_and(|t| t.kind == TokenKind::Identifier) { i += 2; }
                    if i < self.tokens.len() && matches!(
                        self.tokens[i].kind, TokenKind::Function | TokenKind::Identifier
                    ) {
                        // Handle "returnType function" or "Public returnType function" patterns
                        if self.tokens[i].kind == TokenKind::Function {
                            return true;
                        }
                        // If it's another identifier, skip and continue (skip type name)
                        continue;
                    }
                    return false;
                }
                _ => return false,
            }
        }
        false
    }

    fn is_class_decl(&self) -> bool {
        let mut i = self.declaration_start();
        while i < self.tokens.len() {
            match self.tokens[i].kind {
                TokenKind::Abstract | TokenKind::Final => {
                    i += 1;
                    continue;
                }
                TokenKind::Class => return true,
                _ => return false,
            }
        }
        false
    }

    // ---- Statement parsers ----

    /// `lock name="a" { ... }`, `thread name="t" { ... }` and `transaction { ... }`: a component name followed by
    /// an attribute or a body, so plain variables named `lock` or `thread` still work.
    fn is_script_component_start(&self) -> bool {
        self.kind(0) == Some(TokenKind::Identifier)
            && self.token_text_lower(0).as_deref().is_some_and(|name| name == "lock" || name == "thread" || name == "transaction")
            && (self.kind(1) == Some(TokenKind::LeftBrace)
                || (self.kind(1) == Some(TokenKind::Identifier) && self.kind(2) == Some(TokenKind::Equal)))
    }

    fn parse_component_statement(&mut self, line: u32) -> Result<Statement> {
        let name = self.expect_get(TokenKind::Identifier)?;
        let name = if name.eq_ignore_ascii_case("bx") {
            self.expect(TokenKind::Colon)?;
            // The name may be a keyword, as in `bx:param name="x" default="";`.
            if self.name_at(0) { self.advance_lexeme().unwrap_or_default() } else { self.expect_get(TokenKind::Identifier)? }
        } else { name };
        let mut attributes = Vec::new();
        // An attribute name may be a keyword (`class="Job"`) when a value follows it.
        while self.peek_is(TokenKind::Identifier)
            || (self.kind(1) == Some(TokenKind::Equal) && self.peek_lexeme().is_some_and(|word| word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')))
        {
            let key = self.advance_lexeme().unwrap();
            let value = if self.peek_is(TokenKind::Equal) { self.pos += 1; self.parse_expression()? } else { Expression::new(ExpressionKind::Literal(Literal::Boolean(true)),line) };
            attributes.push((Expression::new(ExpressionKind::Literal(Literal::String(vec![StringPart::Text(key)])),line),value));
        }
        let body = if self.peek_is(TokenKind::LeftBrace) { self.pos += 1; Some(self.parse_block()?) } else { self.expect(TokenKind::Semicolon)?; None };
        template::component_statement(&name, attributes, body, line)
    }

    fn parse_import(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // import
        let mut path = String::new();
        // Optional prefix (js:, java:, rust:)
        if self.kind(0) == Some(TokenKind::Identifier) && self.kind(1) == Some(TokenKind::Colon) {
            path.push_str(&self.advance_lexeme().unwrap_or_default());
            path.push(':');
            self.pos += 1; // colon
        }
        // Dotted path, optionally module-qualified: `models.Counter@module`
        loop {
            path.push_str(&self.expect_get(TokenKind::Identifier)?);
            if self.peek_is(TokenKind::Dot) {
                path.push('.');
                self.pos += 1;
                if self.peek_is(TokenKind::Star) {
                    self.pos += 1;
                    path.push('*');
                    break;
                }
            } else {
                break;
            }
        }
        if self.peek_is(TokenKind::At) {
            self.pos += 1; // @
            path.push('@');
            path.push_str(&self.expect_get(TokenKind::Identifier)?);
        }
        let alias = if self.peek_is(TokenKind::As) {
            if path.ends_with(".*") { return Err(self.error_current("a package wildcard cannot have an alias").into()); }
            self.pos += 1; // as
            Some(self.expect_get(TokenKind::Identifier)?)
        } else {
            None
        };
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        Ok(Statement::new(StatementKind::Import { path, alias }, line))
    }

    /// Whether the token `offset` ahead is the word `word`, in any case.
    fn is_word(&self, offset: usize, word: &str) -> bool {
        self.tokens.get(self.pos + offset).is_some_and(|t| self.source[t.span.start..t.span.end].eq_ignore_ascii_case(word))
    }

    /// In CFML, whether a class starts here: `component {`, `component extends="Base" {` or the same after `abstract`
    /// or `final`. A variable named `component` is not one.
    fn is_cf_component_start(&self) -> bool {
        if !self.cfml { return false; }
        let at = self.tokens.get(self.pos..).unwrap_or_default().iter()
            .take_while(|t| matches!(t.kind, TokenKind::Abstract | TokenKind::Final)).count();
        self.is_word(at, "component")
            && (self.kind(at + 1) == Some(TokenKind::LeftBrace) || self.name_at(at + 1))
    }

    fn parse_class(&mut self, line: u32) -> Result<Statement> {
        let mut attributes = self.parse_attributes()?;
        let mut modifiers = crate::ast::ClassModifiers::default();
        while matches!(self.peek_kind(), Some(TokenKind::Abstract) | Some(TokenKind::Final)) {
            match self.peek_kind() {
                Some(TokenKind::Abstract) => modifiers.is_abstract = true,
                Some(TokenKind::Final) => modifiers.is_final = true,
                _ => {}
            }
            self.pos += 1;
        }
        if self.cfml && self.is_word(0, "component") { self.pos += 1; } else { self.expect(TokenKind::Class)?; }
        let name = if self.peek_is(TokenKind::Identifier)
            && !matches!(self.kind(1), Some(TokenKind::Equal | TokenKind::Colon))
            && !self.peek_lexeme().is_some_and(|s| s.eq_ignore_ascii_case("boxBif") || s.eq_ignore_ascii_case("boxMember"))
        {
            self.advance_lexeme().unwrap_or_default()
        } else {
            String::new()
        };
        let mut extends = None;
        // BoxLang generates property accessors unless `accessors=false`.
        let mut accessors = true;
        let mut implements = Vec::new();

        while matches!(self.peek_kind(),
            Some(TokenKind::Extends) | Some(TokenKind::Accessors) | Some(TokenKind::Implements)
            | Some(TokenKind::Identifier)
        ) {
            let attr_name = self.advance_lexeme().unwrap_or_default();
            let value = if matches!(self.peek_kind(), Some(TokenKind::Equal | TokenKind::Colon)) {
                self.pos += 1;
                Some(self.parse_expression()?)
            } else { None };
            let text = value.as_ref().and_then(|v| match &v.kind {
                ExpressionKind::Literal(Literal::String(parts)) => parts.iter().map(|part| {
                    match part { StringPart::Text(text) => Some(text.as_str()), _ => None }
                }).collect::<Option<String>>(),
                ExpressionKind::Literal(Literal::Boolean(value)) => Some(value.to_string()),
                // BoxLang annotation values may be a bare fqn: `class extends=Base implements=models.Y`.
                ExpressionKind::Identifier(_) | ExpressionKind::MemberAccess { .. } => v.dotted_name(),
                _ => None,
            });
            match attr_name.to_ascii_lowercase().as_str() {
                "extends" => extends = Some(text.ok_or_else(|| self.error_current("extends requires a string"))?),
                "accessors" => accessors = text.as_deref().unwrap_or("true").eq_ignore_ascii_case("true"),
                "implements" => implements = text.ok_or_else(|| self.error_current("implements requires a string"))?.split(',').map(|s| s.trim().to_string()).collect(),
                _ => attributes.push(Attribute { name: attr_name, args: value.into_iter().map(|value| Argument { name: None, value }).collect() }),
            }
        }

        let body_start = self.pos;
        self.expect(TokenKind::LeftBrace)?;
        let mut members = Vec::new();
        while !self.peek_is(TokenKind::RightBrace) && self.peek_kind().is_some() {
            let start = self.pos;
            let member = if self.peek_is(TokenKind::Static) && self.kind(1) == Some(TokenKind::LeftBrace) {
                let line = self.peek_line();
                self.pos += 2;
                self.parse_block().map(|body| ClassMember::Statement(
                    Statement::new(StatementKind::StaticInitializer(body), line).with_span(self.span_since(start))
                ))
            } else if self.peek_is(TokenKind::Property) {
                self.parse_property().map(ClassMember::Property)
            } else {
                self.parse_statement().map(ClassMember::Statement)
            };
            match member {
                Ok(member) => members.push(member),
                Err(error) => self.recover_statement(error, start, true)?,
            }
        }
        self.close_block()?;
        let mut statement = Statement::new(
            StatementKind::ClassDecl { name, attributes, modifiers, extends, accessors, implements, members },
            line,
        );
        statement.body_span = Some(self.span_since(body_start));
        Ok(statement)
    }

    fn parse_property(&mut self) -> Result<PropertyDeclaration> {
        let start = self.pos;
        self.expect(TokenKind::Property)?;
        let mut annotations = Vec::new();
        while matches!(self.peek_kind(), Some(TokenKind::Identifier | TokenKind::Default | TokenKind::Required)) {
            let annotation_start = self.pos;
            let mut key = self.advance_lexeme().unwrap();
            while self.peek_is(TokenKind::Dot) {
                self.pos += 1;
                key.push('.');
                key.push_str(&self.expect_get(TokenKind::Identifier)?);
            }
            let key_span = self.span_since(annotation_start);
            let value = if self.peek_is(TokenKind::Equal) {
                self.pos += 1;
                Some(self.parse_expression()?)
            } else { None };
            annotations.push(PropertyAnnotation { key, key_span, value, span: self.span_since(annotation_start) });
        }
        let name = if let Some(annotation) = annotations.iter().find(|annotation| annotation.key.eq_ignore_ascii_case("name") && annotation.value.is_some()) {
            match &annotation.value.as_ref().unwrap().kind {
                ExpressionKind::Literal(Literal::String(parts)) => parts.iter().map(|part| match part {
                    StringPart::Text(text) => Some(text.as_str()), _ => None,
                }).collect::<Option<String>>(),
                _ => None,
            }
        } else {
            annotations.iter().rev().find(|annotation| annotation.value.is_none()).map(|annotation| annotation.key.clone())
        }.filter(|name| !name.is_empty()).ok_or_else(|| self.error_current("property requires a nonempty literal name"))?;
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        Ok(PropertyDeclaration { name, annotations, span: self.span_since(start) })
    }

    fn parse_interface(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // interface
        let name = if self.peek_is(TokenKind::Identifier) {
            self.advance_lexeme().unwrap_or_default()
        } else {
            String::new()
        };
        let mut extends = Vec::new();
        if self.peek_is(TokenKind::Extends) {
            self.pos += 1;
            self.expect(TokenKind::Equal)?;
            let parent = self.parse_expression()?;
            let names = match &parent.kind {
                ExpressionKind::Literal(Literal::String(parts)) => parts.iter().map(|part| match part {
                    StringPart::Text(text) => Some(text.as_str()), _ => None,
                }).collect::<Option<String>>(),
                _ => parent.dotted_name(),
            }.ok_or_else(|| self.error_current("interface extends requires interface names"))?;
            for name in names.split(',').map(str::trim) {
                if name.is_empty() { return Err(self.error_current("empty parent interface name").into()); }
                extends.push(name.to_owned());
            }
        }
        self.expect(TokenKind::LeftBrace)?;
        let members = self.parse_block_with(Self::parse_interface_member)?;
        Ok(Statement::new(StatementKind::InterfaceDecl { name, extends, members }, line))
    }

    /// An explicit interface default is a concrete method, not an abstract signature.
    fn parse_interface_member(&mut self) -> Result<Statement> {
        if !self.peek_is(TokenKind::Default) { return self.parse_statement(); }
        let start = self.pos;
        let line = self.peek_line();
        self.pos += 1;
        let method = self.parse_function_decl(line)?;
        if !matches!(method.kind, StatementKind::FunctionDecl { body: FunctionBody::Block(_), .. }) {
            return Err(self.error_current("default interface method requires a body").into());
        }
        Ok(method.with_span(self.span_since(start)))
    }

    fn parse_function_decl(&mut self, line: u32) -> Result<Statement> {
        let attributes = self.parse_attributes()?;
        let mut modifiers = crate::ast::FunctionModifiers::default();
        loop {
            match self.peek_kind() {
                Some(TokenKind::Public) | Some(TokenKind::Private)
                | Some(TokenKind::Remote) | Some(TokenKind::Package) => {
                    modifiers.access = Some(self.advance_lexeme().unwrap_or_default());
                }
                Some(TokenKind::Static) => {
                    modifiers.is_static = true;
                    self.pos += 1;
                }
                Some(TokenKind::Abstract) => {
                    modifiers.is_abstract = true;
                    self.pos += 1;
                }
                Some(TokenKind::Final) => {
                    modifiers.is_final = true;
                    self.pos += 1;
                }
                _ => break,
            }
        }

        let type_len = if self.peek_is(TokenKind::Identifier) { self.dotted_len(0) } else { 0 };
        let return_type = if type_len > 0 && self.kind(type_len) == Some(TokenKind::Function) {
            Some((0..type_len).map(|_| self.advance_lexeme().unwrap_or_default()).collect::<String>())
        } else {
            None
        };

        self.expect(TokenKind::Function)?;
        let name = self.declared_name()?;
        self.expect(TokenKind::LeftParen)?;
        let params = self.parse_params()?;
        self.expect(TokenKind::RightParen)?;
        modifiers.return_type = return_type.clone();
        // `function f() hint="..." output=false { ... }`: annotations between the parameters and the body.
        while self.peek_is(TokenKind::Identifier) && self.kind(1) == Some(TokenKind::Equal) {
            let annotation = self.advance_lexeme().unwrap_or_default();
            self.pos += 1; // =
            let value = self.parse_expression()?;
            modifiers.annotations.push((annotation, Self::annotation_text(&value)));
        }

        let body_start = self.pos;
        let body = if self.peek_is(TokenKind::LeftBrace) {
            self.pos += 1; // {
            FunctionBody::Block(self.parse_block()?)
        } else if self.peek_is(TokenKind::Semicolon) {
            self.pos += 1;
            FunctionBody::Abstract
        } else {
            FunctionBody::Abstract
        };

        let body_span = if matches!(body, FunctionBody::Block(_)) { Some(self.span_since(body_start)) } else { None };
        let mut statement = Statement::new(
            StatementKind::FunctionDecl { name, attributes, modifiers, return_type, params, body },
            line,
        );
        statement.body_span = body_span;
        Ok(statement)
    }

    /// The text of an annotation value: a string without its quotes, a number or a boolean as it prints.
    /// Any other expression is kept as `null`, since an annotation is a literal.
    fn annotation_text(value: &Expression) -> String {
        match &value.kind {
            ExpressionKind::Literal(Literal::String(parts)) => parts.iter().map(|part| match part {
                StringPart::Text(text) => text.clone(),
                _ => String::new(),
            }).collect(),
            ExpressionKind::Literal(Literal::Number(number)) => if number.fract() == 0.0 { format!("{}", *number as i64) } else { number.to_string() },
            ExpressionKind::Literal(Literal::Boolean(flag)) => flag.to_string(),
            _ => "null".to_string(),
        }
    }

    /// How many tokens the dotted name at `offset` ahead takes: 1 for `a`, 3 for `a.b`, 5 for `a.b.c`.
    fn dotted_len(&self, offset: usize) -> usize {
        let mut len = 1;
        while self.kind(offset + len) == Some(TokenKind::Dot) && self.name_at(offset + len + 1) { len += 2; }
        len
    }

    /// Consumes an optional parameter type and returns its spelling.
    ///
    /// A type is one name or a dotted path such as `testbox.system.TestResult`, and only counts as a type when
    /// another name follows it (the parameter's own name). Returns `None` without consuming anything otherwise.
    fn parse_param_type(&mut self) -> Option<String> {
        if !matches!(self.peek_kind(), Some(TokenKind::Identifier | TokenKind::Function)) { return None; }
        let len = self.dotted_len(0);
        if !self.name_at(len) { return None; }
        let mut type_name = String::new();
        for _ in 0..len { type_name.push_str(&self.advance_lexeme().unwrap_or_default()); }
        Some(type_name)
    }

    /// Parses parameter declarations, returning an error for malformed names or defaults.
    fn parse_params(&mut self) -> Result<Vec<FunctionParam>> {
        let mut params = Vec::new();
        if self.peek_is(TokenKind::RightParen) {
            return Ok(params);
        }
        loop {
            // `required` is the modifier unless it is the parameter's own name: `function f( required = 1 )`.
            let required = self.peek_is(TokenKind::Required)
                && !matches!(self.kind(1), Some(TokenKind::Equal | TokenKind::Comma | TokenKind::RightParen));
            if required { self.pos += 1; }
            let type_name = self.parse_param_type();
            if self.kind(0).is_some_and(|kind| matches!(kind, TokenKind::True | TokenKind::False | TokenKind::Null)) {
                return Err(self.error_expected(TokenKind::Identifier).into());
            }
            let name = self.declared_name()?;
            let default_value = if self.peek_is(TokenKind::Equal) {
                self.pos += 1; // =
                Some(self.parse_expression()?)
            } else {
                None
            };
            params.push(FunctionParam { name, type_name, required, default_value });
            if self.peek_is(TokenKind::Comma) {
                self.pos += 1;
                if self.peek_is(TokenKind::RightParen) { break; }
            } else if self.cfml && self.name_at(0) {
                // CFML engines accept a missing comma between parameters.
            } else { break; }
        }
        Ok(params)
    }

    /// In CFML, consumes a quoted argument name and its `=` or `:`, as in `f( "key" = value )`, and returns the name.
    ///
    /// Returns `None` without consuming anything outside CFML, when no separator follows the string, or when the
    /// string has interpolation.
    fn quoted_argument_name(&mut self) -> Option<String> {
        if !self.cfml || self.kind(0) != Some(TokenKind::String) { return None; }
        if !matches!(self.kind(1), Some(TokenKind::Equal | TokenKind::Colon)) { return None; }
        let start = self.pos;
        let name = match self.parse_primary().ok()?.kind {
            ExpressionKind::Literal(Literal::String(parts)) => match parts.as_slice() {
                [StringPart::Text(text)] => Some(text.clone()),
                [] => Some(String::new()),
                _ => None,
            },
            _ => None,
        };
        match name {
            Some(_) => self.pos += 1, // = or :
            None => self.pos = start,
        }
        name
    }

    /// Parses positional, named and spread arguments up to the closing parenthesis.
    /// Returns an error if an argument expression is malformed.
    fn parse_args(&mut self) -> Result<Vec<Argument>> {
        let mut args = Vec::new();
        if self.peek_is(TokenKind::RightParen) {
            return Ok(args);
        }
        loop {
            if self.peek_is(TokenKind::DotDotDot) {
                self.pos += 1;
                let value = self.parse_expression()?;
                args.push(Argument { name: None, value: Expression::new(
                    ExpressionKind::Spread(Box::new(value)), 0,
                ) });
            } else if let Some(name) = self.quoted_argument_name() {
                let value = self.parse_expression()?;
                args.push(Argument { name: Some(name), value });
            } else if self.is_name(0) && matches!(self.kind(1), Some(TokenKind::Equal | TokenKind::Colon)) {
                let name = self.advance_lexeme().unwrap_or_default();
                self.pos += 1; // named argument separator
                let value = self.parse_expression()?;
                args.push(Argument { name: Some(name), value });
            } else {
                let value = self.parse_expression()?;
                args.push(Argument { name: None, value });
            }
            if self.peek_is(TokenKind::Comma) { self.pos += 1; } else { break; }
        }
        Ok(args)
    }

    fn parse_block(&mut self) -> Result<Vec<Statement>> {
        self.parse_block_with(Self::parse_statement)
    }

    fn parse_block_with(&mut self, parse_item: fn(&mut Self) -> Result<Statement>) -> Result<Vec<Statement>> {
        let mut stmts = Vec::new();
        while !self.peek_is(TokenKind::RightBrace) && self.peek_kind().is_some() {
            let start = self.pos;
            match parse_item(self) {
                Ok(statement) => stmts.push(statement),
                Err(error) => self.recover_statement(error, start, true)?,
            }
        }
        self.close_block()?;
        Ok(stmts)
    }

    fn close_block(&mut self) -> Result<()> {
        if let Err(error) = self.expect(TokenKind::RightBrace) {
            self.record_issue(error.into())?;
            self.unclosed_blocks += 1;
        }
        Ok(())
    }

    fn parse_for(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // for
        self.expect(TokenKind::LeftParen)?;

        // Determine for-in vs for-classic by looking ahead for semicolons vs 'in'
        if self.is_for_in() {
            self.parse_for_in(line)
        } else {
            self.parse_for_classic(line)
        }
    }

    /// In CFML, how many tokens `local.` takes at `offset` ahead (2), as in `for ( local.item in items )`, or 0.
    ///
    /// Every function variable is already in the `local` scope, so the loop variable is the name after it.
    fn local_prefix_len(&self, offset: usize) -> usize {
        let is_local = self.tokens.get(self.pos + offset)
            .is_some_and(|t| self.source[t.span.start..t.span.end].eq_ignore_ascii_case("local"));
        if self.cfml && is_local && self.kind(offset + 1) == Some(TokenKind::Dot) && self.name_at(offset + 2) { 2 } else { 0 }
    }

    fn is_for_in(&self) -> bool {
        let first = usize::from(self.peek_is(TokenKind::Var));
        let first = first + self.local_prefix_len(first);
        self.name_at(first) && (self.kind(first + 1) == Some(TokenKind::In)
            || (self.kind(first + 1) == Some(TokenKind::Comma) && self.name_at(first + 2)
                && self.kind(first + 3) == Some(TokenKind::In)))
    }

    fn parse_for_in(&mut self, line: u32) -> Result<Statement> {
        let saw_var = self.peek_is(TokenKind::Var);
        if saw_var { self.pos += 1; }
        self.pos += self.local_prefix_len(0);

        let item = self.declared_name()?;
        let index = if self.peek_is(TokenKind::Comma) {
            self.pos += 1;
            Some(self.declared_name()?)
        } else {
            None
        };
        self.expect(TokenKind::In)?;
        let collection = self.parse_expression()?;
        self.expect(TokenKind::RightParen)?;
        let body = self.parse_for_body()?;
        Ok(Statement::new(
            StatementKind::ForLoop { item, index, collection, body },
            line,
        ))
    }

    fn parse_for_classic(&mut self, line: u32) -> Result<Statement> {
        // Parse init
        let init = if self.peek_is(TokenKind::Semicolon) {
            None
        } else {
            Some(Box::new(self.parse_for_init()?))
        };
        self.expect(TokenKind::Semicolon)?;

        // Parse condition
        let condition = if self.peek_is(TokenKind::Semicolon) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect(TokenKind::Semicolon)?;

        // Parse update
        let update = if self.peek_is(TokenKind::RightParen) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect(TokenKind::RightParen)?;
        let body = self.parse_for_body()?;
        Ok(Statement::new(
            StatementKind::ForClassic { init, condition, update, body },
            line,
        ))
    }

    fn parse_for_init(&mut self) -> Result<Statement> {
        let start = self.pos;
        if self.peek_is(TokenKind::Var) {
            let line = self.peek_line();
            self.pos += 1; // var
            let name = self.expect_name()?;
            self.expect(TokenKind::Equal)?;
            let value = self.parse_expression()?;
            return Ok(Statement::new(
                StatementKind::VariableDecl { name, value },
                line,
            ).with_span(self.span_since(start)));
        }
        // Assignment or expression (don't consume trailing semicolon)
        let expr = self.parse_expression()?;
        Ok(Statement::new(StatementKind::Expression(expr), self.peek_line()).with_span(self.span_since(start)))
    }

    fn parse_for_body(&mut self) -> Result<Vec<Statement>> {
        if self.peek_is(TokenKind::LeftBrace) {
            self.pos += 1; // {
            self.parse_block()
        } else {
            Ok(vec![self.parse_statement()?])
        }
    }

    fn parse_while(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // while
        self.expect(TokenKind::LeftParen)?;
        let condition = self.parse_expression()?;
        self.expect(TokenKind::RightParen)?;
        let body = if self.peek_is(TokenKind::LeftBrace) {
            self.pos += 1;
            self.parse_block()?
        } else {
            vec![self.parse_statement()?]
        };
        Ok(Statement::new(StatementKind::WhileLoop { condition, body }, line))
    }

    fn parse_do_while(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // do
        let body = if self.peek_is(TokenKind::LeftBrace) {
            self.pos += 1;
            self.parse_block()?
        } else {
            vec![self.parse_statement()?]
        };
        self.expect(TokenKind::While)?;
        self.expect(TokenKind::LeftParen)?;
        let condition = self.parse_expression()?;
        self.expect(TokenKind::RightParen)?;
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        Ok(Statement::new(StatementKind::DoWhile { body, condition }, line))
    }

    fn parse_if(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // if
        self.expect(TokenKind::LeftParen)?;
        let condition = self.parse_expression()?;
        self.expect(TokenKind::RightParen)?;
        let then_branch = if self.peek_is(TokenKind::LeftBrace) {
            self.pos += 1;
            self.parse_block()?
        } else {
            vec![self.parse_statement_no_if()?]
        };
        let else_branch = if self.peek_is(TokenKind::Else) {
            self.pos += 1; // else
            if self.peek_is(TokenKind::If) {
                Some(vec![self.parse_if(line)?])
            } else if self.peek_is(TokenKind::LeftBrace) {
                self.pos += 1;
                Some(self.parse_block()?)
            } else {
                Some(vec![self.parse_statement()?])
            }
        } else {
            None
        };
        Ok(Statement::new(StatementKind::If { condition, then_branch, else_branch }, line))
    }

    fn parse_statement_no_if(&mut self) -> Result<Statement> {
        if self.peek_is(TokenKind::If) {
            return Err(self.error_current("unexpected 'if' in single-statement context").into());
        }
        self.parse_statement()
    }

    fn parse_try(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // try
        self.expect(TokenKind::LeftBrace)?;
        let try_branch = self.parse_block()?;
        let mut catches = Vec::new();
        while self.peek_is(TokenKind::Catch) {
            self.pos += 1; // catch
            self.expect(TokenKind::LeftParen)?;
            let mut types = Vec::new();
            if self.kind(1) != Some(TokenKind::RightParen) {
                loop {
                    let ty = if self.peek_is(TokenKind::String) {
                        let value = self.parse_primary()?;
                        let ExpressionKind::Literal(Literal::String(parts)) = value.kind else { unreachable!() };
                        let mut name = String::new();
                        for part in parts { match part { StringPart::Text(s) => name.push_str(&s), _ => return Err(self.error_current("Dynamic catch type is unsupported").into()) } }
                        name
                    } else {
                        let mut name = self.declared_name()?;
                        while self.peek_is(TokenKind::Dot) { self.pos += 1; name.push('.'); name.push_str(&self.declared_name()?); }
                        name
                    };
                    types.push(ty);
                    if self.peek_lexeme() != Some("|") { break; }
                    self.pos += 1;
                }
            }
            let exception_var = self.declared_name()?;
            self.expect(TokenKind::RightParen)?;
            self.expect(TokenKind::LeftBrace)?;
            let body = self.parse_block()?;
            catches.push(CatchBlock { types, exception_var, body });
        }
        let finally_branch = if self.peek_is(TokenKind::Finally) {
            self.pos += 1; // finally
            self.expect(TokenKind::LeftBrace)?;
            Some(self.parse_block()?)
        } else {
            None
        };
        Ok(Statement::new(StatementKind::TryCatch { try_branch, catches, finally_branch }, line))
    }

    fn parse_return(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // return
        let expr = if self.peek_is(TokenKind::Semicolon) || self.peek_kind().is_none() || self.at_statement_boundary() {
            None
        } else {
            Some(self.parse_expression()?)
        };
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        Ok(Statement::new(StatementKind::Return(expr), line))
    }

    /// Parses a throw statement, returning an error for malformed exception arguments.
    /// The exception of the call form `throw( ... )`, as `__bxThrowCall( { field: value, ... } )`.
    ///
    /// In BoxLang `throw( ... )` with parentheses is the `throw` BIF, so the BIF events see it, while the statement
    /// `throw expression` is not announced. The native call announces the events and returns the struct unchanged.
    fn throw_call(entries: Vec<(Expression, Expression)>, line: u32) -> Expression {
        Expression::new(
            ExpressionKind::FunctionCall {
                base: Box::new(Expression::new(ExpressionKind::Identifier("__bxThrowCall".into()), line)),
                args: vec![Argument { name: None, value: Expression::new(ExpressionKind::Literal(Literal::Struct(entries)), line) }],
            },
            line,
        )
    }

    fn parse_throw(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // throw
        let expr = if self.peek_is(TokenKind::Semicolon) || self.peek_kind().is_none() || self.at_statement_boundary() {
            None
        } else if self.peek_is(TokenKind::LeftParen) && self.is_throw_struct() {
            self.pos += 1; // (
            let mut entries = Vec::new();
            loop {
                let key_name = if self.peek_is(TokenKind::String) {
                    let s = self.advance_lexeme().unwrap_or_default();
                    if s.len() >= 2 { s[1..s.len() - 1].to_string() } else { s }
                } else {
                    self.expect_get(TokenKind::Identifier)?
                };
                if self.peek_is(TokenKind::Colon) {
                    self.pos += 1;
                } else {
                    self.expect(TokenKind::Equal)?;
                }
                let value = self.parse_expression()?;
                let key_expr = Expression::new(
                    ExpressionKind::Literal(Literal::String(vec![StringPart::Text(key_name)])),
                    line,
                );
                entries.push((key_expr, value));
                if self.peek_is(TokenKind::Comma) { self.pos += 1; } else { break; }
            }
            self.expect(TokenKind::RightParen)?;
            Some(Self::throw_call(entries, line))
        } else if self.peek_is(TokenKind::LeftParen) && self.has_positional_throw_arguments() {
            self.pos += 1;
            let args = self.parse_args()?;
            self.expect(TokenKind::RightParen)?;
            let fields = ["message", "type", "detail", "errorCode", "extendedInfo", "cause"];
            if args.len() > fields.len() || args.iter().any(|arg| arg.name.is_some()) {
                return Err(self.error_current("expected positional throw(message, type, detail, errorCode, extendedInfo, object)").into());
            }
            let entries = fields.into_iter().zip(args).map(|(field, arg)| (
                Expression::new(ExpressionKind::Literal(Literal::String(vec![StringPart::Text(field.into())])), line), arg.value
            )).collect();
            Some(Self::throw_call(entries, line))
        } else {
            Some(self.parse_expression()?)
        };
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        Ok(Statement::new(StatementKind::Throw(expr), line))
    }

    fn parse_jump_label(&mut self) -> Option<String> {
        if self.peek_is(TokenKind::Semicolon) || self.at_statement_boundary() {
            return None;
        }
        self.advance_lexeme()
    }

    fn parse_continue(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // continue
        let label = self.parse_jump_label();
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        Ok(Statement::new(StatementKind::Continue(label), line))
    }

    fn parse_break(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // break
        let label = self.parse_jump_label();
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        Ok(Statement::new(StatementKind::Break(label), line))
    }

    fn parse_rethrow(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // rethrow
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        Ok(Statement::new(StatementKind::Rethrow, line))
    }

    fn parse_assert(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // assert
        let condition = self.parse_expression()?;
        let message = if self.peek_is(TokenKind::Colon) {
            self.pos += 1;
            Some(self.parse_expression()?)
        } else {
            None
        };
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        Ok(Statement::new(StatementKind::Assert { condition, message }, line))
    }

    fn parse_param(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // param
        let mut name = if self.peek_is(TokenKind::Static) { self.advance_lexeme().unwrap() } else { self.expect_get(TokenKind::Identifier)? };
        while self.peek_is(TokenKind::Dot) {
            self.pos += 1;
            name.push('.');
            name.push_str(&self.expect_get(TokenKind::Identifier)?);
        }
        let default = if self.peek_is(TokenKind::Equal) {
            self.pos += 1;
            Some(self.parse_expression()?)
        } else {
            None
        };
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        Ok(Statement::new(StatementKind::Param { name, default }, line))
    }

    fn parse_include(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // include
        let expr = self.parse_expression()?;
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        Ok(Statement::new(StatementKind::Include(expr), line))
    }

    fn parse_not_stmt(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // not
        let expr = self.parse_expression()?;
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }
        Ok(Statement::new(StatementKind::Not(expr), line))
    }

    fn parse_switch(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // switch
        self.expect(TokenKind::LeftParen)?;
        let value = self.parse_expression()?;
        self.expect(TokenKind::RightParen)?;
        self.expect(TokenKind::LeftBrace)?;
        let mut cases = Vec::new();
        let mut default_case = None;
        while !self.peek_is(TokenKind::RightBrace) {
            match self.peek_kind() {
                Some(TokenKind::Case) => {
                    self.pos += 1; // case
                    let case_val = self.parse_expression()?;
                    self.expect(TokenKind::Colon)?;
                    let mut body = Vec::new();
                    while !self.peek_is(TokenKind::Case)
                        && !self.peek_is(TokenKind::Default)
                        && !self.peek_is(TokenKind::RightBrace)
                        && self.peek_kind().is_some()
                    {
                        body.push(self.parse_statement()?);
                    }
                    cases.push(SwitchCase { value: case_val, body });
                }
                Some(TokenKind::Default) => {
                    self.pos += 1; // default
                    self.expect(TokenKind::Colon)?;
                    let mut body = Vec::new();
                    while !self.peek_is(TokenKind::Case)
                        && !self.peek_is(TokenKind::Default)
                        && !self.peek_is(TokenKind::RightBrace)
                        && self.peek_kind().is_some()
                    {
                        body.push(self.parse_statement()?);
                    }
                    default_case = Some(body);
                }
                _ => return Err(self.error_current("expected case or default in switch").into()),
            }
        }
        self.pos += 1; // }
        Ok(Statement::new(StatementKind::Switch { value, cases, default_case }, line))
    }

    fn parse_var_decl(&mut self, line: u32) -> Result<Statement> {
        self.pos += 1; // var
        let target = self.parse_assignment_target()?;
        let (op_str, value) = if self.peek_is(TokenKind::Equal) {
            self.pos += 1;
            (None, self.parse_expression()?)
        } else if matches!(self.peek_kind(),
            Some(TokenKind::PlusEqual) | Some(TokenKind::MinusEqual)
            | Some(TokenKind::StarEqual) | Some(TokenKind::SlashEqual)
            | Some(TokenKind::PercentEqual) | Some(TokenKind::AmpEqual)
        ) {
            let op = self.advance_lexeme().unwrap_or_default();
            let bin_op = op[..op.len() - 1].to_string();
            (Some(bin_op), self.parse_expression()?)
        } else {
            return Err(self
                .error_current("expected '=' or compound assignment after var target")
                .into());
        };
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }

        let final_value = if let Some(op) = op_str {
            Expression::new(
                ExpressionKind::Binary {
                    left: Box::new(target_to_expression(&target, line)),
                    operator: op,
                    right: Box::new(value),
                },
                line,
            )
        } else {
            value
        };

        if let AssignmentTarget::Identifier(name) = target {
            Ok(Statement::new(StatementKind::VariableDecl { name, value: final_value }, line))
        } else {
            Err(self.error_current("'var' only supports simple identifiers").into())
        }
    }


    /// A statement that starts with `{` is a block of statements, as in BoxLang, unless it is a struct literal
    /// used as an expression: `{ key: value }`, `{ key = value }` or `{ ...spread }` with no `;` of its own.
    fn bare_block_ahead(&self) -> bool {
        let mut depth = 0usize;
        let mut i = self.pos;
        while let Some(token) = self.tokens.get(i) {
            match token.kind {
                TokenKind::LeftBrace | TokenKind::LeftBracket | TokenKind::LeftParen => depth += 1,
                TokenKind::RightBrace | TokenKind::RightBracket | TokenKind::RightParen => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 { break; }
                }
                TokenKind::Semicolon if depth == 1 => return true,
                _ => {}
            }
            i += 1;
        }
        match (self.kind(1), self.kind(2)) {
            (Some(TokenKind::RightBrace), _) | (Some(TokenKind::DotDotDot), _) => false,
            (Some(TokenKind::Var | TokenKind::If | TokenKind::For | TokenKind::While | TokenKind::Do | TokenKind::Try
                | TokenKind::Return | TokenKind::Throw | TokenKind::Switch | TokenKind::Break | TokenKind::Continue
                | TokenKind::Function), _) => true,
            (Some(TokenKind::Identifier), Some(TokenKind::Equal)) => {
                // `{ key = expr, ... }` can be a struct expression statement. If another
                // statement follows the value without a comma, it is a semicolonless block.
                let mut lookahead = Parser::new(self.source, self.tokens, self.filename);
                lookahead.cfml = self.cfml;
                lookahead.pos = self.pos + 3;
                lookahead.parse_expression().is_ok()
                    && !matches!(lookahead.peek_kind(), Some(TokenKind::Comma | TokenKind::RightBrace) | None)
            }
            (Some(TokenKind::Identifier | TokenKind::String | TokenKind::StringStart | TokenKind::Number), Some(TokenKind::Colon | TokenKind::Equal)) => false,
            _ => true,
        }
    }

    fn is_destructure_assignment(&self) -> bool {
        let start = self.pos;
        let mut i = start + 1; // skip { or [
        let open = self.tokens[start].kind;
        let close = if open == TokenKind::LeftBrace { TokenKind::RightBrace } else { TokenKind::RightBracket };
        if i >= self.tokens.len() { return false; }
        if !matches!(self.tokens[i].kind, TokenKind::Identifier | TokenKind::DotDotDot) { return false; }
        // Find the matching closing brace/bracket
        while i < self.tokens.len() && self.tokens[i].kind != close {
            i += 1;
        }
        if i >= self.tokens.len() { return false; }
        // After closing brace, must be =
        i += 1;
        i < self.tokens.len() && self.tokens[i].kind == TokenKind::Equal
    }

    fn parse_destructure_assignment(&mut self, line: u32) -> Result<Statement> {
        let is_object = self.peek_is(TokenKind::LeftBrace);
        self.pos += 1; // { or [
        let close = if is_object { TokenKind::RightBrace } else { TokenKind::RightBracket };

        let mut bindings: Vec<(String, Option<String>)> = Vec::new(); // (source_name, local_name)
        let mut rest: Option<String> = None;
        loop {
            if self.peek_is(close) { self.pos += 1; break; }
            if self.peek_is(TokenKind::DotDotDot) {
                if rest.is_some() {
                    bail!("Destructuring patterns may only contain one rest binding");
                }
                self.pos += 1;
                rest = Some(self.expect_get(TokenKind::Identifier)?);
                if self.peek_is(TokenKind::Comma) { self.pos += 1; }
                if !self.peek_is(close) {
                    bail!("The rest binding must be the last element of a destructuring pattern");
                }
                continue;
            }
            let source_name = self.expect_get(TokenKind::Identifier)?;
            let local_name = if self.peek_is(TokenKind::Colon) {
                self.pos += 1;
                Some(self.expect_get(TokenKind::Identifier)?)
            } else {
                None
            };
            bindings.push((source_name, local_name));
            if self.peek_is(TokenKind::Comma) {
                self.pos += 1;
                if self.peek_is(close) { self.pos += 1; break; }
            } else {
                self.expect(close)?;
                break;
            }
        }

        self.expect(TokenKind::Equal)?;
        let source = self.parse_expression()?;
        if self.peek_is(TokenKind::Semicolon) { self.pos += 1; }

        // Desugar: for each binding, emit: localName = source.sourceName
        Ok(Statement::new(
            StatementKind::Destructure {
                kind: if is_object { DestructureKind::Object } else { DestructureKind::Array },
                source,
                bindings,
                rest,
            },
            line,
        ))
    }

    fn parse_assignment_target(&mut self) -> Result<AssignmentTarget> {
        let name = self.expect_name()?;
        let mut has_accessors = false;
        while matches!(self.peek_kind(), Some(TokenKind::Dot) | Some(TokenKind::LeftBracket)) {
            has_accessors = true;
            if self.peek_is(TokenKind::Dot) {
                self.pos += 1; // .
                self.expect_get(TokenKind::Identifier)?;
            } else if self.peek_is(TokenKind::LeftBracket) {
                self.pos += 1; // [
                self.parse_expression()?; // index — consumed but not stored in var context
                self.expect(TokenKind::RightBracket)?;
            }
        }
        if !has_accessors {
            Ok(AssignmentTarget::Identifier(name))
        } else {
            Err(self.error_current("'var' only supports simple identifiers").into())
        }
    }

    /// Whether the soft keyword under the cursor ends the expression it follows, as a name does in
    /// `return import;` or `return class + 1;`: what comes next cannot start a statement of that keyword.
    fn soft_keyword_reads_as_name(&self) -> bool {
        self.kind(0).is_some_and(TokenKind::is_soft_keyword) && matches!(
            self.kind(1),
            Some(
                TokenKind::Semicolon | TokenKind::RightBrace | TokenKind::RightParen | TokenKind::RightBracket
                    | TokenKind::Comma | TokenKind::Dot | TokenKind::QuestionDot | TokenKind::Question
                    | TokenKind::Plus | TokenKind::Star | TokenKind::Slash | TokenKind::Ampersand
                    | TokenKind::EqualEqual | TokenKind::BangEqual | TokenKind::Less | TokenKind::Greater
                    | TokenKind::LessEqual | TokenKind::GreaterEqual | TokenKind::AmpAmp | TokenKind::PipePipe
            )
        )
    }

    fn at_statement_boundary(&self) -> bool {
        if (self.peek_is(TokenKind::Function) && self.kind(1) == Some(TokenKind::LeftParen)) || self.soft_keyword_reads_as_name() {
            return false;
        }
        matches!(self.peek_kind(),
            Some(TokenKind::RightBrace) | Some(TokenKind::Case) | Some(TokenKind::Default)
            | Some(TokenKind::Import) | Some(TokenKind::Class) | Some(TokenKind::Interface)
            | Some(TokenKind::Function) | Some(TokenKind::For) | Some(TokenKind::While)
            | Some(TokenKind::If) | Some(TokenKind::Try) | Some(TokenKind::Return)
            | Some(TokenKind::Throw) | Some(TokenKind::Continue) | Some(TokenKind::Break)
            | Some(TokenKind::Switch) | Some(TokenKind::Var) | None
        )
    }

    // ---- Expression parser (Pratt) ----

    fn parse_expression(&mut self) -> Result<Expression> {
        let start = self.pos;
        let unclosed = self.unclosed_blocks;
        let mut expression = self.parse_assignment_or_conditional()?;
        let mut span = self.span_since(start);
        expression.incomplete = self.unclosed_blocks > unclosed;
        if expression.incomplete { span.end = self.source.len(); }
        Ok(expression.with_span(span))
    }

    fn parse_assignment_or_conditional(&mut self) -> Result<Expression> {
        let line = self.peek_line();
        let expr = self.parse_binary(0)?;

        if self.peek_is(TokenKind::QuestionColon) {
            self.pos += 1;
            let right = self.parse_expression()?;
            return Ok(Expression::new(
                ExpressionKind::Elvis { left: Box::new(expr), right: Box::new(right) },
                line,
            ));
        }
        if self.peek_is(TokenKind::Question) {
            self.pos += 1;
            let then_expr = self.parse_expression()?;
            self.expect(TokenKind::Colon)?;
            let else_expr = self.parse_expression()?;
            return Ok(Expression::new(
                ExpressionKind::Ternary {
                    condition: Box::new(expr),
                    then_expr: Box::new(then_expr),
                    else_expr: Box::new(else_expr),
                },
                line,
            ));
        }

        Ok(expr)
    }

    fn parse_binary(&mut self, min_prec: u8) -> Result<Expression> {
        let start = self.pos;
        let line = self.peek_line();
        let left = self.parse_unary()?;
        let expression = self.parse_binary_tail(left, min_prec, line)?;
        Ok(expression.with_span(self.span_since(start)))
    }

    fn parse_binary_tail(&mut self, mut left: Expression, min_prec: u8, line: u32) -> Result<Expression> {
        let start_span = left.span.unwrap_or_else(|| self.current_span());
        loop {
            if let Some((op_prec, op, consume)) = self.phrase_operator() {
                if op_prec < min_prec {
                    break;
                }
                self.pos += consume;
                let right = self.parse_binary(op_prec + 1)?;
                let next_line = self.peek_line();
                if matches!(self.peek_kind(),
                    Some(TokenKind::Equal) | Some(TokenKind::PlusEqual)
                    | Some(TokenKind::MinusEqual) | Some(TokenKind::StarEqual)
                    | Some(TokenKind::SlashEqual) | Some(TokenKind::PercentEqual)
                    | Some(TokenKind::AmpEqual)
                ) {
                    let assign_op = self.advance_lexeme().unwrap_or_default();
                    let val = self.parse_expression()?;
                    let bin = Expression::new(
                        ExpressionKind::Binary { left: Box::new(left), operator: op, right: Box::new(right) },
                        line,
                    );
                    let target = expr_to_assignment_target(&bin)?;
                    let final_val = if &assign_op == "=" { val } else {
                        let bin_op = assign_op[..assign_op.len() - 1].to_string();
                        Expression::new(
                            ExpressionKind::Binary { left: Box::new(val.clone()), operator: bin_op, right: Box::new(val) },
                            next_line,
                        )
                    };
                    return Ok(Expression::new(
                        ExpressionKind::Assignment { target, value: Box::new(final_val) },
                        next_line,
                    ));
                }

                left = Expression::new(
                    ExpressionKind::Binary { left: Box::new(left), operator: op, right: Box::new(right) },
                    line,
                ).with_span(self.span_from(start_span));
                continue;
            }

            let op_prec = match self.peek_kind() {
                Some(TokenKind::PipePipe) | Some(TokenKind::Xor) | Some(TokenKind::Eqv) => 1,
                Some(TokenKind::AmpAmp) => 2,
            Some(TokenKind::EqualEqual) | Some(TokenKind::BangEqual)
                | Some(TokenKind::EqualEqualEqual) | Some(TokenKind::BangEqualEqual)
                | Some(TokenKind::Less) | Some(TokenKind::Greater)
                | Some(TokenKind::LessEqual) | Some(TokenKind::GreaterEqual)
                | Some(TokenKind::InstanceOf) | Some(TokenKind::CastAs)
                | Some(TokenKind::Contains) => 3,
                Some(TokenKind::BitwiseOr) => 4,
                Some(TokenKind::BitwiseXor) => 5,
                Some(TokenKind::BitwiseAnd) => 6,
                Some(TokenKind::BitwiseShiftLeft) | Some(TokenKind::BitwiseShiftRight)
                | Some(TokenKind::BitwiseUnsignedShiftRight) => 7,
                Some(TokenKind::DotDot) | Some(TokenKind::DotDotLess)
                | Some(TokenKind::GreaterDotDot) | Some(TokenKind::GreaterDotDotLess) => 8,
                Some(TokenKind::Ampersand) => 9,
                Some(TokenKind::Plus) | Some(TokenKind::Minus) => 10,
                Some(TokenKind::Star) | Some(TokenKind::Slash) | Some(TokenKind::Percent)
                | Some(TokenKind::Backslash) => 11,
                Some(TokenKind::Identifier) if self.is_mod_operator() => 11,
                Some(TokenKind::Caret) => 12, // power ^
                _ => 0,
            };

            if op_prec == 0 || op_prec < min_prec {
                break;
            }

            let op_kind = self.advance().unwrap_or(TokenKind::Eof);
            let raw = self
                .tokens
                .get(self.pos - 1)
                .map(|t| &self.source[t.span.start..t.span.end])
                .unwrap_or("");
            let op = self.binary_operator_lexeme(op_kind, raw);
            let is_range = matches!(op_kind, TokenKind::DotDot | TokenKind::DotDotLess | TokenKind::GreaterDotDot | TokenKind::GreaterDotDotLess);
            let right = if is_range && !self.starts_operand() { self.open_range_end(line) } else { self.parse_binary(op_prec + 1)? };
            let next_line = self.peek_line();

            // Check for compound assignment after binary expression
            if matches!(self.peek_kind(),
                Some(TokenKind::Equal) | Some(TokenKind::PlusEqual)
                | Some(TokenKind::MinusEqual) | Some(TokenKind::StarEqual)
                | Some(TokenKind::SlashEqual) | Some(TokenKind::PercentEqual)
                | Some(TokenKind::AmpEqual)
            ) {
                let assign_op = self.advance_lexeme().unwrap_or_default();
                let val = self.parse_expression()?;
                let bin = Expression::new(
                    ExpressionKind::Binary { left: Box::new(left), operator: op, right: Box::new(right) },
                    line,
                );
                let target = expr_to_assignment_target(&bin)?;
                let final_val = if &assign_op == "=" { val } else {
                    let bin_op = assign_op[..assign_op.len() - 1].to_string();
                    Expression::new(
                        ExpressionKind::Binary { left: Box::new(val.clone()), operator: bin_op, right: Box::new(val) },
                        next_line,
                    )
                };
                return Ok(Expression::new(
                    ExpressionKind::Assignment { target, value: Box::new(final_val) },
                    next_line,
                ));
            }

            left = Expression::new(
                ExpressionKind::Binary { left: Box::new(left), operator: op, right: Box::new(right) },
                line,
            ).with_span(self.span_from(start_span));
        }

        // Check for simple assignment after primary
        if matches!(self.peek_kind(),
            Some(TokenKind::Equal) | Some(TokenKind::PlusEqual)
            | Some(TokenKind::MinusEqual) | Some(TokenKind::StarEqual)
            | Some(TokenKind::SlashEqual) | Some(TokenKind::PercentEqual)
            | Some(TokenKind::AmpEqual)
        ) {
            let assign_op = self.advance_lexeme().unwrap_or_default();
            let value = self.parse_expression()?;
            // CFML: `"#scope#.#name#" = value` assigns to the variable the string names, as `setVariable()` does.
            if self.cfml && assign_op == "=" && matches!(left.kind, ExpressionKind::Literal(Literal::String(_))) {
                let base = Box::new(Expression::new(ExpressionKind::Identifier("setVariable".into()), line));
                let args = vec![Argument { name: None, value: left }, Argument { name: None, value }];
                return Ok(Expression::new(ExpressionKind::FunctionCall { base, args }, line));
            }
            let target = expr_to_assignment_target(&left)?;
            let final_val = if &assign_op == "=" { value } else {
                let bin_op = assign_op[..assign_op.len() - 1].to_string();
                Expression::new(
                    ExpressionKind::Binary { left: Box::new(left), operator: bin_op, right: Box::new(value) },
                    line,
                )
            };
            return Ok(Expression::new(
                ExpressionKind::Assignment { target, value: Box::new(final_val) },
                line,
            ));
        }

        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expression> {
        let start = self.pos;
        let expression = self.parse_unary_inner()?;
        Ok(expression.with_span(self.span_since(start)))
    }

    /// Whether the token under the cursor can begin an operand, and so is not the end of an expression.
    fn starts_operand(&self) -> bool {
        !matches!(self.peek_kind(), None | Some(TokenKind::RightParen | TokenKind::RightBracket | TokenKind::RightBrace
            | TokenKind::Semicolon | TokenKind::Comma | TokenKind::Colon))
    }

    /// The placeholder for an open end of a range such as `..10` or `1..`.
    fn open_range_end(&self, line: u32) -> Expression {
        Expression::new(ExpressionKind::Literal(Literal::Null), line)
    }

    fn parse_unary_inner(&mut self) -> Result<Expression> {
        let line = self.peek_line();
        match self.peek_kind() {
            // `..10`, `..<10` and the bare `..`: a range with no start.
            Some(TokenKind::DotDot | TokenKind::DotDotLess) => {
                let raw = self.peek_lexeme().unwrap_or("").to_string();
                let op_kind = self.advance().unwrap_or(TokenKind::Eof);
                let op = self.binary_operator_lexeme(op_kind, &raw);
                let right = if self.starts_operand() { self.parse_binary(9)? } else { self.open_range_end(line) };
                Ok(Expression::new(ExpressionKind::Binary { left: Box::new(self.open_range_end(line)), operator: op, right: Box::new(right) }, line))
            }
            Some(TokenKind::Bang) | Some(TokenKind::Not) => {
                self.pos += 1;
                let expr = self.parse_unary()?;
                Ok(Expression::new(ExpressionKind::UnaryNot(Box::new(expr)), line))
            }
            Some(TokenKind::BitwiseComplement) => {
                self.pos += 1;
                let expr = self.parse_unary()?;
                Ok(Expression::new(ExpressionKind::UnaryBitwiseNot(Box::new(expr)), line))
            }
            Some(TokenKind::Minus) => {
                self.pos += 1;
                let expr = self.parse_unary()?;
                // If the expression is a Number literal, negate it directly
                if let ExpressionKind::Literal(Literal::Number(n)) = &expr.kind {
                    return Ok(Expression::new(
                        ExpressionKind::Literal(Literal::Number(-n)),
                        line,
                    ));
                }
                Ok(Expression::new(
                    ExpressionKind::Binary {
                        left: Box::new(Expression::new(
                            ExpressionKind::Literal(Literal::Number(0.0)), line,
                        )),
                        operator: "-".to_string(),
                        right: Box::new(expr),
                    },
                    line,
                ))
            }
            Some(TokenKind::PlusPlus) | Some(TokenKind::MinusMinus) => {
                let op = self.advance_lexeme().unwrap_or_default();
                // no trailing ++/--: `++i` newline `++j` must stay two statements
                let operand = self.parse_postfix_with(false)?;
                let target = expr_to_assignment_target(&operand)?;
                Ok(Expression::new(ExpressionKind::Prefix { operator: op, target }, line))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expression> {
        self.parse_postfix_with(true)
    }

    fn parse_postfix_with(&mut self, allow_update: bool) -> Result<Expression> {
        let start = self.pos;
        let line = self.peek_line();
        let mut expr = self.parse_primary()?;

        loop {
            match self.peek_kind() {
                Some(TokenKind::LeftParen) => {
                    self.pos += 1; // (
                    let args = self.parse_args()?;
                    self.expect(TokenKind::RightParen)?;
                    expr = Expression::new(
                        ExpressionKind::FunctionCall { base: Box::new(expr), args },
                        line,
                    );
                }
                Some(TokenKind::LeftBracket) => {
                    self.pos += 1; // [
                    let index = self.parse_expression()?;
                    self.expect(TokenKind::RightBracket)?;
                    expr = Expression::new(
                        ExpressionKind::ArrayAccess { base: Box::new(expr), index: Box::new(index) },
                        line,
                    );
                }
                Some(TokenKind::Dot | TokenKind::ColonColon | TokenKind::QuestionDot) => {
                    if self.peek_is(TokenKind::ColonColon) && matches!(expr.kind, ExpressionKind::MemberAccess { .. }) {
                        if let Some(path) = expr.dotted_name() {
                            expr.kind = ExpressionKind::QualifiedClass(path);
                        }
                    } else if self.peek_is(TokenKind::ColonColon) {
                        // A bare name before `::` is a class, never a variable of the same name.
                        if let ExpressionKind::Identifier(name) = &expr.kind {
                            if !matches!(name.to_lowercase().as_str(), "static" | "this" | "super" | "variables") {
                                expr.kind = ExpressionKind::QualifiedClass(name.clone());
                            }
                        }
                    }
                    let safe = self.peek_is(TokenKind::QuestionDot);
                    self.pos += 1;
                    let member = self.declared_name()?;
                    let kind = if safe { ExpressionKind::SafeMemberAccess { base: Box::new(expr), member } }
                        else { ExpressionKind::MemberAccess { base: Box::new(expr), member } };
                    expr = Expression::new(kind, line);
                }
                Some(TokenKind::PlusPlus) | Some(TokenKind::MinusMinus) if allow_update => {
                    let operator = self.advance_lexeme().unwrap_or_default();
                    expr = Expression::new(
                        ExpressionKind::Postfix { base: Box::new(expr), operator },
                        line,
                    );
                }
                _ => break,
            }
            expr = expr.with_span(self.span_since(start));
        }

        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expression> {
        let start = self.pos;
        let expression = self.parse_primary_inner()?;
        Ok(expression.with_span(self.span_since(start)))
    }

    /// Lower `.member` and `.member(args)` to a one-receiver callback. Explicit arguments
    /// are evaluated in the callback, not when the reference is created. Hidden names
    /// cannot shadow names in source expressions.
    fn parse_functional_member(&mut self, line: u32) -> Result<Expression> {
        self.pos += 1;
        let member = self.declared_name()?;
        let receiver = "<member receiver>";
        let property = "<member property>";
        let expr = |kind| Expression::new(kind, line);
        let ident = |name: &str| expr(ExpressionKind::Identifier(name.to_owned()));
        let access = expr(ExpressionKind::MemberAccess { base: Box::new(ident(receiver)), member });
        let call = |base, args| expr(ExpressionKind::FunctionCall { base: Box::new(base), args });
        let test = |name: &str, value| call(ident(name), vec![Argument { name: None, value }]);
        let or = |a, b| expr(ExpressionKind::Binary { left: Box::new(a), operator: "||".into(), right: Box::new(b) });
        let stmt = |kind| Statement::new(kind, line);
        let ret = |value| stmt(StatementKind::Return(Some(value)));
        let body = if self.peek_is(TokenKind::LeftParen) {
            self.pos += 1;
            let args = self.parse_args()?;
            self.expect(TokenKind::RightParen)?;
            FunctionBody::Expression(Box::new(call(access, args)))
        } else {
            // A bare reference projects a field (including false/zero/empty string),
            // or invokes the member with no arguments when the field is null or callable.
            let project = stmt(StatementKind::If {
                condition: or(test("isStruct", ident(receiver)), test("isObject", ident(receiver))),
                then_branch: vec![stmt(StatementKind::VariableDecl { name: property.into(), value: access.clone() }),
                    stmt(StatementKind::If { condition: or(test("isNull", ident(property)), test("isClosure", ident(property))),
                        then_branch: vec![], else_branch: Some(vec![ret(ident(property))]) })],
                else_branch: None,
            });
            FunctionBody::Block(vec![project, ret(call(access, vec![]))])
        };
        Ok(expr(ExpressionKind::Literal(Literal::Function {
            params: vec![FunctionParam { name: receiver.into(), type_name: None, required: true, default_value: None }],
            body, is_lambda: false,
        })))
    }

    fn parse_primary_inner(&mut self) -> Result<Expression> {
        let line = self.peek_line();

        match self.peek_kind() {
            Some(TokenKind::Dot) => self.parse_functional_member(line),
            Some(TokenKind::Number) => {
                let lexeme = self.advance_lexeme().unwrap_or_default();
                let n = lexeme.parse::<f64>().unwrap_or(0.0);
                Ok(Expression::new(ExpressionKind::Literal(Literal::Number(n)), line))
            }
            Some(TokenKind::True) => {
                self.pos += 1;
                Ok(Expression::new(ExpressionKind::Literal(Literal::Boolean(true)), line))
            }
            Some(TokenKind::False) => {
                self.pos += 1;
                Ok(Expression::new(ExpressionKind::Literal(Literal::Boolean(false)), line))
            }
            Some(TokenKind::Null) => {
                self.pos += 1;
                Ok(Expression::new(ExpressionKind::Literal(Literal::Null), line))
            }
            Some(TokenKind::Static) => {
                self.pos += 1;
                Ok(Expression::new(ExpressionKind::Identifier("static".into()), line))
            }
            Some(TokenKind::ColonColon) => {
                self.pos += 1; // ::
                let name = self.expect_get(TokenKind::Identifier)?;
                Ok(Expression::new(ExpressionKind::Identifier(name), line))
            }
            Some(TokenKind::String) => {
                let offset = self.current_span().start;
                let lexeme = self.advance_lexeme().unwrap_or_default();
                let parts = parse_string_content(&lexeme, self.source, offset);
                Ok(Expression::new(ExpressionKind::Literal(Literal::String(parts)), line))
            }
            Some(TokenKind::StringStart) => {
                // Fallback: skip to StringEnd, treat as empty string
                self.pos += 1;
                while self.peek_kind() != Some(TokenKind::StringEnd) && self.peek_kind().is_some() {
                    self.pos += 1;
                }
                if self.peek_is(TokenKind::StringEnd) { self.pos += 1; }
                Ok(Expression::new(ExpressionKind::Literal(Literal::String(vec![])), line))
            }
            Some(TokenKind::New) => {
                self.pos += 1; // new
                if self.peek_is(TokenKind::String) {
                    let class_name = Box::new(self.parse_primary()?);
                    self.expect(TokenKind::LeftParen)?;
                    let args = self.parse_args()?;
                    self.expect(TokenKind::RightParen)?;
                    return Ok(Expression::new(ExpressionKind::DynamicNew { class_name, args }, line));
                }
                let mut class_path = String::new();
                // Optional prefix: identifier:
                if self.kind(0) == Some(TokenKind::Identifier) && self.kind(1) == Some(TokenKind::Colon) {
                    class_path.push_str(&self.advance_lexeme().unwrap_or_default());
                    class_path.push(':');
                    self.pos += 1; // :
                }
                loop {
                    class_path.push_str(&self.expect_get(TokenKind::Identifier)?);
                    if self.peek_is(TokenKind::Dot) {
                        class_path.push('.');
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                // Module-qualified: `new models.Counter@module()`
                if self.peek_is(TokenKind::At) {
                    self.pos += 1; // @
                    class_path.push('@');
                    class_path.push_str(&self.expect_get(TokenKind::Identifier)?);
                }
                self.expect(TokenKind::LeftParen)?;
                let args = self.parse_args()?;
                self.expect(TokenKind::RightParen)?;
                Ok(Expression::new(ExpressionKind::New { class_path, args }, line))
            }
            Some(kind) if kind == TokenKind::Identifier || (kind.is_soft_keyword() && !self.starts_function_literal()) || self.is_operator_word_call() => {
                let name = self.advance_lexeme().unwrap_or_default();
                if (name.eq_ignore_ascii_case("sb") || name.eq_ignore_ascii_case("stringbuilder"))
                    && self.peek_is(TokenKind::LeftBrace)
                {
                    self.pos += 1;
                    let mut args = Vec::new();
                    if !self.peek_is(TokenKind::RightBrace) {
                        args.push(Argument { name: None, value: self.parse_expression()? });
                    }
                    self.expect(TokenKind::RightBrace)?;
                    return Ok(Expression::new(
                        ExpressionKind::FunctionCall {
                            base: Box::new(Expression::new(
                                ExpressionKind::Identifier("stringbuildernew".to_string()),
                                line,
                            )),
                            args,
                        },
                        line,
                    ));
                }
                if name.eq_ignore_ascii_case("set") && self.peek_is(TokenKind::LeftBrace) {
                    self.pos += 1;
                    let mut items = Vec::new();
                    if !self.peek_is(TokenKind::RightBrace) {
                        loop {
                            if self.peek_is(TokenKind::DotDotDot) {
                                self.pos += 1;
                                let expr = self.parse_expression()?;
                                items.push(Expression::new(ExpressionKind::Spread(Box::new(expr)), line));
                            } else {
                                items.push(self.parse_expression()?);
                            }
                            if !self.peek_is(TokenKind::Comma) {
                                break;
                            }
                            self.pos += 1;
                            if self.peek_is(TokenKind::RightBrace) {
                                break;
                            }
                        }
                    }
                    self.expect(TokenKind::RightBrace)?;
                    return Ok(Expression::new(
                        ExpressionKind::FunctionCall {
                            base: Box::new(Expression::new(
                                ExpressionKind::Identifier("toset".to_string()),
                                line,
                            )),
                            args: vec![Argument {
                                name: None,
                                value: Expression::new(ExpressionKind::Literal(Literal::Array(items)), line),
                            }],
                        },
                        line,
                    ));
                }
                // Check for lambda: identifier => expr
                if self.peek_is(TokenKind::EqualGreater) || self.peek_is(TokenKind::MinusGreater) {
                    let is_lambda = self.peek_is(TokenKind::MinusGreater);
                    let _ = self.advance_lexeme();
                    let body = self.parse_lambda_body()?;
                    return Ok(Expression::new(
                        ExpressionKind::Literal(Literal::Function {
                            params: vec![FunctionParam {
                                name, type_name: None, required: false, default_value: None,
                            }],
                            body,
                            is_lambda,
                        }),
                        line,
                    ));
                }
                Ok(Expression::new(ExpressionKind::Identifier(name), line))
            }
            Some(TokenKind::LeftBrace) => {
                self.pos += 1; // {
                if self.peek_is(TokenKind::RightBrace) {
                    self.pos += 1;
                    return Ok(Expression::new(ExpressionKind::Literal(Literal::Struct(Vec::new())), line));
                }
                let members = self.parse_struct_members(TokenKind::RightBrace)?;
                self.expect(TokenKind::RightBrace)?;
                Ok(Expression::new(ExpressionKind::Literal(Literal::Struct(members)), line))
            }
            Some(TokenKind::LeftParen) => {
                self.pos += 1; // (
                if self.peek_is(TokenKind::RightParen) {
                    self.pos += 1;
                    // () => or () ->
                    if self.peek_is(TokenKind::EqualGreater) || self.peek_is(TokenKind::MinusGreater) {
                        let is_lambda = self.peek_is(TokenKind::MinusGreater);
                        let _ = self.advance_lexeme();
                        let body = self.parse_lambda_body()?;
                        return Ok(Expression::new(
                            ExpressionKind::Literal(Literal::Function { params: vec![], body, is_lambda }),
                            line,
                        ));
                    }
                    return Ok(Expression::new(ExpressionKind::Literal(Literal::Null), line));
                }
                // Check if this is a lambda: (params) => ...
                if self.is_lambda_params() {
                    let params = self.parse_params()?;
                    self.expect(TokenKind::RightParen)?;
                    let is_lambda = self.peek_is(TokenKind::MinusGreater);
                    let _ = self.advance_lexeme(); // => or ->
                    let body = self.parse_lambda_body()?;
                    return Ok(Expression::new(
                        ExpressionKind::Literal(Literal::Function { params, body, is_lambda }),
                        line,
                    ));
                }
                // Plain parenthesized expression
                let expr = self.parse_expression()?;
                self.expect(TokenKind::RightParen)?;
                // Check for lambda: (identifier) => ...
                if self.peek_is(TokenKind::EqualGreater) || self.peek_is(TokenKind::MinusGreater) {
                    let is_lambda = self.peek_is(TokenKind::MinusGreater);
                    let _ = self.advance_lexeme();
                    let body = self.parse_lambda_body()?;
                    let params = match &expr.kind {
                        ExpressionKind::Identifier(name) => vec![FunctionParam {
                            name: name.clone(), type_name: None, required: false, default_value: None,
                        }],
                        _ => {
                            return Err(self
                                .error_current("expected identifier before =>")
                                .into());
                        }
                    };
                    return Ok(Expression::new(
                        ExpressionKind::Literal(Literal::Function { params, body, is_lambda }),
                        line,
                    ));
                }
                Ok(expr)
            }
            Some(TokenKind::Function) if self.starts_function_literal() => {
                self.pos += 1; // function
                self.expect(TokenKind::LeftParen)?;
                let params = self.parse_params()?;
                self.expect(TokenKind::RightParen)?;
                self.expect(TokenKind::LeftBrace)?;
                let body_stmts = self.parse_block()?;
                Ok(Expression::new(
                    ExpressionKind::Literal(Literal::Function {
                        params,
                        body: FunctionBody::Block(body_stmts),
                        is_lambda: false,
                    }),
                    line,
                ))
            }
            Some(TokenKind::LeftBracket) => {
                self.pos += 1; // [
                if self.peek_is(TokenKind::RightBracket) {
                    self.pos += 1;
                    return Ok(Expression::new(ExpressionKind::Literal(Literal::Array(Vec::new())), line));
                }
                // `[:]` is an empty ordered struct and `[ "z": 1, a: 2 ]` an ordered struct: the first element is a name,
                // a string or a number followed by a colon.
                if self.peek_is(TokenKind::Colon) && self.kind(1) == Some(TokenKind::RightBracket) {
                    self.pos += 2;
                    return Ok(Expression::new(ExpressionKind::Literal(Literal::OrderedStruct(Vec::new())), line));
                }
                if self.kind(1) == Some(TokenKind::Colon) && matches!(self.peek_kind(), Some(TokenKind::Identifier | TokenKind::String | TokenKind::Number)) {
                    let members = self.parse_struct_members(TokenKind::RightBracket)?;
                    self.expect(TokenKind::RightBracket)?;
                    return Ok(Expression::new(ExpressionKind::Literal(Literal::OrderedStruct(members)), line));
                }
                let mut items = Vec::new();
                loop {
                    if self.peek_is(TokenKind::DotDotDot) {
                        self.pos += 1;
                        let expr = self.parse_expression()?;
                        items.push(Expression::new(ExpressionKind::Spread(Box::new(expr)), line));
                    } else {
                        items.push(self.parse_expression()?);
                    }
                    if !self.peek_is(TokenKind::Comma) { break; }
                    self.pos += 1;
                    if self.peek_is(TokenKind::RightBracket) { break; }
                }
                self.expect(TokenKind::RightBracket)?;
                Ok(Expression::new(ExpressionKind::Literal(Literal::Array(items)), line))
            }
            _ => {
                let found = self
                    .peek_kind()
                    .map(|k| k.to_string())
                    .unwrap_or_else(|| "end of input".to_string());
                return Err(self
                    .error_current(format!("unexpected token in expression: {}", found))
                    .into());
            }
        }
    }

    /// Parses `key: value` members, with `...spread`, up to (not including) the `close` token.
    fn parse_struct_members(&mut self, close: TokenKind) -> Result<Vec<(Expression, Expression)>> {
        let mut members = Vec::new();
        loop {
            let line = self.peek_line();
            if self.peek_is(TokenKind::DotDotDot) {
                self.pos += 1;
                let spread = self.parse_expression()?;
                members.push((
                    Expression::new(ExpressionKind::Spread(Box::new(spread)), line),
                    Expression::new(ExpressionKind::Literal(Literal::Null), line),
                ));
            } else {
                let key = if self.tokens.get(self.pos + 1).is_some_and(|token| matches!(token.kind, TokenKind::Colon | TokenKind::Equal))
                    && self.peek_lexeme().is_some_and(|key| key.chars().all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '$')) {
                    let key = self.peek_lexeme().unwrap().to_owned();
                    self.pos += 1;
                    Expression::new(ExpressionKind::Literal(Literal::String(vec![StringPart::Text(key)])), line)
                } else if matches!(self.peek_kind(), Some(TokenKind::String | TokenKind::StringStart)) {
                    // '=' after a quoted key separates the value, it is not an assignment.
                    let start = self.pos;
                    let literal = self.parse_primary()?;
                    if matches!(self.peek_kind(), Some(TokenKind::Equal | TokenKind::Colon)) { literal }
                    else { self.pos = start; self.parse_expression()? }
                } else { self.parse_expression()? };
                if !matches!(self.peek_kind(), Some(TokenKind::Colon) | Some(TokenKind::Equal)) {
                    return Err(self
                        .error_current("expected ':' or '=' in struct literal")
                        .into());
                }
                self.pos += 1;
                let value = self.parse_expression()?;
                members.push((key, value));
            }
            if self.peek_is(TokenKind::Comma) {
                self.pos += 1;
                if self.peek_is(close) { break; }
            } else {
                break;
            }
        }
        Ok(members)
    }

    fn is_lambda_params(&self) -> bool {
        // The matching ')' followed by an arrow disambiguates declarations from
        // a grouped expression. Let parse_params handle types, required and defaults.
        let mut depth = 0usize;
        for (index, token) in self.tokens.iter().enumerate().skip(self.pos) {
            match token.kind {
                TokenKind::LeftParen => depth += 1,
                TokenKind::RightParen if depth == 0 => return self.tokens.get(index + 1)
                    .is_some_and(|next| matches!(next.kind, TokenKind::EqualGreater | TokenKind::MinusGreater)),
                TokenKind::RightParen => depth -= 1,
                _ => (),
            }
        }
        false
    }

    fn parse_lambda_body(&mut self) -> Result<FunctionBody> {
        // `{ key: value }` after an arrow is a struct expression, not a block
        // containing a label. Preserve empty blocks and assignment statements.
        let struct_body = self.peek_is(TokenKind::LeftBrace)
            && (self.kind(1) == Some(TokenKind::DotDotDot) || self.kind(2) == Some(TokenKind::Colon))
            && !self.bare_block_ahead();
        if self.peek_is(TokenKind::LeftBrace) && !struct_body {
            self.pos += 1;
            Ok(FunctionBody::Block(self.parse_block()?))
        } else {
            Ok(FunctionBody::Expression(Box::new(self.parse_expression()?)))
        }
    }

    fn is_destructure_pattern(&self) -> bool {
        // Look ahead: identifier (, identifier)* } =  (no : after identifiers)
        let mut i = self.pos;
        if i >= self.tokens.len() || self.tokens[i].kind != TokenKind::Identifier {
            return false;
        }
        i += 1;
        // After the first identifier, check for : or = (struct literal) vs } or , (destructure)
        if i >= self.tokens.len() { return false; }
        if self.tokens[i].kind == TokenKind::Colon || self.tokens[i].kind == TokenKind::Equal {
            return false; // This is a struct literal { key: val }
        }
        if self.tokens[i].kind == TokenKind::Comma {
            // Struct could also have comma, so check further
            i += 1;
            if i >= self.tokens.len() { return false; }
            if self.tokens[i].kind == TokenKind::Identifier {
                i += 1;
                if i >= self.tokens.len() { return false; }
                // After second identifier, check for } or , (destructure) vs : (struct)
                return self.tokens[i].kind != TokenKind::Colon
                    && self.tokens[i].kind != TokenKind::Equal;
            }
        }
        // Single identifier — must be followed by } to be destructure
        i < self.tokens.len() && self.tokens[i].kind == TokenKind::RightBrace
    }

    fn parse_destructure_expr(&mut self, line: u32) -> Result<Expression> {
        // Parse { a, b, ...rest } as destructuring pattern
        let mut bindings: Vec<String> = Vec::new();
        loop {
            if self.peek_is(TokenKind::RightBrace) {
                self.pos += 1;
                break;
            }
            if self.peek_is(TokenKind::DotDotDot) {
                self.pos += 1; // ...
                let _rest = self.expect_get(TokenKind::Identifier)?;
                // rest binding — skip for now
                if self.peek_is(TokenKind::Comma) { self.pos += 1; }
                continue;
            }
            let name = self.expect_get(TokenKind::Identifier)?;
            // Check for rename: { sourceName: localName }
            if self.peek_is(TokenKind::Colon) {
                self.pos += 1; // :
                let _local_name = self.expect_get(TokenKind::Identifier)?;
                bindings.push(name); // use source name for member access
            } else {
                bindings.push(name);
            }
            if self.peek_is(TokenKind::Comma) {
                self.pos += 1;
                if self.peek_is(TokenKind::RightBrace) {
                    self.pos += 1;
                    break;
                }
            } else {
                self.expect(TokenKind::RightBrace)?;
                break;
            }
        }

        // This will be followed by = value in parse_binary
        // Store the binding names so parse_binary can desugar
        // For now, just return a marker expression
        Ok(Expression::new(
            ExpressionKind::Identifier(bindings.join(",")),
            line,
        ))
    }

    /// Distinguish the multi-argument BIF from `throw (expression)` without
    /// treating a comma inside a nested literal or call as an argument separator.
    fn has_positional_throw_arguments(&self) -> bool {
        let mut depth = 0usize;
        for token in &self.tokens[self.pos + 1..] {
            match token.kind {
                TokenKind::LeftParen | TokenKind::LeftBracket | TokenKind::LeftBrace => depth += 1,
                TokenKind::RightParen | TokenKind::RightBracket | TokenKind::RightBrace if depth == 0 => return false,
                TokenKind::RightParen | TokenKind::RightBracket | TokenKind::RightBrace => depth -= 1,
                TokenKind::Comma if depth == 0 => return true,
                _ => (),
            }
        }
        false
    }

    fn is_throw_struct(&self) -> bool {
        // Look ahead: ( identifier (=|:) ... ) is throw struct syntax
        let mut i = self.pos + 1; // skip (
        // Skip whitespace conceptually — we're looking at token kind
        if i < self.tokens.len()
            && (self.tokens[i].kind == TokenKind::Identifier || self.tokens[i].kind == TokenKind::String)
        {
            i += 1;
            if i < self.tokens.len()
                && (self.tokens[i].kind == TokenKind::Equal || self.tokens[i].kind == TokenKind::Colon)
            {
                return true;
            }
        }
        false
    }
}

// Parse string content (between quotes) into StringParts, handling #expr# interpolation
fn parse_string_content(raw: &str, source: &str, offset: usize) -> Vec<StringPart> {
    let inner = if raw.len() >= 2 { &raw[1..raw.len() - 1] } else { return vec![]; };
    let quote = raw.chars().next().unwrap_or('"');

    let mut parts = Vec::new();
    let mut text = String::new();
    let mut i = 0;
    let chars: Vec<char> = inner.chars().collect();

    while i < chars.len() {
        if chars[i] == quote && i + 1 < chars.len() && chars[i + 1] == quote {
            text.push(quote);
            i += 2;
            continue;
        }
        if chars[i] == '#' {
            if i + 1 < chars.len() && chars[i + 1] == '#' {
                text.push('#');
                i += 2;
                continue;
            }
            let base = 1 + chars[..=i].iter().map(|ch| ch.len_utf8()).sum::<usize>();
            let remainder = &raw[base..raw.len() - 1];
            let expression = crate::tokenizer::interpolation_end(remainder, quote).map(|end| &remainder[..end]);
            let valid_interpolation = expression.is_some_and(|expression| {
                if expression.contains('<') || expression.contains('>') {
                    return false;
                }
                let lexed = crate::tokenizer::lex(&expression);
                let mut parser = Parser::new(&expression, lexed.tokens(), None);
                parser.parse_expression().is_ok() && parser.pos == parser.tokens.len()
            });
            if !valid_interpolation {
                text.push('#');
                i += 1;
                continue;
            }
            i += 1;
            // Interpolation start
            if !text.is_empty() {
                parts.push(StringPart::Text(std::mem::take(&mut text)));
            }
            let expr = expression.unwrap();
            i += expr.chars().count() + 1;
            if !expr.is_empty() {
                let lexed = crate::tokenizer::lex(expr);
                let base = offset + base;
                let origin = Span::at(source, base, base);
                let tokens: Vec<_> = lexed.tokens().iter().map(|token| {
                    let mut token = *token;
                    token.span.start += base;
                    token.span.end += base;
                    if token.span.line == 1 { token.span.col += origin.col - 1; }
                    token.span.line += origin.line - 1;
                    token
                }).collect();
                let mut p = Parser::new(source, &tokens, None);
                if let Ok(e) = p.parse_expression() {
                    parts.push(StringPart::Expression(e));
                }
            }
        } else {
            text.push(chars[i]);
            i += 1;
        }
    }

    if !text.is_empty() {
        parts.push(StringPart::Text(text));
    }

    parts
}

fn target_to_expression(target: &AssignmentTarget, line: u32) -> Expression {
    match target {
        AssignmentTarget::Identifier(name) => {
            Expression::new(ExpressionKind::Identifier(name.clone()), line)
        }
        AssignmentTarget::Member { base, member } => Expression::new(
            ExpressionKind::MemberAccess { base: base.clone(), member: member.clone() }, line,
        ),
        AssignmentTarget::Index { base, index } => Expression::new(
            ExpressionKind::ArrayAccess { base: base.clone(), index: index.clone() }, line,
        ),
    }
}

fn expr_to_assignment_target(expr: &Expression) -> Result<AssignmentTarget> {
    match &expr.kind {
        ExpressionKind::Identifier(name) => Ok(AssignmentTarget::Identifier(name.clone())),
        ExpressionKind::MemberAccess { base, member } => Ok(AssignmentTarget::Member {
            base: base.clone(), member: member.clone(),
        }),
        ExpressionKind::ArrayAccess { base, index } => Ok(AssignmentTarget::Index {
            base: base.clone(), index: index.clone(),
        }),
        _ => {
            // No parser context here; report against the expression's line.
            let span = expr.span.unwrap_or(Span { start: 0, end: 0, line: expr.line, col: 1 });
            Err(ParseError::new(None, span, "invalid assignment target").into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_simple_var_decl() {
        let stmts = parse("var x = 42;", None).unwrap();
        assert_eq!(stmts.len(), 1);
        match &stmts[0].kind {
            StatementKind::VariableDecl { name, value } => {
                assert_eq!(name, "x");
                match &value.kind {
                    ExpressionKind::Literal(Literal::Number(42.0)) => {}
                    other => panic!("Expected Number(42.0), got {:?}", other),
                }
            }
            other => panic!("Expected VariableDecl, got {:?}", other),
        }
    }

    /// Returns the `(type, name, required)` of each parameter of the first function in `source`.
    fn param_shapes(source: &str) -> Vec<(Option<String>, String, bool)> {
        match &parse(source, None).unwrap()[0].kind {
            StatementKind::FunctionDecl { params, .. } =>
                params.iter().map(|p| (p.type_name.clone(), p.name.clone(), p.required)).collect(),
            other => panic!("Expected FunctionDecl, got {:?}", other),
        }
    }

    #[test]
    fn a_parameter_type_may_be_a_dotted_path() {
        let shapes = param_shapes("function f( required testbox.system.TestResult r, a.B c, string d, e ) {}");
        assert_eq!(shapes, vec![
            (Some("testbox.system.TestResult".into()), "r".into(), true),
            (Some("a.B".into()), "c".into(), false),
            (Some("string".into()), "d".into(), false),
            (None, "e".into(), false),
        ]);
    }

    #[test]
    fn a_parameter_named_like_a_path_head_is_still_a_name() {
        assert_eq!(param_shapes("function f( required = 1, a = 2 ) {}"), vec![
            (None, "required".into(), false),
            (None, "a".into(), false),
        ]);
    }

    #[test]
    fn parse_as_picks_the_parser_for_the_type() {
        assert!(parse_as("x = 1;", None, SourceType::BoxScript).is_ok());
        assert!(parse_as("<bx:output>a</bx:output>", None, SourceType::BoxTemplate).is_ok());
        let cf = parse_as("x = 1;", None, SourceType::CfScript);
        if cfg!(feature = "cfml") { assert!(cf.is_ok()); }
        else { assert!(cf.unwrap_err().to_string().contains("not built in")); }
        assert_eq!(parse_as("<cfoutput>a</cfoutput>", None, SourceType::CfTemplate).is_ok(), cfg!(feature = "cfml"));
    }

    /// Parses `source` as CFML script.
    fn parse_cf(source: &str) -> Result<Vec<Statement>> { parse_script(source, None, true) }

    #[test]
    fn cfml_reads_assert_as_a_function_and_boxlang_as_a_statement() {
        let cf = parse_cf("assert( true, \"msg\" );").unwrap();
        assert!(matches!(&cf[0].kind, StatementKind::Expression(_)));
        assert!(parse("assert( true, \"msg\" );", None).is_err());
        assert!(matches!(parse("assert x;", None).unwrap()[0].kind, StatementKind::Assert { .. }));
    }

    #[test]
    fn cfml_names_an_argument_with_a_string() {
        let cf = parse_cf("f( \"a-b\" = 1, c = 2, \"d\": 3 );").unwrap();
        let StatementKind::Expression(call) = &cf[0].kind else { panic!("{:?}", cf[0].kind) };
        let ExpressionKind::FunctionCall { args, .. } = &call.kind else { panic!("{:?}", call.kind) };
        let names: Vec<_> = args.iter().map(|a| a.name.clone()).collect();
        assert_eq!(names, vec![Some("a-b".into()), Some("c".into()), Some("d".into())]);
        assert!(parse("f( \"a\" = 1 );", None).is_err());
    }

    #[test]
    fn cfml_forgives_a_missing_comma_between_parameters() {
        let source = "function f( string a = 1\n boolean b =true ) {}";
        assert_eq!(parse_cf(source).unwrap().len(), 1);
        assert!(parse(source, None).is_err());
    }

    #[test]
    fn a_line_comment_ends_at_a_bare_carriage_return() {
        assert_eq!(parse("// a\rvar x = 1;\r// b\rvar y = 2;", None).unwrap().len(), 2);
    }

    #[test]
    fn cfml_loops_over_a_local_variable() {
        let cf = parse_cf("for ( local.item in items ) { x = item; }").unwrap();
        assert!(matches!(&cf[0].kind, StatementKind::ForLoop { item, .. } if item == "item"));
        assert!(parse("for ( local.item in items ) { x = item; }", None).is_err());
    }

    #[test]
    fn a_range_may_leave_either_end_open() {
        for source in ["x = 1..10;", "x = ..10;", "x = 1..;", "x = ..;", "x = ..<10;", "x = (0..100).step( 5 );", "f( data = 1.. );", "x = 1>..<1;"] {
            parse(source, None).unwrap_or_else(|error| panic!("{source}: {error}"));
        }
        let ast = parse("x = ..10;", None).unwrap();
        let StatementKind::Expression(Expression { kind: ExpressionKind::Assignment { value, .. }, .. }) = &ast[0].kind else { panic!() };
        assert!(matches!(&value.kind, ExpressionKind::Binary { left, operator, .. } if operator == ".." && matches!(left.kind, ExpressionKind::Literal(Literal::Null))), "{:?}", value.kind);
    }

    #[test]
    fn an_annotation_may_be_named_like_a_keyword() {
        let ast = parse("@accessors( true )\nclass { }", None).unwrap();
        assert!(matches!(&ast[0].kind, StatementKind::ClassDecl { attributes, .. } if attributes[0].name == "accessors"));
    }

    #[test]
    fn a_prefixed_script_component_may_be_named_like_a_keyword() {
        let ast = parse("bx:param name=\"url.a\" default=\"b\" type=\"string\";", None).unwrap();
        assert!(matches!(&ast[0].kind, StatementKind::Component { name, attributes, .. } if name == "param" && attributes.len() == 3));
    }

    #[test]
    fn cfml_assigns_to_the_variable_a_string_names() {
        let ast = parse_cf("\"#scope#.#name#\" = value;").unwrap();
        let StatementKind::Expression(Expression { kind: ExpressionKind::FunctionCall { base, args }, .. }) = &ast[0].kind else { panic!("{:?}", ast[0].kind) };
        assert!(matches!(&base.kind, ExpressionKind::Identifier(name) if name == "setVariable"));
        assert_eq!(args.len(), 2);
        assert!(parse("\"a\" = 1;", None).is_err());
    }

    #[test]
    fn cfml_script_has_a_component_keyword() {
        for source in ["component {}", "component extends=\"a.B\" accessors=\"true\" { function f() { return 1; } }",
                       "abstract component displayname=\"x\" { }", "component singleton { }", "/** doc */\ncomponent hint=\"h\" { property name=\"p\"; }"] {
            let ast = parse_cf(source).unwrap_or_else(|error| panic!("{source}: {error}"));
            assert!(matches!(&ast[0].kind, StatementKind::ClassDecl { .. }), "{source}: {:?}", ast[0].kind);
        }
        let StatementKind::ClassDecl { extends, accessors, .. } = &parse_cf("component extends=\"a.B\" accessors=\"false\" {}").unwrap()[0].kind else { panic!() };
        assert_eq!((extends.as_deref(), *accessors), (Some("a.B"), false));
        // `component` stays a variable name.
        assert!(matches!(&parse_cf("component = 1;").unwrap()[0].kind, StatementKind::Expression(_)));
        assert!(matches!(&parse_cf("component.x = 1;").unwrap()[0].kind, StatementKind::Expression(_)));
    }

    #[test]
    fn a_return_type_may_be_a_dotted_path() {
        for source in ["testbox.system.TestResult function f() {}", "public a.B function f() {}", "private any function g() {}"] {
            let ast = parse(source, None).unwrap();
            assert!(matches!(&ast[0].kind, StatementKind::FunctionDecl { .. }), "{source}: {:?}", ast[0].kind);
        }
        assert!(matches!(&parse("a.B function f() {}", None).unwrap()[0].kind,
            StatementKind::FunctionDecl { return_type: Some(kind), .. } if kind == "a.B"));
    }

    #[test]
    fn parse_basic_stmts() {
        let source = "var x = 42;\nreturn x;\nvar y = x + 1;\nreturn y;\n";
        let ast = parse(source, None).unwrap();
        assert_eq!(ast.len(), 4);
        assert!(matches!(ast[0].kind, StatementKind::VariableDecl { .. }));
        assert!(matches!(ast[1].kind, StatementKind::Return(_)));
        assert!(matches!(ast[2].kind, StatementKind::VariableDecl { .. }));
        assert!(matches!(ast[3].kind, StatementKind::Return(_)));
    }

    #[test]
    fn parse_if_else() {
        let ast = parse("if (true) { var x = 1; } else { var x = 2; }\n", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(ast[0].kind, StatementKind::If { .. }));
    }

    #[test]
    fn parse_while_loop() {
        let ast = parse("var i = 0;\nwhile (i < 10) { i = i + 1; }\n", None).unwrap();
        assert_eq!(ast.len(), 2);
        assert!(matches!(ast[1].kind, StatementKind::WhileLoop { .. }));
    }

    #[test]
    fn typed_function_without_access_modifier() {
        let ast = parse("numeric function answer() { return 42; }", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(&ast[0].kind, StatementKind::FunctionDecl { return_type: Some(name), .. } if name == "numeric"));
    }

    #[test]
    fn parse_function_decl() {
        let ast = parse("function foo(x) { return x; }\n", None).unwrap();
        assert_eq!(ast.len(), 1);
        match &ast[0].kind {
            StatementKind::FunctionDecl { modifiers, .. } => {
                assert_eq!(modifiers.access, None);
                assert!(!modifiers.is_static);
                assert!(!modifiers.is_abstract);
                assert!(!modifiers.is_final);
            }
            other => panic!("Expected FunctionDecl, got {:?}", other),
        }
    }

    #[test]
    fn parse_for_in() {
        let ast = parse("for (item in [1,2,3]) { }\n", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(ast[0].kind, StatementKind::ForLoop { .. }));
    }

    #[test]
    fn parse_for_classic() {
        let ast = parse("for (var i = 0; i < 10; i = i + 1) { }\n", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(ast[0].kind, StatementKind::ForClassic { .. }));
        if let StatementKind::ForClassic { init: Some(init), .. } = &ast[0].kind {
            assert_eq!((init.span.unwrap().start, init.span.unwrap().end), (5, 14));
        }
    }

    #[test]
    fn parse_try_catch() {
        let ast = parse("try { } catch (e) { }\n", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(ast[0].kind, StatementKind::TryCatch { .. }));
    }

    #[test]
    fn parse_switch() {
        let ast = parse("switch (x) { case 1: break; default: break; }\n", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(ast[0].kind, StatementKind::Switch { .. }));
    }

    #[test]
    fn parse_import() {
        let ast = parse("import foo.bar.Baz as Qux;\n", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(ast[0].kind, StatementKind::Import { .. }));
    }

    #[test]
    fn parse_module_qualified_import_and_new() {
        let ast = parse("import models.Counter@mymod as C;\nimport Root@mymod;\nx = new models.Counter@mymod( 1 );\n", None).unwrap();
        match &ast[0].kind {
            StatementKind::Import { path, alias } => {
                assert_eq!(path, "models.Counter@mymod");
                assert_eq!(alias.as_deref(), Some("C"));
            }
            other => panic!("Expected Import, got {:?}", other),
        }
        assert!(matches!(&ast[1].kind, StatementKind::Import { path, .. } if path == "Root@mymod"));
        let found = format!("{:?}", ast[2]);
        assert!(found.contains("models.Counter@mymod"), "{found}");
    }

    #[test]
    fn a_module_qualifier_needs_a_module_name() {
        assert!(parse("import models.Counter@;\n", None).is_err());
        assert!(parse("x = new models.Counter@();\n", None).is_err());
    }

    #[test]
    fn parse_class() {
        let ast = parse("class Foo { property name; function bar() { } }\n", None).unwrap();
        assert_eq!(ast.len(), 1);
        match &ast[0].kind {
            StatementKind::ClassDecl { modifiers, .. } => {
                assert!(!modifiers.is_abstract);
                assert!(!modifiers.is_final);
            }
            other => panic!("Expected ClassDecl, got {:?}", other),
        }
    }

    #[test]
    fn parse_modifiers() {
        let ast = parse(
            "abstract final class Foo { public static final function bar() { } }\n",
            None,
        )
        .unwrap();
        assert_eq!(ast.len(), 1);
        match &ast[0].kind {
            StatementKind::ClassDecl { modifiers, members, .. } => {
                assert!(modifiers.is_abstract);
                assert!(modifiers.is_final);
                assert_eq!(members.len(), 1);
                match &members[0] {
                    ClassMember::Statement(stmt) => match &stmt.kind {
                        StatementKind::FunctionDecl { modifiers, .. } => {
                            assert_eq!(modifiers.access.as_deref(), Some("public"));
                            assert!(modifiers.is_static);
                            assert!(modifiers.is_final);
                            assert!(!modifiers.is_abstract);
                        }
                        other => panic!("Expected FunctionDecl, got {:?}", other),
                    },
                    other => panic!("Expected statement member, got {:?}", other),
                }
            }
            other => panic!("Expected ClassDecl, got {:?}", other),
        }
    }

    #[test]
    fn parse_interface() {
        let ast = parse("interface IFoo { function bar(); }\n", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(ast[0].kind, StatementKind::InterfaceDecl { .. }));
    }

    #[test]
    fn parse_throw() {
        let ast = parse("throw \"error\";\n", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(ast[0].kind, StatementKind::Throw(_)));
    }

    #[test]
    fn parse_struct_throw() {
        let ast = parse("throw(message=\"error\");\n", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(ast[0].kind, StatementKind::Throw(_)));
    }

    #[test]
    fn parses_a_literal_backslash_before_a_closing_quote() {
        let source = format!("var separator = {}{}{};", '"', char::from(92), '"');
        let ast = parse(&source, None).unwrap();
        match &ast[0].kind {
            StatementKind::VariableDecl { value, .. } => match &value.kind {
                ExpressionKind::Literal(Literal::String(parts)) => {
                    assert_eq!(parts, &vec![StringPart::Text("\\".to_string())]);
                }
                other => panic!("Expected string literal, got {:?}", other),
            },
            other => panic!("Expected variable declaration, got {:?}", other),
        }
    }

    #[test]
    fn preserves_backslash_sequences_in_string_literals() {
        let source = format!("{}{}{}{}", '"', char::from(92), 'n', '"');
        assert_eq!(
            parse_string_content(&source, &source, 0),
            vec![StringPart::Text(format!("{}{}", char::from(92), 'n'))]
        );
    }

    #[test]
    fn collapses_doubled_string_delimiters() {
        let source = format!("{}he{}{}llo{}", '"', '"', '"', '"');
        assert_eq!(
            parse_string_content(&source, &source, 0),
            vec![StringPart::Text("he\"llo".to_string())]
        );
    }

    /// The keywords BoxLang 1.20 accepts as the name of a variable (`var x = 1; return x;` inside a function).
    const SOFT_WORDS: [&str; 40] = [
        "import", "class", "interface", "property", "function", "var", "required", "for", "while", "in", "if",
        "else", "try", "catch", "finally", "continue", "break", "switch", "case", "default", "throw", "as", "public",
        "private", "remote", "package", "extends", "implements", "accessors", "abstract", "final", "static", "do",
        "assert", "param", "rethrow", "include", "xor", "eqv", "castas",
    ];

    /// The words BoxLang 1.20 does not accept as a variable name.
    const RESERVED_WORDS: [&str; 8] = ["true", "false", "null", "new", "return", "not", "contains", "instanceof"];

    #[test]
    fn a_soft_keyword_is_a_variable_name() {
        for word in SOFT_WORDS {
            let source = format!("function f() {{ var {word} = 1; {word} = {word} + 1; return {word}; }}\n");
            parse(&source, None).unwrap_or_else(|error| panic!("`var {word}` does not parse: {error}"));
        }
    }

    #[test]
    fn a_soft_keyword_is_an_argument_and_a_named_argument() {
        for word in SOFT_WORDS {
            let source = format!("function f( {word} = 1 ) {{ return {word}; }}\nx = f( {word} = 5 );\ny = f( {word} : 6 );\n");
            parse(&source, None).unwrap_or_else(|error| panic!("argument `{word}` does not parse: {error}"));
        }
    }

    #[test]
    fn a_soft_keyword_is_a_name_at_the_start_of_a_statement() {
        for word in SOFT_WORDS.iter().filter(|word| **word != "static") {
            let operand_taking = ["assert", "throw", "include", "param", "import", "var", "final", "rethrow", "case", "default"];
            for tail in ["= 1;", "+= 1;", "++;", ".x = 1;", "[ 1 ] = 2;"] {
                if operand_taking.contains(word) && !tail.starts_with('=') && !tail.starts_with('+') { continue; }
                if operand_taking.contains(word) && tail == "++;" { continue; }
                let source = format!("{word} {tail}\n");
                let ast = parse(&source, None).unwrap_or_else(|error| panic!("`{word} {tail}` does not parse: {error}"));
                assert!(
                    matches!(ast[0].kind, StatementKind::Expression(_)),
                    "`{word} {tail}` is not an expression statement: {:?}", ast[0].kind
                );
            }
        }
    }

    #[test]
    fn a_soft_keyword_is_a_function_property_and_struct_key() {
        parse("function include() { return 1; }\nx = include();\n", None).unwrap();
        parse("class { property name=\"include\" type=\"string\"; }\n", None).unwrap();
        parse("s = { include : 1, class : 2, if : 3 }; x = s.include + s.class + s.if;\n", None).unwrap();
        parse("try { x = 1; } catch ( any catch ) { y = catch.message; }\n", None).unwrap();
    }

    #[test]
    fn an_operator_word_is_a_function_name_and_a_call() {
        for word in ["and", "or", "eq", "neq", "is", "gt", "gte", "ge", "lt", "lte", "le", "contains", "xor", "eqv", "instanceof"] {
            let source = format!("function {word}( a ) {{ return a; }}\nx = {word}( 1 );\ny = 1 + {word}( 2 );\n{word}( 3 );\n");
            parse(&source, None).unwrap_or_else(|error| panic!("`{word}( 1 )` does not parse: {error}"));
        }
        // As an operator it still joins its operands, parenthesized or not.
        let ast = parse("x = a and ( b );\ny = a eq ( b );\n", None).unwrap();
        assert!(matches!(ast[0].kind, StatementKind::Expression(_)), "{:?}", ast[0].kind);
    }

    #[test]
    fn true_false_and_null_are_not_parameter_names() {
        for word in ["true", "false", "null"] {
            let source = format!("function f( {word} ) {{ return 1; }}\n");
            assert!(parse(&source, None).is_err(), "`function f( {word} )` parses");
        }
    }

    #[test]
    fn include_with_parentheses_is_a_call() {
        let ast = parse("include( \"x.bxs\" );\n", None).unwrap();
        assert!(matches!(ast[0].kind, StatementKind::Expression(_)), "{:?}", ast[0].kind);
        let ast = parse("include \"x.bxs\";\n", None).unwrap();
        assert!(matches!(ast[0].kind, StatementKind::Include(_)), "{:?}", ast[0].kind);
    }

    #[test]
    fn a_soft_keyword_still_starts_its_statement() {
        let ast = parse("include \"x.bxs\";\n", None).unwrap();
        assert!(matches!(ast[0].kind, StatementKind::Include(_)), "{:?}", ast[0].kind);
        let ast = parse("if ( x ) { y = 1; }\n", None).unwrap();
        assert!(matches!(ast[0].kind, StatementKind::If { .. }), "{:?}", ast[0].kind);
        let ast = parse("f = function( x ) { return x; };\n", None).unwrap();
        assert!(matches!(ast[0].kind, StatementKind::Expression(_)), "{:?}", ast[0].kind);
        let ast = parse("function include() { return 1; }\n", None).unwrap();
        assert!(matches!(ast[0].kind, StatementKind::FunctionDecl { .. }), "{:?}", ast[0].kind);
    }

    #[test]
    fn a_keyword_with_an_operand_is_not_mistaken_for_a_name() {
        for source in [
            "assert [ 1, 2, 3 ].len() == 3 : \"m\";\n",
            "assert ++s.n == 3 : \"m\";\n",
            "throw [ 1 ];\n",
            "include [ \"a\" ][ 1 ];\n",
        ] {
            let ast = parse(source, None).unwrap_or_else(|error| panic!("`{source}` does not parse: {error}"));
            assert!(!matches!(ast[0].kind, StatementKind::Expression(_)), "`{source}` became an expression: {:?}", ast[0].kind);
        }
    }

    #[test]
    fn an_include_variable_and_the_include_statement_live_together() {
        parse("function f() { var include = 1; include \"x.bxs\"; return include; }\n", None).unwrap();
    }

    #[test]
    fn a_reserved_word_is_not_a_variable_name() {
        for word in RESERVED_WORDS {
            let source = format!("function f() {{ var {word} = 1; }}\n");
            assert!(parse(&source, None).is_err(), "`var {word}` parses but BoxLang rejects it");
        }
    }
}
