use crate::ast::*;
use crate::tokenizer::*;
use anyhow::Result;

pub fn parse_template(source: &str, filename: Option<&str>) -> Result<Vec<Statement>> {
    parse_lexed(source, &lex_template(source), filename, false)
}

/// Parses a CFML template, whose tags start with `cf`.
pub fn parse_cf_template(source: &str, filename: Option<&str>) -> Result<Vec<Statement>> {
    parse_lexed(source, &lex_cf_template(source), filename, true)
}

/// Parses the tokens of a template, whichever tag prefix they were lexed with.
fn parse_lexed(source: &str, lexed: &LexedSource<'_>, filename: Option<&str>, cfml: bool) -> Result<Vec<Statement>> {
    match TemplateParser::new(source, lexed.tokens(), filename, cfml).parse() {
        Ok(stmts) => Ok(stmts),
        Err(err) => {
            // Attach source text so snippet rendering can show the offending
            // line, mirroring the script parser's behavior.
            if let Some(parse_err) = err.downcast_ref::<crate::parser::ParseError>() {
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

struct TemplateParser<'a> {
    source: &'a str,
    tokens: &'a [SyntaxToken],
    pos: usize,
    pending: Vec<Statement>,
    filename: Option<&'a str>,
    /// Whether the template is CFML, whose script islands and expressions are CFML script.
    cfml: bool,
}

impl<'a> TemplateParser<'a> {
    fn new(source: &'a str, tokens: &'a [SyntaxToken], filename: Option<&'a str>, cfml: bool) -> Self {
        Self {
            source,
            tokens,
            pos: 0,
            pending: Vec::new(),
            filename,
            cfml,
        }
    }

    fn peek_kind(&self) -> Option<TokenKind> {
        self.tokens.get(self.pos).map(|t| t.kind)
    }

    fn peek_lexeme(&self) -> Option<&str> {
        self.tokens.get(self.pos).map(|t| &self.source[t.span.start..t.span.end])
    }

    /// Line number of the token under the cursor, falling back to the last
    /// token's line at end of input. Used so template AST nodes carry real
    /// line numbers instead of the hardcoded `0`.
    fn peek_line(&self) -> u32 {
        self.tokens
            .get(self.pos)
            .map(|t| t.span.line)
            .or_else(|| self.tokens.last().map(|t| t.span.line))
            .unwrap_or(1)
    }

    /// Parses script text as the template's dialect.
    fn script(&self, text: &str) -> Result<Vec<Statement>> {
        crate::parser::parse_script(text, self.filename, self.cfml)
    }

    /// Consumes the rest of the opening tag and returns its raw text and whether it was self-closing.
    ///
    /// The text is the source between the tag name and the closing `>` or `/>`, so a tag such as `<cfset x = {a: 1}>`
    /// gives the script `x = {a: 1}` whole.
    fn tag_text(&mut self) -> (String, bool) {
        let start = self.tokens.get(self.pos).map(|token| token.span.start);
        while !matches!(self.peek_kind(), Some(TokenKind::ComponentClose | TokenKind::ComponentSelfClose) | None) { self.pos += 1; }
        let self_closing = self.peek_kind() == Some(TokenKind::ComponentSelfClose);
        let end = self.tokens.get(self.pos).map(|token| token.span.start);
        self.pos += 1;
        let text = match (start, end) {
            (Some(start), Some(end)) if start < end => self.source[start..end].trim().to_string(),
            _ => String::new(),
        };
        (text, self_closing)
    }

    /// Whether a closing tag named `name` follows the cursor.
    fn has_closing_tag(&self, name: &str) -> bool {
        self.tokens[self.pos..].iter().any(|token| {
            token.kind == TokenKind::ComponentName
                && self.source[token.span.start..token.span.end].eq_ignore_ascii_case(name)
                && self.source[..token.span.start].rsplit_once('<').is_some_and(|(_, prefix)| prefix.starts_with('/'))
        })
    }

    fn advance_lexeme(&mut self) -> Option<String> {
        let lexeme = self
            .tokens
            .get(self.pos)
            .map(|t| self.source[t.span.start..t.span.end].to_string());
        self.pos += 1;
        lexeme
    }

    fn parse(&mut self) -> Result<Vec<Statement>> {
        let mut stmts = Vec::new();
        while self.pos < self.tokens.len() || !self.pending.is_empty() {
            if let Some(stmt) = self.pending.pop() {
                stmts.push(stmt);
                continue;
            }
            if let Some(stmt) = self.parse_template_statement()? {
                stmts.push(stmt);
            }
        }
        Ok(stmts)
    }

    fn parse_template_statement(&mut self) -> Result<Option<Statement>> {
        match self.peek_kind() {
            Some(TokenKind::ContentText) => {
                // Use the line of the first text token for the whole run.
                let line = self.peek_line();
                let mut parts = Vec::new();
                while self.peek_kind() == Some(TokenKind::ContentText) {
                    if let Some(lexeme) = self.advance_lexeme() {
                        let text = decode_template_text(&lexeme);
                        if !text.is_empty() {
                            parts.push(StringPart::Text(text));
                        }
                    }
                }
                if parts.is_empty() {
                    return Ok(None);
                }
                let expr = Expression::new(ExpressionKind::Literal(Literal::String(parts)), line);
                Ok(Some(Statement::new(
                    StatementKind::BufferOutput(expr),
                    line,
                )))
            }
            Some(TokenKind::ScriptStart) => {
                self.parse_script_island()?;
                Ok(None)
            }
            Some(TokenKind::ComponentName) => {
                if self.is_closing_tag() { anyhow::bail!("Unexpected closing component tag: {}", self.peek_lexeme().unwrap_or("")); }
                let name = self.advance_lexeme().unwrap_or_default();
                self.parse_component(&name)
            }
            Some(TokenKind::InterpStart) => {
                let line = self.peek_line();
                self.pos += 1;
                let expression = self.parse_interpolation_expression()?;
                Ok(Some(Statement::new(StatementKind::BufferOutput(expression), line)))
            }
            Some(TokenKind::Less) => {
                let line = self.peek_line();
                self.pos += 1;
                let expr = Expression::new(
                    ExpressionKind::Literal(Literal::String(vec![StringPart::Text(
                        "<".to_string(),
                    )])),
                    line,
                );
                Ok(Some(Statement::new(StatementKind::BufferOutput(expr), line)))
            }
            Some(TokenKind::ComponentClose)
            | Some(TokenKind::ComponentSelfClose)
            | Some(TokenKind::InterpEnd)
            | Some(TokenKind::ScriptEnd) => {
                self.pos += 1;
                Ok(None)
            }
            None => Ok(None),
            _ => {
                // Non-template tokens: script island content or #expr# interpolation
                // Skip for now — needs template/script token boundary markers
                self.pos += 1;
                Ok(None)
            }
        }
    }

    fn parse_component(&mut self, name: &str) -> Result<Option<Statement>> {
        match name.to_ascii_lowercase().as_str() {
            "set" => self.parse_set_tag(),
            "if" => self.parse_if_tag(),
            "loop" => self.parse_loop_tag(),
            "return" => self.parse_return_tag(),
            "break" => self.parse_break_continue(true),
            "continue" => self.parse_break_continue(false),
            "try" => self.parse_try_tag(),
            "switch" => self.parse_switch_tag(),
            "include" => self.parse_include_tag(),
            "import" => self.parse_import_tag(),
            "throw" => self.parse_throw_tag(),
            "rethrow" => self.parse_simple_tag(StatementKind::Rethrow),
            "function" => self.parse_function_tag(),
            "component" | "interface" if self.cfml => self.parse_class_tag(name.eq_ignore_ascii_case("interface")),
            "output" => self.parse_output_tag(),
            "script" => {
                self.skip_to_close();
                Ok(None)
            }
            _ => self.parse_module_component(name),
        }
    }

    /// The expression after `=` in a tag attribute (`a="#x#"` is the expression `x`).
    fn parse_attribute_value(&mut self) -> Result<Expression> {
        let text = self.advance_lexeme().ok_or_else(|| anyhow::anyhow!("Missing component attribute value"))?;
        let ast = self.script(&format!("{text};"))?;
        let Some(Statement {kind: StatementKind::Expression(mut expression), ..}) = ast.into_iter().next() else { anyhow::bail!("Invalid component attribute value"); };
        if let ExpressionKind::Literal(Literal::String(parts)) = &expression.kind {
            if let [StringPart::Expression(value)] = parts.as_slice() { expression = value.clone(); }
        }
        Ok(expression)
    }

    /// `key=value` attributes up to the end of the opening tag, which is consumed.
    /// Returns the attributes (keys lowercased) and whether the tag was self-closing.
    fn parse_tag_attributes(&mut self, line: u32) -> Result<(Vec<(String, Expression)>, bool)> {
        let mut attributes = Vec::new();
        while self.peek_kind() == Some(TokenKind::Identifier) {
            let key = self.advance_lexeme().unwrap().to_ascii_lowercase();
            let value = if self.peek_kind() == Some(TokenKind::Equal) {
                self.pos += 1;
                self.parse_attribute_value()?
            } else {
                Expression::new(ExpressionKind::Literal(Literal::Boolean(true)), line)
            };
            attributes.push((key, value));
        }
        let self_closing = match self.peek_kind() {
            Some(TokenKind::ComponentSelfClose) => true,
            Some(TokenKind::ComponentClose) => false,
            _ => anyhow::bail!("Invalid component tag"),
        };
        self.pos += 1;
        Ok((attributes, self_closing))
    }

    fn parse_module_component(&mut self, name: &str) -> Result<Option<Statement>> {
        let line = self.peek_line();
        let mut attributes = Vec::new();
        while self.peek_kind() == Some(TokenKind::Identifier) {
            let key = self.advance_lexeme().unwrap();
            let value = if self.peek_kind() == Some(TokenKind::Equal) {
                self.pos += 1;
                let text = self.advance_lexeme().ok_or_else(|| anyhow::anyhow!("Missing component attribute value"))?;
                let ast = self.script(&format!("{text};"))?;
                let Some(Statement {kind: StatementKind::Expression(mut expression), ..}) = ast.into_iter().next() else { anyhow::bail!("Invalid component attribute value"); };
                if let ExpressionKind::Literal(Literal::String(parts)) = &expression.kind {
                    if let [StringPart::Expression(value)] = parts.as_slice() { expression = value.clone(); }
                }
                expression
            } else { Expression::new(ExpressionKind::Literal(Literal::Boolean(true)), line) };
            attributes.push((Expression::new(ExpressionKind::Literal(Literal::String(vec![StringPart::Text(key)])), line), value));
        }
        let body = match self.peek_kind() {
            Some(TokenKind::ComponentSelfClose) => { self.pos += 1; None }
            Some(TokenKind::ComponentClose) => {
                self.pos += 1;
                let lower = name.to_ascii_lowercase();
                let bodyless = matches!(lower.as_str(), "header" | "abort" | "location" | "cookie" | "queryparam" | "dbinfo"
                    | "param" | "dump" | "setting" | "argument" | "property" | "httpparam")
                    || ((lower == "content" || self.cfml) && !self.has_closing_tag(name));
                if bodyless {
                    return Ok(Some(component_statement(name, attributes, None, line)?));
                }
                let body = self.parse_template_body(&[name])?;
                if self.peek_kind() != Some(TokenKind::ComponentName) || !self.is_closing_tag() { anyhow::bail!("Missing closing component tag: {name}"); }
                self.skip_closing(name);
                Some(body)
            }
            _ => anyhow::bail!("Invalid component tag: {name}"),
        };
        Ok(Some(component_statement(name, attributes, body, line)?))
    }

    fn parse_output_tag(&mut self) -> Result<Option<Statement>> {
        self.skip_to_close();
        let mut body = self.parse_template_body(&["output"])?;
        self.skip_closing("output");
        body.reverse();
        let first = body.pop();
        self.pending.extend(body);
        Ok(first)
    }

    fn parse_interpolation_expression(&mut self) -> Result<Expression> {
        let line = self.peek_line();
        let expr_text = self.collect_text_until(TokenKind::InterpEnd);
        self.skip_expected(TokenKind::InterpEnd);

        if expr_text.trim().is_empty() {
            return Ok(Expression::new(
                ExpressionKind::Literal(Literal::Null),
                line,
            ));
        }

        let stmts = self.script(&expr_text)?;
        let expr = stmts
            .into_iter()
            .next()
            .and_then(|stmt| {
                if let StatementKind::Expression(expr) = stmt.kind {
                    Some(expr)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| {
                Expression::new(ExpressionKind::Literal(Literal::Null), line)
            });

        Ok(expr)
    }

    /// Parses a script island (`<bx:script>` or `<cfscript>`) from the source text between its tags, so comments,
    /// strings and line numbers are exactly as written.
    fn parse_script_island(&mut self) -> Result<()> {
        let opening_end = self.tokens.get(self.pos).map_or(self.source.len(), |token| token.span.end);
        let content_start = self.source[opening_end..].find('>').map_or(opening_end, |offset| opening_end + offset + 1);
        self.skip_expected(TokenKind::ScriptStart);
        while !matches!(self.peek_kind(), Some(TokenKind::ScriptEnd) | None) { self.pos += 1; }
        let content_end = self.tokens.get(self.pos).map_or(self.source.len(), |token| token.span.start).max(content_start);
        self.skip_expected(TokenKind::ScriptEnd);
        let script_text = &self.source[content_start..content_end];
        if script_text.trim().is_empty() {
            return Ok(());
        }

        // The island's first line is the line of the opening tag's `>`, so errors inside it line up with the template.
        let line_offset = self.source[..content_start].matches('\n').count() as u32;
        let mut stmts = crate::parser::parse_script_with_line_offset(script_text, self.filename, line_offset, self.cfml)?;
        stmts.reverse();
        self.pending.extend(stmts);
        Ok(())
    }

    fn parse_set_tag(&mut self) -> Result<Option<Statement>> {
        let (text, _) = self.tag_text();
        if text.is_empty() { return Ok(None); }
        Ok(self.script(&format!("{text};"))?.into_iter().next())
    }

    fn parse_if_tag(&mut self) -> Result<Option<Statement>> {
        let line = self.peek_line();
        let (cond_text, self_closing) = self.tag_text();
        if self_closing { return Ok(None); }
        let condition = if cond_text.is_empty() { None } else {
            self.script(&format!("{cond_text};"))?.into_iter().next().and_then(|s| {
                if let StatementKind::Expression(expr) = s.kind { Some(expr) } else { None }
            })
        };

        // Parse body until </bx:if>, <bx:elseif>, or <bx:else>
        let then_branch = self.parse_template_body(&["elseif", "else", "if"])?;
        let mut else_branch = None;

        // Check for elseif or else
        if self.peek_kind() == Some(TokenKind::ComponentName) {
            let next_name = self.peek_lexeme().unwrap_or("").to_ascii_lowercase();
            if next_name == "elseif" {
                self.pos += 1;
                let elseif_stmt = self.parse_if_tag()?;
                else_branch = elseif_stmt.map(|s| vec![s]);
            } else if next_name == "else" {
                self.pos += 1;
                self.skip_to_close();
                let else_body = self.parse_template_body(&["if"])?;
                else_branch = Some(else_body);
            }
        }

        // Skip closing </bx:if> if present
        if self.peek_kind() == Some(TokenKind::ComponentName) {
            let name = self.peek_lexeme().unwrap_or("").to_ascii_lowercase();
            if name == "if" {
                self.pos += 1;
                self.skip_to_close();
            }
        }

        let condition = condition.unwrap_or_else(|| Expression::new(
            ExpressionKind::Literal(Literal::Boolean(true)), line,
        ));

        Ok(Some(Statement::new(
            StatementKind::If { condition, then_branch, else_branch },
            line,
        )))
    }

    fn parse_template_body(&mut self, end_tags: &[&str]) -> Result<Vec<Statement>> {
        let mut stmts = Vec::new();
        loop {
            if let Some(statement) = self.pending.pop() { stmts.push(statement); continue; }
            if self.peek_kind() == Some(TokenKind::ComponentName) {
                let name = self.peek_lexeme().unwrap_or("");
                if end_tags.iter().any(|end| end.eq_ignore_ascii_case(name)) && (self.is_closing_tag() || ["elseif", "else", "catch", "finally", "case", "defaultcase", "cfcatch"].iter().any(|tag| tag.eq_ignore_ascii_case(name))) { break; }
                if self.is_closing_tag() { anyhow::bail!("Unexpected closing component tag: {name}"); }
            }
            if self.peek_kind().is_none() { break; }
            if let Some(stmt) = self.parse_template_statement()? {
                stmts.push(stmt);
            }
        }
        Ok(stmts)
    }

    fn parse_loop_tag(&mut self) -> Result<Option<Statement>> {
        // <bx:loop from="1" to="3" index="i"> / array="#a#" item="x" / list="a,b" item="x" /
        // collection="#struct#" item="key" / condition="expr"
        let line = self.peek_line();
        let (attributes, self_closing) = self.parse_tag_attributes(line)?;
        let body = if self_closing {
            Vec::new()
        } else {
            let body = self.parse_template_body(&["loop"])?;
            self.skip_closing("loop");
            body
        };
        let attribute = |name: &str| attributes.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
        let variable = |name: &str| attribute(name).and_then(|value| literal_text(&value));
        let ident = |name: &str| Expression::new(ExpressionKind::Identifier(name.to_string()), line);

        if let Some(condition) = attribute("condition") {
            let condition = match literal_text(&condition) {
                Some(text) => script_expression(&text, self.filename)?,
                None => condition,
            };
            return Ok(Some(Statement::new(StatementKind::WhileLoop { condition, body }, line)));
        }

        if let (Some(from), Some(to)) = (attribute("from"), attribute("to")) {
            let index = variable("index").ok_or_else(|| anyhow::anyhow!("<bx:loop from/to> requires an index attribute"))?;
            // Unspellable local names keep nested loop state out of the template's variables.
            let cursor = format!("@loop:{}:cursor", self.pos);
            let limit = format!("@loop:{}:limit", self.pos);
            let increment = format!("@loop:{}:step", self.pos);
            let number = |value| Expression::new(ExpressionKind::Literal(Literal::Number(value)), line);
            let binary = |left, operator: &str, right| Expression::new(
                ExpressionKind::Binary { left: Box::new(left), operator: operator.into(), right: Box::new(right) }, line,
            );
            let condition = binary(
                binary(binary(ident(&increment), ">", number(0.0)), "&&", binary(ident(&cursor), "<=", ident(&limit))),
                "||",
                binary(binary(ident(&increment), "<", number(0.0)), "&&", binary(ident(&cursor), ">=", ident(&limit))),
            );
            let update = Expression::new(ExpressionKind::Assignment {
                target: AssignmentTarget::Identifier(cursor.clone()),
                value: Box::new(binary(ident(&cursor), "+", ident(&increment))),
            }, line);
            let mut loop_body = vec![Statement::new(StatementKind::Expression(Expression::new(
                ExpressionKind::Assignment { target: AssignmentTarget::Identifier(index), value: Box::new(ident(&cursor)) }, line,
            )), line)];
            loop_body.extend(body);
            let mut statements = vec![
                Statement::new(StatementKind::VariableDecl { name: cursor, value: number_literal(from) }, line),
                Statement::new(StatementKind::VariableDecl { name: limit, value: number_literal(to) }, line),
                Statement::new(StatementKind::VariableDecl {
                    name: increment,
                    value: attribute("step").map(number_literal).unwrap_or_else(|| number(1.0)),
                }, line),
            ];
            statements.push(Statement::new(StatementKind::ForClassic {
                init: None, condition: Some(condition), update: Some(update), body: loop_body,
            }, line));
            return Ok(Some(Statement::new(StatementKind::If {
                condition: Expression::new(ExpressionKind::Literal(Literal::Boolean(true)), line),
                then_branch: statements, else_branch: None,
            }, line)));
        }

        let collection = if let Some(array) = attribute("array").or_else(|| attribute("collection")) {
            Some(array)
        } else if let Some(list) = attribute("list") {
            let delimiters = attribute("delimiters").unwrap_or_else(|| {
                Expression::new(ExpressionKind::Literal(Literal::String(vec![StringPart::Text(",".to_string())])), line)
            });
            Some(Expression::new(
                ExpressionKind::FunctionCall {
                    base: Box::new(ident("listToArray")),
                    args: vec![
                        Argument { name: None, value: list },
                        Argument { name: None, value: delimiters },
                    ],
                },
                line,
            ))
        } else {
            None
        };
        if let Some(collection) = collection {
            let item = variable("item").or_else(|| variable("index")).ok_or_else(|| anyhow::anyhow!("<bx:loop> requires an item attribute"))?;
            let index = if variable("item").is_some() { variable("index") } else { None };
            return Ok(Some(Statement::new(StatementKind::ForLoop { item, index, collection, body }, line)));
        }

        // `query`, `file` and the other forms have no lowering here, so the loop stays a component.
        let attributes = attributes.into_iter().map(|(key, value)| (
            Expression::new(ExpressionKind::Literal(Literal::String(vec![StringPart::Text(key)])), line), value,
        )).collect();
        Ok(Some(component_statement("loop", attributes, Some(body), line)?))
    }

    fn parse_return_tag(&mut self) -> Result<Option<Statement>> {
        let line = self.peek_line();
        let (text, _) = self.tag_text();
        let expr = if text.is_empty() { None } else {
            self.script(&format!("{text};"))?.into_iter().next().and_then(|s| if let StatementKind::Expression(e) = s.kind { Some(e) } else { None })
        };
        Ok(Some(Statement::new(StatementKind::Return(expr), line)))
    }

    fn parse_break_continue(&mut self, is_break: bool) -> Result<Option<Statement>> {
        let line = self.peek_line();
        self.skip_to_close();
        Ok(Some(Statement::new(
            if is_break { StatementKind::Break(None) } else { StatementKind::Continue(None) }, line,
        )))
    }

    fn parse_try_tag(&mut self) -> Result<Option<Statement>> {
        let line = self.peek_line();
        self.skip_to_close();
        let try_branch = self.parse_template_body(&["catch", "finally", "try"])?;
        let mut catches = Vec::new();
        let mut finally_branch = None;
        // Handle catch blocks
        loop {
            // Whitespace between the catch tags is not output.
            while self.peek_kind() == Some(TokenKind::ContentText) && self.peek_lexeme().is_some_and(|text| text.trim().is_empty()) {
                self.pos += 1;
            }
            if self.peek_kind() == Some(TokenKind::ComponentName) {
                let name = self.peek_lexeme().unwrap_or("").to_ascii_lowercase();
                if name == "catch" {
                    self.pos += 1;
                    let catch_line = self.peek_line();
                    let (attributes, _) = self.parse_tag_attributes(catch_line)?;
                    let types = attributes.iter().find(|(key, _)| key == "type").and_then(|(_, value)| literal_text(value))
                        .filter(|text| !text.eq_ignore_ascii_case("any")).into_iter().collect();
                    let body = self.parse_template_body(&["catch", "finally", "try"])?;
                    self.skip_closing("catch");
                    let exception_var = if self.cfml { "cfcatch" } else { "e" }.to_string();
                    catches.push(CatchBlock { types, exception_var, body });
                    continue;
                }
                if name == "finally" {
                    self.pos += 1;
                    self.skip_to_close();
                    finally_branch = Some(self.parse_template_body(&["try"])?);
                    break;
                }
            }
            break;
        }
        self.skip_closing("try");
        Ok(Some(Statement::new(StatementKind::TryCatch { try_branch, catches, finally_branch }, line)))
    }

    fn parse_switch_tag(&mut self) -> Result<Option<Statement>> {
        // <bx:switch expression="#expr#"> <bx:case value="1">...</bx:case> <bx:defaultcase>...</bx:defaultcase> </bx:switch>
        let line = self.peek_line();
        let (attributes, self_closing) = self.parse_tag_attributes(line)?;
        let value = attributes
            .iter()
            .find(|(key, _)| key == "expression")
            .map(|(_, value)| value.clone())
            .ok_or_else(|| anyhow::anyhow!("<bx:switch> requires an expression attribute"))?;
        let mut cases = Vec::new();
        let mut default_case = None;
        while !self_closing {
            match self.peek_kind() {
                Some(TokenKind::ContentText) => {
                    // Whitespace between the case tags is not output.
                    let text = self.peek_lexeme().unwrap_or("");
                    if !text.trim().is_empty() {
                        anyhow::bail!("Only <bx:case> and <bx:defaultcase> are allowed inside <bx:switch>");
                    }
                    self.pos += 1;
                }
                Some(TokenKind::ComponentName) if !self.is_closing_tag() => {
                    let name = self.advance_lexeme().unwrap_or_default().to_ascii_lowercase();
                    match name.as_str() {
                        "case" => {
                            let case_line = self.peek_line();
                            let (case_attributes, _) = self.parse_tag_attributes(case_line)?;
                            let mut body = self.parse_template_body(&["case"])?;
                            self.skip_closing("case");
                            // Template cases do not fall through.
                            body.push(Statement::new(StatementKind::Break(None), case_line));
                            let attribute = |key: &str| case_attributes.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
                            let value = attribute("value").ok_or_else(|| anyhow::anyhow!("<bx:case> requires a value attribute"))?;
                            // value="a,b" with delimiters="," matches any of the listed values.
                            let delimiters = attribute("delimiters").and_then(|d| literal_text(&d));
                            match (delimiters, literal_text(&value)) {
                                (Some(delimiters), Some(list)) => {
                                    for item in list.split(|c| delimiters.contains(c)) {
                                        let item = Expression::new(
                                            ExpressionKind::Literal(Literal::String(vec![StringPart::Text(item.trim().to_string())])),
                                            case_line,
                                        );
                                        cases.push(SwitchCase { value: number_literal(item), body: body.clone() });
                                    }
                                }
                                _ => cases.push(SwitchCase { value: number_literal(value), body }),
                            }
                        }
                        "defaultcase" => {
                            let default_line = self.peek_line();
                            self.parse_tag_attributes(default_line)?;
                            default_case = Some(self.parse_template_body(&["defaultcase"])?);
                            self.skip_closing("defaultcase");
                        }
                        other => anyhow::bail!("Unexpected <bx:{other}> inside <bx:switch>"),
                    }
                }
                _ => break,
            }
        }
        if !self_closing {
            self.skip_closing("switch");
        }
        Ok(Some(Statement::new(StatementKind::Switch {
            value: number_literal(value),
            cases, default_case,
        }, line)))
    }

    fn parse_include_tag(&mut self) -> Result<Option<Statement>> {
        // <bx:include template="part.bxm">
        let line = self.peek_line();
        let (attributes, self_closing) = self.parse_tag_attributes(line)?;
        let template = attributes
            .into_iter()
            .find(|(key, _)| key == "template")
            .map(|(_, value)| value)
            .ok_or_else(|| anyhow::anyhow!("<bx:include> requires a template attribute"))?;
        if !self_closing {
            self.skip_closing("include");
        }
        Ok(Some(Statement::new(StatementKind::Include(template), line)))
    }

    fn parse_import_tag(&mut self) -> Result<Option<Statement>> {
        let line = self.peek_line();
        self.skip_to_close();
        Ok(Some(Statement::new(StatementKind::Import { path: String::new(), alias: None }, line)))
    }

    fn parse_throw_tag(&mut self) -> Result<Option<Statement>> {
        let line = self.peek_line();
        self.skip_to_close();
        Ok(Some(Statement::new(StatementKind::Throw(None), line)))
    }

    fn parse_simple_tag(&mut self, kind: StatementKind) -> Result<Option<Statement>> {
        let line = self.peek_line();
        self.skip_to_close();
        Ok(Some(Statement::new(kind, line)))
    }

    /// `<cffunction name="f" returntype="string" access="public" hint="...">` with `<cfargument>` tags and a body.
    ///
    /// `name`, `returntype` and `access` set the function. Any other attribute is an annotation, as in
    /// `function f() hint="..."`. Each `<cfargument>` becomes a parameter.
    fn parse_function_tag(&mut self) -> Result<Option<Statement>> {
        let line = self.peek_line();
        let (attributes, self_closing) = self.parse_tag_attributes(line)?;
        let mut body = if self_closing { Vec::new() } else {
            let body = self.parse_template_body(&["function"])?;
            self.skip_closing("function");
            body
        };
        let mut params = Vec::new();
        body.retain(|statement| match tag_argument(statement) {
            Some(param) => { params.push(param); false }
            None => true,
        });
        let mut modifiers = FunctionModifiers::default();
        let mut name = String::new();
        let mut return_type = None;
        for (key, value) in attributes {
            let text = literal_text(&value).unwrap_or_default();
            match key.as_str() {
                "name" => name = text,
                "returntype" => return_type = Some(text),
                "access" => modifiers.access = Some(text),
                _ => modifiers.annotations.push((key, text)),
            }
        }
        modifiers.return_type = return_type.clone();
        Ok(Some(Statement::new(StatementKind::FunctionDecl {
            name,
            attributes: vec![],
            modifiers,
            return_type,
            params,
            body: FunctionBody::Block(body),
        }, line)))
    }

    /// `<cfcomponent extends="Base" accessors="true">` and `<cfinterface>` with `<cfproperty>` tags, functions and
    /// statements in the body.
    ///
    /// `extends`, `implements` and `accessors` set the class and any other attribute is an annotation.
    fn parse_class_tag(&mut self, interface: bool) -> Result<Option<Statement>> {
        let line = self.peek_line();
        let tag = if interface { "interface" } else { "component" };
        let (attributes, self_closing) = self.parse_tag_attributes(line)?;
        let body = if self_closing { Vec::new() } else {
            let body = self.parse_template_body(&[tag])?;
            self.skip_closing(tag);
            body
        };
        let text = |key: &str| attributes.iter().find(|(name, _)| name == key).and_then(|(_, value)| literal_text(value));
        if interface {
            let extends = text("extends").map(|list| list.split(',').map(|name| name.trim().to_string()).collect()).unwrap_or_default();
            return Ok(Some(Statement::new(StatementKind::InterfaceDecl { name: String::new(), extends, members: body }, line)));
        }
        let mut members = Vec::new();
        for statement in body {
            match tag_property(&statement) {
                Some(property) => members.push(ClassMember::Property(property)),
                None => members.push(ClassMember::Statement(statement)),
            }
        }
        let extra = attributes.iter()
            .filter(|(key, _)| !matches!(key.as_str(), "extends" | "implements" | "accessors"))
            .map(|(key, value)| Attribute { name: key.clone(), args: vec![Argument { name: None, value: value.clone() }] })
            .collect();
        Ok(Some(Statement::new(StatementKind::ClassDecl {
            name: String::new(),
            attributes: extra,
            modifiers: ClassModifiers::default(),
            extends: text("extends"),
            accessors: text("accessors").is_none_or(|value| !value.eq_ignore_ascii_case("false")),
            implements: text("implements").map(|list| list.split(',').map(|name| name.trim().to_string()).collect()).unwrap_or_default(),
            members,
        }, line)))
    }

    fn collect_text_until(&mut self, end_kind: TokenKind) -> String {
        let mut text = String::new();
        while self.pos < self.tokens.len() && self.peek_kind() != Some(end_kind) {
            if let Some(lexeme) = self.advance_lexeme() {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(&lexeme);
            } else {
                break;
            }
        }
        text
    }

    fn skip_expected(&mut self, kind: TokenKind) {
        if self.peek_kind() == Some(kind) {
            self.pos += 1;
        }
    }

    fn is_closing_tag(&self) -> bool {
        self.tokens.get(self.pos).is_some_and(|token| self.source[..token.span.start].rsplit_once('<').is_some_and(|(_, prefix)| prefix.starts_with('/')))
    }

    fn skip_closing(&mut self, name: &str) {
        if self.peek_kind() == Some(TokenKind::ComponentName)
            && self.peek_lexeme().is_some_and(|tag| tag.eq_ignore_ascii_case(name))
        {
            self.pos += 1;
            self.skip_to_close();
        }
    }
    fn skip_to_close(&mut self) {
        while self.pos < self.tokens.len() {
            match self.peek_kind() {
                Some(TokenKind::ComponentClose) | Some(TokenKind::ComponentSelfClose) => {
                    self.pos += 1;
                    return;
                }
                _ => { self.pos += 1; }
            }
        }
    }

}

pub(super) fn component_statement(name: &str, attributes: Vec<(Expression, Expression)>, body: Option<Vec<Statement>>, line: u32) -> Result<Statement> {
    if name.eq_ignore_ascii_case("log") {
        return log_component(attributes, body, line);
    }
    Ok(Statement::new(StatementKind::Component { name: name.into(), attributes, body }, line))
}

/// `<bx:log text="" type="" log="" application="" />` is a call to `writeLog()`, so the component and the
/// function share one implementation (and tree-shaking keeps `writeLog` when only the component is used).
///
/// Each attribute becomes a named argument, so `text`, `type`, `log`, `application` and `file` mean what they do in
/// `writeLog()`.
///
/// # Errors
///
/// Fails for a body (the component takes its message from `text`) and for an unknown attribute name.
fn log_component(attributes: Vec<(Expression, Expression)>, body: Option<Vec<Statement>>, line: u32) -> Result<Statement> {
    if body.is_some_and(|body| !body.is_empty()) {
        anyhow::bail!("The log component does not take a body; use its text attribute");
    }
    let mut args = Vec::new();
    for (key, value) in attributes {
        let key = literal_text(&key).unwrap_or_default().to_ascii_lowercase();
        if !matches!(key.as_str(), "text" | "type" | "log" | "application" | "file") {
            anyhow::bail!("Unknown attribute [{key}] for the log component; it takes text, type, log, application and file");
        }
        args.push(Argument { name: Some(key), value });
    }
    let base = Box::new(Expression::new(ExpressionKind::Identifier("writeLog".into()), line));
    let call = Expression::new(ExpressionKind::FunctionCall { base, args }, line);
    Ok(Statement::new(StatementKind::Expression(call), line))
}

/// The parameter a `<cfargument>` tag declares, when `statement` is one.
///
/// `name`, `type`, `required` and `default` set the parameter. Other attributes, such as `hint`, are not kept.
fn tag_argument(statement: &Statement) -> Option<FunctionParam> {
    let StatementKind::Component { name, attributes, .. } = &statement.kind else { return None };
    if !name.eq_ignore_ascii_case("argument") { return None; }
    let attribute = |key: &str| attributes.iter()
        .find(|(name, _)| literal_text(name).is_some_and(|name| name.eq_ignore_ascii_case(key)))
        .map(|(_, value)| value.clone());
    let text = |key: &str| attribute(key).and_then(|value| literal_text(&value));
    Some(FunctionParam {
        name: text("name").unwrap_or_default(),
        type_name: text("type"),
        required: text("required").is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "yes" | "")),
        default_value: attribute("default"),
    })
}

/// The property a `<cfproperty>` tag declares, when `statement` is one.
fn tag_property(statement: &Statement) -> Option<PropertyDeclaration> {
    let StatementKind::Component { name, attributes, .. } = &statement.kind else { return None };
    if !name.eq_ignore_ascii_case("property") { return None; }
    let span = statement.span.unwrap_or(Span { start: 0, end: 0, line: statement.line, col: 1 });
    let annotations: Vec<_> = attributes.iter().map(|(key, value)| PropertyAnnotation {
        key: literal_text(key).unwrap_or_default(),
        key_span: span,
        value: Some(value.clone()),
        span,
    }).collect();
    let name = annotations.iter()
        .find(|annotation| annotation.key.eq_ignore_ascii_case("name"))
        .and_then(|annotation| annotation.value.as_ref().and_then(literal_text))?;
    Some(PropertyDeclaration { name, annotations, span })
}

/// The text of a plain string literal such as `"i"` in `index="i"`.
fn literal_text(expression: &Expression) -> Option<String> {
    match &expression.kind {
        ExpressionKind::Literal(Literal::String(parts)) => match parts.as_slice() {
            [StringPart::Text(text)] => Some(text.clone()),
            [] => Some(String::new()),
            _ => None,
        },
        _ => None,
    }
}

/// `from="1"` is the number 1; interpolated or computed values pass through.
fn number_literal(expression: Expression) -> Expression {
    match literal_text(&expression).and_then(|text| text.trim().parse::<f64>().ok()) {
        Some(number) => Expression::new(ExpressionKind::Literal(Literal::Number(number)), expression.line),
        None => expression,
    }
}

fn script_expression(text: &str, filename: Option<&str>) -> Result<Expression> {
    let ast = crate::parser::parse(&format!("{text};"), filename)?;
    match ast.into_iter().next() {
        Some(Statement { kind: StatementKind::Expression(expression), .. }) => Ok(expression),
        _ => anyhow::bail!("Invalid expression: {text}"),
    }
}

fn decode_template_text(text: &str) -> String {
    text.replace("##", "#")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_literal_text() {
        let ast = parse_template("hello", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(ast[0].kind, StatementKind::BufferOutput(_)));
    }

    #[test]
    fn parse_set_tag() {
        let ast = parse_template("<bx:set x = 10>", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(ast[0].kind, StatementKind::Expression(_)));
    }

    #[test]
    fn parse_if_tag() {
        let ast = parse_template("<bx:if x GT 5>big<bx:else>small</bx:if>", None).unwrap();
        assert_eq!(ast.len(), 1);
        assert!(matches!(ast[0].kind, StatementKind::If { .. }));
    }

    #[test]
    fn parse_if_elseif_else() {
        let ast = parse_template("<bx:if x GT 10>big<bx:elseif x GT 5>med<bx:else>small</bx:if>", None).unwrap();
        assert_eq!(ast.len(), 1);
    }

    fn cf(source: &str) -> Vec<Statement> {
        parse_cf_template(source, None).unwrap_or_else(|error| panic!("{source}\n{error}"))
    }

    #[test]
    fn a_cf_set_keeps_the_whole_expression() {
        let ast = cf("<cfset x = { a: [ 1, 2 ], b: \"#y#\" } />");
        let StatementKind::Expression(Expression { kind: ExpressionKind::Assignment { value, .. }, .. }) = &ast[0].kind else { panic!("{:?}", ast[0].kind) };
        assert!(matches!(value.kind, ExpressionKind::Literal(Literal::Struct(_))));
    }

    #[test]
    fn cf_tags_are_not_case_sensitive() {
        let ast = cf("<cfIF x GT 5>big<cfELSEIF x GT 1>med<cfELSE>small</cfIF>");
        assert!(matches!(&ast[0].kind, StatementKind::If { else_branch: Some(_), .. }));
    }

    #[test]
    fn a_cf_function_has_a_name_arguments_and_annotations() {
        let ast = cf("<cffunction name=\"f\" access=\"private\" returntype=\"string\" hint=\"h\"><cfargument name=\"a\" type=\"numeric\" required=\"true\" default=\"1\"><cfargument name=\"b\"><cfreturn a></cffunction>");
        let StatementKind::FunctionDecl { name, modifiers, return_type, params, body, .. } = &ast[0].kind else { panic!("{:?}", ast[0].kind) };
        assert_eq!(name, "f");
        assert_eq!(modifiers.access.as_deref(), Some("private"));
        assert_eq!(modifiers.annotations, vec![("hint".to_string(), "h".to_string())]);
        assert_eq!(return_type.as_deref(), Some("string"));
        assert_eq!(params.len(), 2);
        assert_eq!((params[0].name.as_str(), params[0].type_name.as_deref(), params[0].required), ("a", Some("numeric"), true));
        assert!(params[0].default_value.is_some() && !params[1].required);
        let FunctionBody::Block(body) = body else { panic!() };
        assert!(matches!(body[0].kind, StatementKind::Return(Some(_))));
    }

    #[test]
    fn a_cf_component_has_properties_and_functions() {
        let ast = cf("<cfcomponent extends=\"a.B\" implements=\"I,J\" accessors=\"true\" hint=\"x\"><cfproperty name=\"p\" type=\"string\"><cffunction name=\"f\"></cffunction></cfcomponent>");
        let StatementKind::ClassDecl { extends, implements, members, attributes, .. } = &ast[0].kind else { panic!("{:?}", ast[0].kind) };
        assert_eq!(extends.as_deref(), Some("a.B"));
        assert_eq!(implements, &vec!["I".to_string(), "J".to_string()]);
        assert_eq!(attributes[0].name, "hint");
        assert!(matches!(&members[0], ClassMember::Property(property) if property.name == "p"));
        assert!(matches!(&members[1], ClassMember::Statement(Statement { kind: StatementKind::FunctionDecl { .. }, .. })));
    }

    #[test]
    fn a_cf_catch_names_its_type_and_variable() {
        let ast = cf("<cftry>a<cfcatch type=\"MyError\">b</cfcatch><cfcatch>c</cfcatch></cftry>");
        let StatementKind::TryCatch { catches, .. } = &ast[0].kind else { panic!("{:?}", ast[0].kind) };
        assert_eq!(catches.len(), 2);
        assert_eq!(catches[0].types, vec!["MyError".to_string()]);
        assert_eq!(catches[0].exception_var, "cfcatch");
        assert!(catches[1].types.is_empty());
    }

    #[test]
    fn a_cfscript_island_is_cfml_script() {
        let ast = cf("<cfscript>assert( true, \"m\" );</cfscript>");
        assert!(matches!(&ast[0].kind, StatementKind::Expression(_)));
    }

    #[test]
    fn body_less_cf_tags_need_no_closing_tag() {
        let ast = cf("<cfparam name=\"x\" default=\"1\"><cfset y = 2><cfdump var=\"#y#\">");
        assert!(matches!(&ast[0].kind, StatementKind::Component { name, body: None, .. } if name == "param"));
        assert_eq!(ast.len(), 3);
    }

    #[test]
    fn a_quoted_greater_than_does_not_end_a_cf_tag() {
        let ast = cf("<cfset buffer.append( \"<#a#>#b#</#a#>\" )>after");
        assert_eq!(ast.len(), 2);
        assert!(matches!(&ast[0].kind, StatementKind::Expression(_)));
    }

    #[test]
    fn a_cf_loop_without_a_lowering_stays_a_component() {
        let ast = cf("<cfloop query=\"q\" startrow=\"1\">a</cfloop>");
        assert!(matches!(&ast[0].kind, StatementKind::Component { name, body: Some(_), .. } if name == "loop"));
    }

    #[test]
    fn whitespace_between_catch_and_the_closing_try_is_ignored() {
        let ast = cf("<cftry>\n<cfset a = 1>\n<cfcatch>\nx\n</cfcatch>\n</cftry>after");
        assert_eq!(ast.len(), 2);
        assert!(matches!(&ast[0].kind, StatementKind::TryCatch { catches, .. } if catches.len() == 1));
    }
}
