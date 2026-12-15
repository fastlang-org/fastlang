pub mod control;
pub mod module_decl;
pub mod var_decl;

pub use var_decl::RhsValue;

use crate::frontend::lexer::token::TokenKind;
use crate::frontend::parser::ast::*;
use crate::frontend::parser::parser::Parser;

impl Parser {
    fn parse_attributes(&mut self) -> Result<Vec<Attribute>, String> {
        let mut attributes = Vec::new();
        while self.peek().kind == TokenKind::Hash
            && self.peek_ahead(1).map(|t| &t.kind) == Some(&TokenKind::LBracket)
        {
            let token = self.peek().clone();
            let span = token.span;
            self.advance();
            self.advance();
            if self.peek().kind == TokenKind::RBracket {
                return Err(format!(
                    "Syntax Error: empty attribute '#[]' at line {}, column {} (span {}..{})",
                    token.line, token.column, span.lo, span.hi
                ));
            }
            let name = self.get_identifier("Expected attribute name")?;
            let mut args = Vec::new();
            let mut binding = None;
            if self.peek().kind == TokenKind::LParen {
                self.advance();
                while !self.is_at_end() && self.peek().kind != TokenKind::RParen {
                    // `#[attribute(item : fn)]` / `#[attribute(_ : [fn, struct])]`
                    // carry a target binding instead of expression arguments.
                    if name == "attribute"
                        && matches!(
                            self.peek().kind,
                            TokenKind::Identifier(_) | TokenKind::Underscore
                        )
                        && self.peek_ahead(1).map(|t| &t.kind) == Some(&TokenKind::Colon)
                    {
                        let item_name = match self.peek().kind.clone() {
                            TokenKind::Identifier(id) => id,
                            _ => "_".to_string(),
                        };
                        self.advance();
                        self.consume(TokenKind::Colon, "Expected ':' after attribute item binding")?;
                        let mut targets = Vec::new();
                        if self.peek().kind == TokenKind::LBracket {
                            self.advance();
                            while !self.is_at_end() && self.peek().kind != TokenKind::RBracket {
                                targets.push(self.attribute_target_name()?);
                                if self.peek().kind == TokenKind::Comma {
                                    self.advance();
                                } else if self.peek().kind != TokenKind::RBracket {
                                    return Err(
                                        "Syntax Error: expected ',' or ']' in attribute targets"
                                            .to_string(),
                                    );
                                }
                            }
                            self.consume(
                                TokenKind::RBracket,
                                "Expected ']' after attribute targets",
                            )?;
                        } else {
                            targets.push(self.attribute_target_name()?);
                        }
                        if binding.replace((item_name, targets)).is_some() {
                            return Err(
                                "Syntax Error: duplicate target binding in #[attribute]"
                                    .to_string(),
                            );
                        }
                    } else {
                        args.push(self.parse_expression()?);
                    }
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                    } else if self.peek().kind != TokenKind::RParen {
                        return Err(
                            "Syntax Error: expected ',' or ')' in attribute arguments".to_string()
                        );
                    }
                }
                self.consume(TokenKind::RParen, "Expected ')' after attribute arguments")?;
            }
            self.consume(TokenKind::RBracket, "Expected ']' after attribute")?;
            attributes.push(Attribute {
                name,
                args,
                span,
                binding,
            });
        }
        Ok(attributes)
    }

    fn attach_attributes(
        &mut self,
        mut decl: Decl,
        attributes: Vec<Attribute>,
    ) -> Result<Decl, String> {
        match &mut decl {
            Decl::StructDecl {
                attributes: slot, ..
            }
            | Decl::ImplDecl {
                attributes: slot, ..
            }
            | Decl::EnumDecl {
                attributes: slot, ..
            }
            | Decl::FnDecl {
                attributes: slot, ..
            }
            | Decl::DefineDecl {
                attributes: slot, ..
            }
            | Decl::MacroDecl {
                attributes: slot, ..
            } => *slot = attributes.clone(),
            _ => {
                return Err(
                    "Syntax Error: attributes are not supported on this declaration".to_string(),
                );
            }
        }
        if let Decl::MacroDecl { .. } = &mut decl {
            if let Some(Decl::MacroDecl { name, .. }) = self.macro_patterns.last()
                && let Decl::MacroDecl {
                    name: decl_name, ..
                } = &decl
                && name == decl_name
            {
                self.macro_patterns.pop();
            }
            self.validate_macro_definition(&decl)?;
            self.push_macro_pattern(decl.clone());
        }
        Ok(decl)
    }

    fn is_user_attribute_decl_ahead(&self) -> bool {
        matches!(&self.peek().kind, TokenKind::Identifier(name) if name == "attribute")
            && matches!(self.peek_ahead(1).map(|token| &token.kind), Some(TokenKind::Identifier(_)))
            && matches!(
                self.peek_ahead(2).map(|token| &token.kind),
                Some(TokenKind::LParen | TokenKind::For)
            )
    }

    fn parse_user_attribute_decl(&mut self) -> Result<Decl, String> {
        self.advance(); // contextual identifier `attribute`
        let name = self.get_identifier("Expected user attribute name")?;
        let mut params = Vec::new();
        if self.peek().kind == TokenKind::LParen {
            self.advance();
            while !self.is_at_end() && self.peek().kind != TokenKind::RParen {
                let is_variadic = if self.peek().kind == TokenKind::DotDotDot {
                    self.advance();
                    true
                } else {
                    false
                };
                let param_name = self.get_identifier("Expected user-attribute parameter name")?;
                self.consume(TokenKind::Colon, "Expected ':' after user-attribute parameter")?;
                let type_node = self.parse_type()?;
                params.push(Param {
                    name: param_name,
                    type_node,
                    default_value: None,
                    is_variadic,
                });
                if self.peek().kind == TokenKind::Comma {
                    if is_variadic {
                        return Err("Syntax Error: variadic user-attribute parameter must be last".into());
                    }
                    self.advance();
                } else if self.peek().kind != TokenKind::RParen {
                    return Err("Syntax Error: expected ',' or ')' in user-attribute parameters".into());
                }
            }
            self.consume(TokenKind::RParen, "Expected ')' after user-attribute parameters")?;
        }
        self.consume(TokenKind::For, "Expected 'for' after user-attribute signature")?;
        let item_binding = match self.peek().kind.clone() {
            TokenKind::Identifier(id) => {
                self.advance();
                id
            }
            TokenKind::Underscore => {
                self.advance();
                "_".to_string()
            }
            _ => return Err("Expected item binding after 'for'".to_string()),
        };
        self.consume(TokenKind::Colon, "Expected ':' before user-attribute targets")?;
        self.consume(TokenKind::LBracket, "Expected '[' before user-attribute targets")?;
        let mut targets = Vec::new();
        while !self.is_at_end() && self.peek().kind != TokenKind::RBracket {
            targets.push(self.attribute_target_name()?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else if self.peek().kind != TokenKind::RBracket {
                return Err("Syntax Error: expected ',' or ']' in user-attribute targets".into());
            }
        }
        self.consume(TokenKind::RBracket, "Expected ']' after user-attribute targets")?;
        if targets.is_empty() {
            return Err("Syntax Error: user attribute must declare at least one target".into());
        }
        self.consume(TokenKind::Arrow, "Expected '->' before user-attribute body")?;
        self.consume(TokenKind::LBrace, "Expected '{' to open user-attribute body")?;
        let mut body = Vec::new();
        while !self.is_at_end() && self.peek().kind != TokenKind::RBrace {
            let start = self.current;
            if let Some(stmt) = self.parse_statement(ScopeType::Block)? {
                body.push(stmt);
            } else if start == self.current && !self.is_at_end() {
                self.advance();
            }
        }
        self.consume(TokenKind::RBrace, "Expected '}' to close user-attribute body")?;
        if self.peek().kind == TokenKind::SemiColon {
            self.advance();
        }
        Ok(crate::middle_end::interpreter::eval::user_attributes::encode_attribute_definition(
            name,
            item_binding,
            targets,
            params,
            body,
        ))
    }

    /// Parse one target name inside `#[attribute(item : ...)]` bindings and
    /// `attribute ... for item : [...]` target lists (`fn`, `struct`, ...).
    fn attribute_target_name(&mut self) -> Result<String, String> {
        let token = self.advance().kind.clone();
        let target = match token {
            TokenKind::TypeStruct => "struct".to_string(),
            TokenKind::TypeObject => "object".to_string(),
            TokenKind::TypeBlock => "block".to_string(),
            TokenKind::Identifier(id) => id,
            other => other
                .type_keyword()
                .map(str::to_string)
                .unwrap_or_else(|| other.as_str().to_string()),
        };
        if target == "error" || target.is_empty() {
            return Err("Syntax Error: expected a target name in attribute targets".into());
        }
        Ok(target)
    }

    pub(crate) fn parse_statement(&mut self, scope: ScopeType) -> Result<Option<Stmt>, String> {
        if self.peek().kind == TokenKind::Hash
            && self.peek_ahead(1).map(|t| &t.kind) == Some(&TokenKind::LBracket)
        {
            let attributes = self.parse_attributes()?;
            if attributes.is_empty() {
                return Err("Syntax Error: expected an attribute inside '#[]'".to_string());
            }
            let statement = self.parse_statement(scope)?;
            if let Some(Stmt::Declaration(decl)) = statement {
                return Ok(Some(Stmt::Declaration(
                    self.attach_attributes(decl, attributes)?,
                )));
            }
            return Err(
                "Syntax Error: attributes can only be attached to declarations".to_string(),
            );
        }
        // Tuple walrus destructure: `(res, ok) := divide(10, 2);`
        if self.peek().kind == TokenKind::LParen && self.is_tuple_walrus_ahead() {
            return self.parse_tuple_walrus_decl(scope);
        }
        // Struct spread statement inside an object literal: `...source`
        // optionally followed by a `,`/`;` separator.
        if self.peek().kind == TokenKind::DotDotDot {
            let spread_token = self.advance().clone();
            let src = self.parse_expression()?;
            if matches!(self.peek().kind, TokenKind::Comma | TokenKind::SemiColon) {
                self.advance();
            }
            return Ok(Some(Stmt::ExpressionStmt(Expr::Spread {
                operand: Box::new(src),
                line: spread_token.line,
                column: spread_token.column,
            })));
        }
        if self.is_user_attribute_decl_ahead() {
            return self
                .parse_user_attribute_decl()
                .map(Stmt::Declaration)
                .map(Some);
        }
        // General pattern-driven macro matching: any registered macro pattern
        // may start with the current token (keyword, operator, or leading
        // parameter). Failed matches restore the parser position, so blocks,
        // struct literals, and control-flow statements fall through to the
        // normal dispatch below unchanged.
        // Built-in label directives are parsed below and must not be captured
        // by an imported `@[label]#{...}` macro pattern.
        if !matches!(
            &self.peek().kind,
            TokenKind::LabelName(label)
                if label.eq_ignore_ascii_case("@compile")
                    || label.eq_ignore_ascii_case("@sys")
                    || label.eq_ignore_ascii_case("@dependency")
        ) && let Some(stmt) = self.try_match_macro_statement()?
        {
            return Ok(Some(stmt));
        }
        // Migration diagnostic for the removed `set` keyword.
        if let TokenKind::Identifier(n) = &self.peek().kind {
            if n == "set" {
                let next = self.tokens.get(self.current + 1).map(|t| &t.kind);
                let looks_like_old_set =
                    matches!(next, Some(TokenKind::Identifier(_)) | Some(TokenKind::Dot));
                if looks_like_old_set {
                    return Err(
                        "the 'set' keyword has been removed; use plain assignment 'x = y;' for reassignment, 'fn name(...) -> ret;' for declarations, or '[+N];' for enum steps"
                            .to_string(),
                    );
                }
            }
        }
        let result: Result<crate::frontend::parser::ast::Stmt, String> = match &self.peek().kind {
            TokenKind::SemiColon => {
                self.advance();
                return Ok(None);
            }
            TokenKind::DoubleLBrace => {
                let expr = self.parse_inplace_block()?;
                if self.peek().kind == TokenKind::SemiColon {
                    self.advance();
                }
                return Ok(Some(Stmt::ExpressionStmt(expr)));
            }

            TokenKind::Import => self.parse_import_stmt().map(Stmt::Declaration),
            TokenKind::Public => self.parse_exported_stmt().map(Stmt::Declaration),
            TokenKind::Extern => self.parse_extern_decl().map(Stmt::Declaration),
            TokenKind::Define => self.parse_define_stmt(false).map(Stmt::Declaration),
            TokenKind::Const => {
                if self.tokens.get(self.current + 1).map(|t| &t.kind) == Some(&TokenKind::LBrace) {
                    self.advance(); // consume 'const'
                    self.parse_object_destructure_decl(Editability::NotEditable, scope)
                } else if self.is_named_destructure_start_at(self.current + 1) {
                    self.advance(); // consume 'const'
                    self.parse_named_destructure_decl(Editability::NotEditable, scope)
                } else {
                    self.advance(); // consume 'const'
                    self.parse_var_decl_statement_with_const(scope, true)
                }
            }
            TokenKind::TypeInt(_)
            | TokenKind::TypeUInt(_)
            | TokenKind::TypeUSize
            | TokenKind::TypeISize
            | TokenKind::TypeFloat(_)
            | TokenKind::TypeChar
            | TokenKind::TypeUChar
            | TokenKind::TypeStr
            | TokenKind::TypeUStr
            | TokenKind::TypeBool
            | TokenKind::TypeVoid => {
                if let Some(next) = self.tokens.get(self.current + 1) {
                    if let TokenKind::Identifier(_) = next.kind {
                        if let Some(after) = self.tokens.get(self.current + 2) {
                            if after.kind == TokenKind::LParen || after.kind == TokenKind::Less {
                                return self.parse_fn_decl().map(Stmt::Declaration).map(Some);
                            }
                        }
                    }
                }
                self.parse_var_decl_statement(scope)
            }
            TokenKind::TypeFn
            | TokenKind::TypeLambda
            | TokenKind::TypeNumber
            | TokenKind::TypeType
            | TokenKind::TypeAuto => self.parse_var_decl_statement(scope),

            TokenKind::TypeFunction => {
                if let Some(next) = self.tokens.get(self.current + 1) {
                    if next.kind == TokenKind::DoubleColon {
                        if let Some(sub) = self.tokens.get(self.current + 2) {
                            if matches!(sub.kind, TokenKind::Fn | TokenKind::TypeFn) {
                                self.advance(); // consume 'function'
                                self.advance(); // consume '::'
                                return self.parse_fn_decl().map(Stmt::Declaration).map(Some);
                            }
                        }
                    } else if let TokenKind::Identifier(_) = next.kind {
                        if let Some(after) = self.tokens.get(self.current + 2) {
                            if after.kind == TokenKind::LParen || after.kind == TokenKind::Less {
                                self.advance(); // consume 'function', identifier is function name
                                return self.parse_fn_decl().map(Stmt::Declaration).map(Some);
                            }
                        }
                    }
                }
                self.parse_var_decl_statement(scope)
            }

            TokenKind::TypeObject => {
                if let Some(next) = self.tokens.get(self.current + 1) {
                    if next.kind == TokenKind::DoubleColon {
                        self.advance(); // consume 'object'
                        self.advance(); // consume '::'
                        match self.peek().kind {
                            TokenKind::TypeStruct => {
                                return self.parse_struct_decl().map(Stmt::Declaration).map(Some);
                            }
                            TokenKind::TypeBluePrint => {
                                return self
                                    .parse_blueprint_decl()
                                    .map(Stmt::Declaration)
                                    .map(Some);
                            }
                            TokenKind::TypeEnum => {
                                return self.parse_enum_decl().map(Stmt::Declaration).map(Some);
                            }
                            TokenKind::Identifier(ref id) if id == "namespace" => {
                                self.advance(); // consume 'namespace'
                                return self
                                    .parse_namespace_decl()
                                    .map(Stmt::Declaration)
                                    .map(Some);
                            }
                            _ => {}
                        }
                    } else if let TokenKind::Identifier(_) = next.kind {
                        if let Some(after) = self.tokens.get(self.current + 2) {
                            if after.kind == TokenKind::DoubleColon {
                                self.advance(); // consume 'object'
                                return self
                                    .parse_namespace_decl()
                                    .map(Stmt::Declaration)
                                    .map(Some);
                            } else if after.kind == TokenKind::Assign {
                                if let Some(after_assign) = self.tokens.get(self.current + 3) {
                                    if after_assign.kind == TokenKind::LBrace {
                                        self.advance(); // consume 'object'
                                        return self
                                            .parse_blueprint_decl()
                                            .map(Stmt::Declaration)
                                            .map(Some);
                                    }
                                }
                            } else if after.kind == TokenKind::LBrace {
                                self.advance(); // consume 'object'
                                return self.parse_enum_decl().map(Stmt::Declaration).map(Some);
                            }
                        }
                    }
                }
                self.parse_var_decl_statement(scope)
            }

            TokenKind::Using => self.parse_using_stmt(),

            TokenKind::TypeBluePrint
            | TokenKind::Impl
            | TokenKind::Fn
            | TokenKind::TypeStruct
            | TokenKind::TypeEnum
            | TokenKind::TypeBlock
            | TokenKind::TypeMacro
            | TokenKind::Del => {
                if !matches!(
                    scope,
                    ScopeType::Global
                        | ScopeType::Struct
                        | ScopeType::Blueprint
                        | ScopeType::Handle
                        | ScopeType::Label
                        | ScopeType::Block
                        | ScopeType::Fn
                        | ScopeType::Impl
                ) {
                    return Err(format!(
                        "Syntax Error: {:?} declarations are not allowed in this scope",
                        self.peek().kind
                    ));
                }
                match self.peek().kind {
                    TokenKind::TypeBluePrint => self.parse_blueprint_decl().map(Stmt::Declaration),
                    TokenKind::Impl => self.parse_impl_decl().map(Stmt::Declaration),
                    TokenKind::Fn => {
                        if self.peek().kind == TokenKind::Fn
                            && self
                                .peek_ahead(1)
                                .map(|t| t.kind == TokenKind::LParen)
                                .unwrap_or(false)
                        {
                            self.parse_expression_stmt()
                        } else {
                            self.parse_fn_decl().map(Stmt::Declaration)
                        }
                    }
                    TokenKind::TypeStruct => self.parse_struct_decl().map(Stmt::Declaration),
                    TokenKind::TypeEnum => self.parse_enum_decl().map(Stmt::Declaration),
                    TokenKind::TypeBlock => self.parse_block_scope_decl().map(Stmt::Declaration),
                    TokenKind::TypeMacro => self.parse_macro_decl().map(Stmt::Declaration),
                    TokenKind::Del => self.parse_del_stmt(),
                    _ => unreachable!(),
                }
            }

            TokenKind::If
            | TokenKind::For
            | TokenKind::Loop
            | TokenKind::While
            | TokenKind::Do
            | TokenKind::Match => {
                if !matches!(
                    scope,
                    ScopeType::Global
                        | ScopeType::Fn
                        | ScopeType::Blueprint
                        | ScopeType::Block
                        | ScopeType::Label
                        | ScopeType::Handle
                ) {
                    return Err(format!(
                        "Syntax Error: {:?} is not allowed in this scope",
                        self.peek().kind
                    ));
                }
                match self.peek().kind {
                    TokenKind::If => self.parse_if_stmt(),
                    TokenKind::For => self.parse_for_stmt(),
                    TokenKind::Loop => self.parse_loop_stmt(),
                    TokenKind::While => self.parse_while_stmt(),
                    TokenKind::Do => self.parse_do_while_stmt(),
                    TokenKind::Match => self.parse_switch_stmt(),
                    _ => unreachable!(),
                }
            }

            TokenKind::Leave => {
                self.advance();
                if self.peek().kind == TokenKind::If {
                    self.advance();
                    let cond = self.parse_postfix_condition()?;
                    self.consume(TokenKind::SemiColon, "Expected ';' after postfix if")?;
                    return Ok(Some(Stmt::IfStmt {
                        condition: cond,
                        then_block: vec![Stmt::LeaveStmt],
                        else_block: None,
                    }));
                }
                self.consume(TokenKind::SemiColon, "Expected ';' after leave")?;
                Ok(Stmt::LeaveStmt)
            }

            TokenKind::Yield => self.parse_yield_stmt(),
            TokenKind::Break | TokenKind::Continue => {
                let kind = self.peek().kind.clone();
                self.advance();
                let base_stmt = if kind == TokenKind::Break {
                    Stmt::BreakStmt
                } else {
                    Stmt::ContinueStmt
                };
                if self.peek().kind == TokenKind::If {
                    self.advance();
                    let cond = self.parse_postfix_condition()?;
                    self.consume(TokenKind::SemiColon, "Expected ';' after postfix if")?;
                    return Ok(Some(Stmt::IfStmt {
                        condition: cond,
                        then_block: vec![base_stmt],
                        else_block: None,
                    }));
                }
                self.consume(
                    TokenKind::SemiColon,
                    format!("Expected ';' after {:?}", kind).as_str(),
                )?;
                Ok(base_stmt)
            }

            TokenKind::Return => {
                self.advance();
                if self.peek().kind == TokenKind::In
                    || matches!(&self.peek().kind, TokenKind::Identifier(id) if id == "in")
                {
                    self.advance(); // consume 'in'
                    if self.peek().kind == TokenKind::LBrace {
                        self.advance(); // consume '{'
                        let mut block_stmts = Vec::new();
                        while !self.is_at_end() && self.peek().kind != TokenKind::RBrace {
                            if let Some(s) = self.parse_statement(ScopeType::Block)? {
                                block_stmts.push(s);
                            }
                        }
                        self.consume(TokenKind::RBrace, "Expected '}' after return in block")?;
                        if self.peek().kind == TokenKind::SemiColon {
                            self.advance();
                        }
                        return Ok(Some(Stmt::ReturnStmt(Some(Expr::BlockExpr {
                            statements: block_stmts,
                            final_expr: None,
                        }))));
                    }
                }
                let mut ret_val = None;
                if self.peek().kind != TokenKind::SemiColon && self.peek().kind != TokenKind::If {
                    ret_val = Some(self.parse_expression()?);
                }
                if self.peek().kind == TokenKind::If {
                    self.advance();
                    let cond = self.parse_postfix_condition()?;
                    self.consume(TokenKind::SemiColon, "Expected ';' after postfix if")?;
                    return Ok(Some(Stmt::IfStmt {
                        condition: cond,
                        then_block: vec![Stmt::ReturnStmt(ret_val)],
                        else_block: None,
                    }));
                }
                if self.peek().kind == TokenKind::SemiColon {
                    self.advance();
                } else if self.peek().kind != TokenKind::RBrace
                    && self.peek().kind != TokenKind::Comma
                {
                    return Err("Expected ';' after return statement".to_string());
                }
                Ok(Stmt::ReturnStmt(ret_val))
            }

            TokenKind::Throw => self.parse_throw_stmt(),
            TokenKind::Try => self.parse_try_catch_stmt(),

            TokenKind::LabelName(lbl) if lbl.eq_ignore_ascii_case("@dependency") => {
                let _directive = lbl.clone();
                self.advance(); // consume directive
                let mut block_text = String::new();
                if self.peek().kind == TokenKind::Hash {
                    self.advance(); // consume '#'
                }
                if self.peek().kind == TokenKind::LBrace {
                    self.advance(); // consume '{'
                    let mut depth = 1;
                    while !self.is_at_end() && depth > 0 {
                        if self.peek().kind == TokenKind::LBrace {
                            depth += 1;
                            block_text.push('{');
                        } else if self.peek().kind == TokenKind::RBrace {
                            depth -= 1;
                            if depth == 0 {
                                self.advance(); // consume '}'
                                break;
                            }
                            block_text.push('}');
                        } else {
                            let temp_str;
                            let tok_str = match &self.peek().kind {
                                TokenKind::TemplateText(t) => t.as_str(),
                                other => {
                                    temp_str = other.as_str();
                                    &temp_str
                                }
                            };
                            if !block_text.is_empty()
                                && !block_text.ends_with('\n')
                                && !block_text.ends_with(' ')
                            {
                                block_text.push(' ');
                            }
                            block_text.push_str(tok_str);
                        }
                        self.advance();
                    }
                }
                if self.peek().kind == TokenKind::SemiColon {
                    self.advance();
                }
                // ! remove this shit
                if self.macro_metadata.contains("@dependency")
                    || self.macro_metadata.iter().any(|m| m.contains("dependency"))
                {
                    let macro_name = self
                        .macro_metadata
                        .iter()
                        .find(|m| m.as_str() == "@dependency" || m.contains("dependency"))
                        .cloned()
                        .unwrap_or_else(|| "@dependency".to_string());
                    return Ok(Some(Stmt::ExpressionStmt(Expr::Call {
                        callee: Box::new(Expr::Identifier(macro_name)),
                        args: vec![Expr::LiteralString(block_text.trim().to_string())],
                        generics: vec![],
                    })));
                }
                return Ok(None);
            }

            // `@c::fn(...)` / `@cpp::fn(...)` ABI-namespace calls are
            // expressions; the same spellings are also legal user label
            // names (`@cpp -> { ... }`), so only the `::` form takes this
            // path.
            TokenKind::LabelName(lbl)
                if (lbl.eq_ignore_ascii_case("@c") || lbl.eq_ignore_ascii_case("@cpp"))
                    && self.peek_ahead(1).map(|t| &t.kind) == Some(&TokenKind::DoubleColon) =>
            {
                self.parse_expression_or_reassignment()
            }

            TokenKind::LabelName(lbl)
                if lbl.eq_ignore_ascii_case("@compile") || lbl.eq_ignore_ascii_case("@sys") =>
            {
                if lbl.eq_ignore_ascii_case("@compile") && self.is_compile_validation_ahead() {
                    self.advance(); // consume '@compile'
                    if self.peek().kind == TokenKind::Arrow {
                        self.advance();
                    }
                    self.consume(
                        TokenKind::LBrace,
                        "Expected '{' to open @compile validation body",
                    )?;
                    let mut body = Vec::new();
                    while !self.is_at_end() && self.peek().kind != TokenKind::RBrace {
                        if let Some(s) = self.parse_statement(ScopeType::Block)? {
                            body.push(s);
                        }
                    }
                    self.consume(
                        TokenKind::RBrace,
                        "Expected '}' after @compile validation body",
                    )?;
                    let mut args = Vec::new();
                    if self.peek().kind == TokenKind::LParen {
                        self.advance(); // consume '('
                        if self.peek().kind != TokenKind::RParen {
                            args.push(self.parse_expression()?);
                            while self.peek().kind == TokenKind::Comma {
                                self.advance();
                                args.push(self.parse_expression()?);
                            }
                        }
                        self.consume(
                            TokenKind::RParen,
                            "Expected ')' after @compile validation arguments",
                        )?;
                    }
                    if self.peek().kind == TokenKind::SemiColon {
                        self.advance();
                    }
                    Ok(Stmt::CompileValidation { body, args })
                } else if (self.peek_ahead(1).map(|t| &t.kind) == Some(&TokenKind::DoubleColon)
                    && self.peek_ahead(2).map(|t| &t.kind) == Some(&TokenKind::LBrace))
                    || (matches!(
                        self.peek_ahead(1).map(|t| &t.kind),
                        Some(TokenKind::Identifier(_))
                    ) && self.peek_ahead(2).map(|t| &t.kind) == Some(&TokenKind::DoubleColon)
                        && self.peek_ahead(3).map(|t| &t.kind) == Some(&TokenKind::LBrace))
                {
                    self.parse_directive_decl().map(Stmt::Declaration)
                } else if self.peek_ahead(1).map(|t| &t.kind) == Some(&TokenKind::Arrow)
                    || self.peek_ahead(1).map(|t| &t.kind) == Some(&TokenKind::LBrace)
                {
                    let lbl_name = lbl.clone();
                    Err(format!(
                        "Syntax Error: Expected '::' after '{}' (e.g. '{} :: {{ ... }}')",
                        lbl_name, lbl_name
                    ))
                } else {
                    self.parse_expression_or_reassignment()
                }
            }

            TokenKind::Identifier(_) if self.is_macro_call_start() => {
                self.parse_expression_or_reassignment()
            }
            TokenKind::Identifier(_) if self.is_namespace_decl_start() => {
                self.parse_namespace_decl().map(Stmt::Declaration)
            }

            TokenKind::Identifier(_) if self.is_named_destructure_start() => {
                self.parse_named_destructure_decl(Editability::Editable, scope)
            }
            TokenKind::Identifier(_) if self.is_var_decl_start() => {
                self.parse_var_decl_statement(scope)
            }
            TokenKind::Identifier(_) if self.is_block_decl_start() => {
                self.parse_bare_block_decl().map(Stmt::Declaration)
            }
            TokenKind::Identifier(_) => self.parse_expression_or_reassignment(),

            TokenKind::This if self.peek_ahead(1).map(|t| &t.kind) == Some(&TokenKind::LBrace) => {
                self.advance(); // consume 'this'
                self.advance(); // consume '{'
                let mut stmts = Vec::new();
                while !self.is_at_end() && self.peek().kind != TokenKind::RBrace {
                    if let Some(s) = self.parse_statement(scope.clone())? {
                        stmts.push(s);
                    }
                }
                self.consume(TokenKind::RBrace, "Expected '}' after this scope block")?;
                if self.peek().kind == TokenKind::SemiColon {
                    self.advance();
                }
                Ok(Stmt::ThisBlock(stmts))
            }
            TokenKind::This => self.parse_expression_or_reassignment(),

            TokenKind::Super => {
                if !matches!(
                    scope,
                    ScopeType::Struct | ScopeType::Blueprint | ScopeType::Handle | ScopeType::Label
                ) {
                    return Err("Syntax Error: 'super' is not allowed in this scope".to_string());
                }
                self.parse_expression_or_reassignment()
            }

            TokenKind::In => {
                self.advance(); // consume 'in'
                if self.peek().kind != TokenKind::LBrace {
                    return Err("Expected '{' after 'in' scope injection block".to_string());
                }
                self.advance(); // consume '{'
                let mut stmts = Vec::new();
                while !self.is_at_end() && self.peek().kind != TokenKind::RBrace {
                    if let Some(s) = self.parse_statement(ScopeType::Block)? {
                        stmts.push(s);
                    }
                }
                self.consume(
                    TokenKind::RBrace,
                    "Expected '}' after 'in' scope injection block",
                )?;
                if self.peek().kind == TokenKind::SemiColon {
                    self.advance();
                }
                Ok(Stmt::Splice(stmts))
            }

            TokenKind::Goto => {
                if !matches!(
                    scope,
                    ScopeType::Handle
                        | ScopeType::Label
                        | ScopeType::Fn
                        | ScopeType::Blueprint
                        | ScopeType::Block
                ) {
                    return Err(
                        "Syntax Error: Goto statements are not allowed in this scope".to_string(),
                    );
                }
                self.parse_goto_stmt()
            }
            TokenKind::LBrace if self.is_object_destructure_start() => {
                self.parse_object_destructure_decl(Editability::Editable, scope)
            }
            TokenKind::LBrace => {
                self.advance(); // consume '{'
                let blk = self.parse_block("block".to_string())?;
                self.consume(TokenKind::RBrace, "Expected '}' to close block")?;
                if self.peek().kind == TokenKind::If {
                    self.advance(); // consume 'if'
                    let cond = self.parse_postfix_condition()?;
                    if self.peek().kind == TokenKind::SemiColon {
                        self.advance();
                    }
                    Ok(Stmt::IfStmt {
                        condition: cond,
                        then_block: blk,
                        else_block: None,
                    })
                } else {
                    if self.peek().kind == TokenKind::SemiColon {
                        self.advance();
                    }
                    Ok(Stmt::Block(blk))
                }
            }
            _ => self.parse_expression_stmt(),
        };

        match result {
            Ok(stmt) => Ok(Some(stmt)),
            Err(err) => {
                let err_str = err.to_string();
                let err_msg: String = if err_str.contains("at line ") {
                    if err_str.starts_with("Syntax Error:") {
                        err_str
                    } else {
                        format!("Syntax Error: {}", err_str)
                    }
                } else {
                    let tok = self.peek();
                    let clean = if let Some(stripped) = err_str.strip_prefix("Syntax Error:") {
                        stripped.trim()
                    } else {
                        err_str.trim()
                    };
                    format!(
                        "Syntax Error: {} (at line {}, column {})",
                        clean, tok.line, tok.column
                    )
                };
                self.synchronize();
                Err(err_msg)
            }
        }
    }

    pub(crate) fn get_identifier(&mut self, err_msg: &str) -> Result<String, String> {
        match &self.peek().kind {
            TokenKind::Identifier(n) => {
                let s = n.clone();
                self.advance();
                Ok(s)
            }
            _ => Err(err_msg.to_string()),
        }
    }

    pub(crate) fn get_member_identifier(&mut self, err_msg: &str) -> Result<String, String> {
        match &self.peek().kind {
            TokenKind::Identifier(n) => {
                let s = n.clone();
                self.advance();
                Ok(s)
            }
            TokenKind::New => {
                self.advance();
                Ok("new".to_string())
            }
            TokenKind::Return => {
                self.advance();
                Ok("return".to_string())
            }
            TokenKind::Break => {
                self.advance();
                Ok("break".to_string())
            }
            TokenKind::Continue => {
                self.advance();
                Ok("continue".to_string())
            }
            TokenKind::Leave => {
                self.advance();
                Ok("leave".to_string())
            }
            TokenKind::Yield => {
                self.advance();
                Ok("yield".to_string())
            }
            TokenKind::Throw => {
                self.advance();
                Ok("throw".to_string())
            }
            TokenKind::Share => {
                self.advance();
                Ok("share".to_string())
            }
            TokenKind::Del => {
                self.advance();
                Ok("del".to_string())
            }
            TokenKind::Match => {
                self.advance();
                Ok("match".to_string())
            }
            _ => Err(err_msg.to_string()),
        }
    }

    pub(crate) fn get_handle_identifier(&mut self, err_msg: &str) -> Result<String, String> {
        self.get_member_identifier(err_msg)
    }
}
