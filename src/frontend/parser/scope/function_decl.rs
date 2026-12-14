use crate::frontend::lexer::token::TokenKind;
use crate::frontend::parser::ast::*;
use crate::frontend::parser::parser::Parser;

impl Parser {
    pub(crate) fn parse_fn_decl(&mut self) -> Result<Decl, String> {
        let mut statement_block: Vec<Stmt> = Vec::new();
        let mut labels: Vec<Decl> = Vec::new();
        let mut handle_block: Vec<Decl> = Vec::new();
        let mut params: Vec<Param> = Vec::new();
        let mut return_type: BaseType = BaseType::Unknown;

        let is_abstract = false;
        let mut is_prototype = false;
        if self.peek().kind == TokenKind::Fn {
            self.advance();
        } else if !matches!(self.peek().kind, TokenKind::Identifier(_)) {
            return Err("Expected 'fn'".to_string());
        }
        let name = if self.peek().kind == TokenKind::Undefined {
            self.advance();
            "undefined".to_string()
        } else {
            self.get_member_identifier("Expected function name")?
        };
        if self.peek().kind == TokenKind::Using {
            self.advance();
            let target = self.get_identifier("Expected target function name after 'using'")?;
            self.consume(
                TokenKind::SemiColon,
                "Expected ';' after function alias declaration",
            )?;
            return Ok(Decl::FnAliasDecl {
                visibility: Visibility::Public,
                name,
                target,
            });
        }
        let mut generics: Vec<BaseType> = Vec::new();
        let mut generic_defaults: Vec<(String, BaseType)> = Vec::new();
        if self.peek().kind == TokenKind::Less {
            self.parse_generics(&mut generics, &mut generic_defaults)?;
            for g in &generics {
                if let BaseType::GenericParam(gen_name) = g {
                    self.current_generics.insert(gen_name.clone());
                    self.current_generics
                        .insert(gen_name.trim_start_matches("...").to_string());
                }
            }
        }
        let mut fn_meta: FnType = FnType {
            name: name.clone(),
            generics: generics.clone(),
            params: Vec::new(),
            return_type: return_type.clone(),
            mode: ExecutionMode::Runtime,
        };

        if self.peek().kind == TokenKind::Assign {
            self.advance();
        }
        self.consume(TokenKind::LParen, "Expected '(' after function name")?;
        if self.peek().kind != TokenKind::RParen {
            loop {
                let p_list = self.parse_params_entry()?;
                params.extend(p_list);
                if self.peek().kind == TokenKind::Comma {
                    self.advance();
                    if params.last().is_some_and(|p| p.is_variadic) {
                        return Err(format!(
                            "Syntax Error: variadic parameter must be last at line {}, column {}",
                            self.peek().line,
                            self.peek().column
                        ));
                    }
                } else {
                    break;
                }
            }
        }
        self.consume(TokenKind::RParen, "Expected ')' after function parameters")?;
        if self.peek().kind == TokenKind::Arrow {
            self.advance();
            if !(self.peek().kind == TokenKind::LBrace || self.peek().kind == TokenKind::SemiColon)
            {
                return_type = self.parse_return_type()?;
                if self.peek().kind == TokenKind::Pipe || self.peek().kind == TokenKind::Or {
                    return Err(
                        "Syntax Error: Union types are not supported in return type".to_string()
                    );
                }
            }
        } else if name == "main" {
            return_type = BaseType::Int(Size::S32);
        } else {
            return_type = BaseType::Void;
        }

        if return_type == BaseType::Unknown && name == "main" {
            return_type = BaseType::Int(Size::S32);
        }

        if is_abstract {
            if self.peek().kind == TokenKind::SemiColon {
                self.advance();
            } else if self.peek().kind == TokenKind::LBrace {
                return Err("Syntax Error: Abstract function cannot have a body".to_string());
            }
        } else if self.peek().kind == TokenKind::SemiColon {
            // Body-less prototype: `fn name(params) -> ret;`
            is_prototype = true;
            self.advance();
        } else {
            self.consume(TokenKind::LBrace, "Expected '{' to open function body")?;
            self.fn_body_depth += 1;
            while !self.is_at_end() && self.peek().kind != TokenKind::RBrace {
                // `@c::`/`@cpp::` ABI-namespace calls are expressions, but
                // the same spellings remain legal label names — only bypass
                // label parsing when `::` follows.
                let is_abi_ns_call = matches!(
                    &self.peek().kind,
                    TokenKind::LabelName(label)
                        if label.eq_ignore_ascii_case("@c")
                            || label.eq_ignore_ascii_case("@cpp")
                ) && self.peek_ahead(1).map(|t| &t.kind)
                    == Some(&TokenKind::DoubleColon);
                if !is_abi_ns_call
                    && matches!(
                        &self.peek().kind,
                        TokenKind::LabelName(label)
                            if !label.eq_ignore_ascii_case("@compile")
                                && !label.eq_ignore_ascii_case("@sys")
                                && !label.eq_ignore_ascii_case("@dependency")
                    )
                {
                    let label = self.parse_label_decl(ScopeType::Label)?;
                    if let Decl::LabelDecl { name: label_name, .. } = &label
                        && labels.iter().any(|existing| matches!(existing, Decl::LabelDecl { name: old, .. } if old == label_name))
                    {
                        return Err(format!("Syntax Error: duplicate label '{}' in function '{}'", label_name, name));
                    }
                    labels.push(label);
                    continue;
                }
                if self.peek().kind == TokenKind::Handle {
                    self.advance();
                    if !handle_block.is_empty() {
                        return Err("Syntax Error: a function may contain only one handle block"
                            .to_string());
                    }
                    let fn_type = BaseType::Fn {
                        name: Some(name.clone()),
                        params: params.iter().map(|param| param.type_node.clone()).collect(),
                        return_type: Box::new(return_type.clone()),
                        mode: ExecutionMode::Runtime,
                    };
                    let allowed = self.get_allowed_handle(&fn_type)?;
                    let mut used = Vec::new();
                    handle_block = self.parse_handle_body(&mut used, allowed)?;
                    continue;
                }
                let stmt_start = self.current;
                match self.parse_statement(ScopeType::Fn) {
                    Ok(Some(stmt)) => {
                        self.check_no_higher_level_decl(&stmt, stmt_start)?;
                        if self.peek().kind == TokenKind::RBrace {
                            match &stmt {
                                Stmt::ExpressionStmt(expr) => {
                                    if self.previous(None).kind != TokenKind::SemiColon {
                                        statement_block.push(Stmt::ReturnStmt(Some(expr.clone())));
                                        continue;
                                    }
                                }
                                Stmt::CallStmt(expr) => {
                                    if self.previous(None).kind != TokenKind::SemiColon {
                                        statement_block.push(Stmt::ReturnStmt(Some(expr.clone())));
                                        continue;
                                    }
                                }
                                _ => {}
                            }
                        }
                        statement_block.push(stmt);
                    }
                    Ok(None) => {
                        if !self.is_at_end() && self.peek().kind != TokenKind::RBrace {
                            self.advance();
                        }
                    }
                    Err(err) => return Err(err),
                }
            }
            self.consume(TokenKind::RBrace, "Expected '}' to close statement block")?;
            self.fn_body_depth -= 1;
            if self.peek().kind == TokenKind::SemiColon {
                self.advance(); // consume ';'
            }
        }

        fn_meta.name = name.clone();
        fn_meta.generics = generics.clone();
        fn_meta.params = params.clone();
        fn_meta.return_type = return_type.clone();
        self.fn_metadata.insert(name.clone(), fn_meta);

        for g in &generics {
            if let BaseType::GenericParam(gen_name) = g {
                self.current_generics.remove(gen_name);
                self.current_generics
                    .remove(gen_name.trim_start_matches("..."));
            }
        }

        Ok(Decl::FnDecl {
            attributes: Vec::new(),
            is_inline: false,
            is_instance: false,
            extern_name: None,
            deprecated: None,
            must_use: false,
            visibility: Visibility::Private,
            is_abstract,
            is_prototype,
            name,
            generics,
            generic_defaults,
            params,
            return_type,
            body: statement_block,
            labels,
            handle_block,
        })
    }

