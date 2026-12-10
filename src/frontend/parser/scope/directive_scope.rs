use crate::frontend::lexer::token::TokenKind;
use crate::frontend::parser::ast::*;
use crate::frontend::parser::parser::Parser;

impl Parser {
    /// Parses directive namespace blocks such as:
    /// `@compile :: { ... }` or `@compile Name :: { ... }`
    /// `@sys :: { ... }` or `@sys Name :: { ... }`
    pub(crate) fn parse_directive_decl(&mut self) -> Result<Decl, String> {
        let directive_name = match &self.peek().kind {
            TokenKind::LabelName(n) => n.clone(),
            _ => "@compile".to_string(),
        };
        self.advance(); // consume directive token ('@compile', '@sys', etc.)

        let mut name = directive_name.clone();
        if let TokenKind::Identifier(id) = &self.peek().kind {
            name = format!("{}::{}", directive_name, id);
            self.advance();
        }

        if self.peek().kind == TokenKind::DoubleColon {
            self.advance(); // consume '::'
        } else {
            return Err(format!(
                "Syntax Error: Expected '::' after '{}' (e.g. '{} :: {{ ... }}')",
                directive_name, directive_name
            ));
        }

        self.consume(
            TokenKind::LBrace,
            &format!("Expected '{{' to open {} body", directive_name),
        )?;

        let mut decls: Vec<Decl> = Vec::new();

        while !self.is_at_end() && self.peek().kind != TokenKind::RBrace {
            let start_pos = self.current;
            match self.parse_statement(ScopeType::Block)? {
                Some(stmt) => match stmt {
                    Stmt::Declaration(d) => decls.push(d),
                    Stmt::ThrowStmt(expr) => {
                        decls.push(Decl::DefineDecl {
                            attributes: Vec::new(),
                            visibility: Visibility::Private,
                            name: String::new(),
                            type_alias: None,
                            value: Some(expr),
                            attribute_alias: Vec::new(),
                        });
                    }
                    _ => {}
                },
                None => {
                    if self.current == start_pos
                        && !self.is_at_end()
                        && self.peek().kind != TokenKind::RBrace
                    {
                        self.advance();
                    }
                }
            }
        }

        self.consume(
            TokenKind::RBrace,
            &format!("Expected '}}' to close {} body", directive_name),
        )?;

        if self.peek().kind == TokenKind::SemiColon {
            self.advance();
        }

        Ok(Decl::CompileDecl { name, decls })
    }
}
