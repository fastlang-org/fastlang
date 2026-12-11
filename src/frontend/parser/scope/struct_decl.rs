use std::collections::HashMap;

use crate::frontend::lexer::token::TokenKind;
use crate::frontend::parser::ast::*;
use crate::frontend::parser::parser::Parser;

fn append_layout_fields(layout: &mut Vec<Decl>, members: &[Decl]) {
    layout.extend(members.iter().filter_map(|member| match member {
        Decl::VarDecl { .. } | Decl::ArrayDecl { .. } => Some(member.clone()),
        _ => None,
    }));
}

impl Parser {
    pub(crate) fn parse_struct_decl(&mut self) -> Result<Decl, String> {
        let mut enabled_settings: Vec<Setting> = Vec::new();
        let mut used_settings: Vec<Setting> = Vec::new();
        let mut used_handles: Vec<HandleMethods> = Vec::new();
        let mut handle_block: Vec<Decl> = Vec::new();
        let mut public_block_ast: Vec<Decl> = Vec::new();
        let mut private_block_ast: Vec<Decl> = Vec::new();
        let mut protected_block_ast: Vec<Decl> = Vec::new();
        let mut layout_fields: Vec<Decl> = Vec::new();
        let mut static_block_ast: Vec<Decl> = Vec::new();
        self.advance(); // consume 'struct'
        let name = self.get_identifier("Expected struct name")?;
        let mut generics = Vec::new();
        let mut generic_defaults = Vec::new();
        if self.peek().kind == TokenKind::Less {
            self.parse_generics(&mut generics, &mut generic_defaults)?;
            for generic in &generics {
                if let BaseType::GenericParam(name) = generic {
                    self.current_generics.insert(name.clone());
                }
            }
        }

        let mut meta = TypeMetadata {
            name: name.clone(), //[*]
            ty: BaseType::Struct {
                name: name.clone(),
                fields: Box::new(HashMap::new()),
                methods: Box::new(HashMap::new()),
                generics: generics.clone(),
            },
            fields: HashMap::new(), //[*] we will add all of variables in the struct
            methods: HashMap::new(), //[*]
            constructor_overloads: Vec::new(),
            handles: Vec::new(),    //[*]
            handle_signatures: HashMap::new(),
            vars: HashMap::new(), //[]
            variants: None,
        };
        enabled_settings.push(Setting::Private);
        enabled_settings.push(Setting::Public);
        enabled_settings.push(Setting::Protected);
        enabled_settings.push(Setting::Static);
        // adding allowed handles

        if self.peek().kind == TokenKind::Arrow {
            self.advance();
        }
        self.consume(TokenKind::LBrace, "Expected '{' to open struct body")?;
        self.member_scope_depth += 1;
        // now we are the same as the one being redirected by the scope parsing fn

        while !self.is_at_end() && self.peek().kind != TokenKind::RBrace {
            // we need to check if the token is valid for the setting
            let t = self.peek().kind.clone();
            // Inline visibility modifier on a single member:
            // `public int32 code = 0;` (modifier not followed by `->`).
            if matches!(
                t,
                TokenKind::Public | TokenKind::Private | TokenKind::Protected
            ) && self.peek_ahead(1).map(|tok| &tok.kind) != Some(&TokenKind::Arrow)
                && self.peek_ahead(1).map(|tok| &tok.kind) != Some(&TokenKind::LBrace)
            {
                let vis = match t {
                    TokenKind::Public => Visibility::Public,
                    TokenKind::Private => Visibility::Private,
                    _ => Visibility::Protected,
                };
                self.advance();
                let stmt = self.parse_statement(ScopeType::Block)?;
                if let Some(Stmt::Declaration(mut decl)) = stmt {
                    super::set_decl_visibility(&mut decl, vis.clone());
                    append_layout_fields(&mut layout_fields, std::slice::from_ref(&decl));
                    match vis {
                        Visibility::Public => public_block_ast.push(decl),
                        Visibility::Private => private_block_ast.push(decl),
                        Visibility::Protected => protected_block_ast.push(decl),
                        Visibility::Static => static_block_ast.push(decl),
                    }
                    continue;
                }
                return Err(format!(
                    "Syntax Error: Expected member declaration after visibility modifier at line {}, column {}",
                    self.peek().line,
                    self.peek().column
                ));
            }
            //todo : check if the settings are in the settings vec
            if self.is_valid_setting(t.clone()) {
                // now need to know what is this section
                //====================================================================
                // handle -> { fn1 , fn2 , ... }
                //====================================================================
                if t == TokenKind::Handle {
                    if used_settings.contains(&Setting::Handle) {
                        return Err(format!(
                            "Syntax Error: Duplicate 'handle' block in struct '{}'  at line {}, column {}",
                            name,
                            self.peek().line,
                            self.peek().column
                        ));
                    } else {
                        used_settings.push(Setting::Handle);
                        self.advance(); // consume 'handle'
                        let allowed = self.get_allowed_handle(&meta.ty)?;
                        handle_block = self.parse_handle_body(&mut used_handles, allowed)?;
                        continue;
                    }
                }
                //====================================================================
                // public -> { ... }
                //====================================================================
                if self.peek().kind == TokenKind::Public {
                    if used_settings.contains(&Setting::Public) {
                        return Err(format!(
                            "Syntax Error: Duplicate 'public' block in struct '{}'  at line {}, column {}",
                            name,
                            self.peek().line,
                            self.peek().column
                        ));
                    } else {
                        used_settings.push(Setting::Public);
                        let members = self.parse_field_block(&mut meta, Visibility::Public)?;
                        append_layout_fields(&mut layout_fields, &members);
                        public_block_ast.extend(members);
                        continue;
                    }
                }
                //====================================================================
                // private -> { ... }
                //====================================================================
                if t == TokenKind::Private {
                    if used_settings.contains(&Setting::Private) {
                        return Err(format!(
                            "Syntax Error: Duplicate 'private' block in struct '{}'  at line {}, column {}",
                            name,
                            self.peek().line,
                            self.peek().column
                        ));
                    } else {
                        used_settings.push(Setting::Private);
                        let members = self.parse_field_block(&mut meta, Visibility::Private)?;
                        append_layout_fields(&mut layout_fields, &members);
                        private_block_ast.extend(members);
                        continue;
                    }
                }
                //====================================================================
                // protected -> { ... }
                //====================================================================
                if t == TokenKind::Protected {
                    if used_settings.contains(&Setting::Protected) {
                        return Err(format!(
                            "Syntax Error: Duplicate 'protected' block in struct '{}'  at line {}, column {}",
                            name,
                            self.peek().line,
                            self.peek().column
                        ));
                    } else {
                        used_settings.push(Setting::Protected);
                        let members = self.parse_field_block(&mut meta, Visibility::Protected)?;
                        append_layout_fields(&mut layout_fields, &members);
                        protected_block_ast.extend(members);
                        continue;
                    }
                }
                //====================================================================
                // static -> { ... }
                //====================================================================
                if t == TokenKind::Static {
                    if used_settings.contains(&Setting::Static) {
                        return Err(format!(
                            "Syntax Error: Duplicate 'static' block in struct '{}'  at line {}, column {}",
                            name,
                            self.peek().line,
                            self.peek().column
                        ));
                    } else {
                        used_settings.push(Setting::Static);
                        static_block_ast
                            .extend(self.parse_field_block(&mut meta, Visibility::Static)?);
                        continue;
                    }
                }
            } else {
                let stmt = self.parse_statement(ScopeType::Block)?;
                if let Some(Stmt::Declaration(mut decl)) = stmt {
                    super::set_decl_visibility(&mut decl, Visibility::Public);
                    append_layout_fields(&mut layout_fields, std::slice::from_ref(&decl));
                    public_block_ast.push(decl);
                } else {
                    return Err(format!(
                        "Syntax Error: Invalid field [{}] declaration at line {}, column {}",
                        t.as_str(),
                        self.peek().line,
                        self.peek().column
                    ));
                }
            }
        }
        self.consume(TokenKind::RBrace, "Expected '}' to close struct body")?;
        self.member_scope_depth -= 1;
        for generic in &generics {
            if let BaseType::GenericParam(name) = generic {
                self.current_generics.remove(name);
            }
        }
        meta.handles = used_handles.clone();
        for decl in public_block_ast
            .iter()
            .chain(private_block_ast.iter())
            .chain(protected_block_ast.iter())
            .chain(static_block_ast.iter())
        {
            match decl {
                Decl::VarDecl {
                    name, type_node, ..
                } => {
                    meta.fields.insert(name.clone(), type_node.clone());
                }
                Decl::DestructureDecl {
                    assignments,
                    type_node,
                    ..
                } => {
                    for (name, _, _) in assignments {
                        meta.fields.insert(name.clone(), type_node.clone());
                    }
                }
                Decl::FnDecl {
                    name,
                    generics,
                    params,
                    return_type,
                    ..
                } => {
                    meta.methods.insert(
                        name.clone(),
                        FnType {
                            name: name.clone(),
                            generics: generics.clone(),
                            params: params.clone(),
                            return_type: return_type.clone(),
                            mode: ExecutionMode::Runtime,
                        },
                    );
                }
                _ => {}
            }
        }
        for hdl in &handle_block {
            if let Decl::FnDecl {
                name,
                generics,
                params,
                return_type,
                ..
            } = hdl
            {
                meta.handle_signatures.insert(
                    name.clone(),
                    FnType {
                        name: name.clone(),
                        generics: generics.clone(),
                        params: params.clone(),
                        return_type: return_type.clone(),
                        mode: ExecutionMode::Runtime,
                    },
                );
            }
        }
        self.metadata.insert(name.clone(), meta);

        Ok(Decl::StructDecl {
            attributes: Vec::new(),
            repr_c: false,
            is_packed: false,
            deprecated: None,
            must_use: false,
            parent: None,
            visibility: Visibility::Private,
            name,
            generics,
            generic_defaults,
            handles: used_handles,
            public_block: public_block_ast,
            private_block: private_block_ast,
            protected_block: protected_block_ast,
            layout_fields,
            handle_block,
            static_block: static_block_ast,
        })
    }
}