    pub(crate) fn parse_block_scope_decl(&mut self) -> Result<Decl, String> {
        self.advance(); // consume 'block'
        let mut return_type = None;
        if self.peek().kind == TokenKind::Less {
            self.advance(); // consume '<'
            return_type = Some(self.parse_type()?);
            self.consume(
                TokenKind::Greater,
                "Expected '>' to close block return type",
            )?;
        }

        let name = self.get_identifier("Expected block name")?;

        if self.peek().kind == TokenKind::Assign {
            self.advance(); // consume '='
        }

        if self.peek().kind == TokenKind::LParen {
            self.advance();
            self.consume(TokenKind::RParen, "Expected ')' after block parameters")?;
        }

        if self.peek().kind == TokenKind::Arrow {
            self.advance();
            if self.peek().kind != TokenKind::LBrace {
                return_type = Some(self.parse_type()?);
            }
        }

        self.consume(TokenKind::LBrace, "Expected '{' to open block body")?;
        let mut statements = Vec::new();
        while !self.is_at_end() && self.peek().kind != TokenKind::RBrace {
            match self.parse_statement(ScopeType::Block) {
                Ok(Some(stmt)) => statements.push(stmt),
                Ok(None) => {
                    if !self.is_at_end() && self.peek().kind != TokenKind::RBrace {
                        self.advance();
                    }
                }
                Err(err) => return Err(err),
            }
        }
        self.consume(TokenKind::RBrace, "Expected '}' to close block body")?;
        if self.peek().kind == TokenKind::SemiColon {
            self.advance();
        }
        Ok(Decl::BlockDecl {
            visibility: Visibility::Private,
            name,
            return_type,
            statements,
        })
    }
}
