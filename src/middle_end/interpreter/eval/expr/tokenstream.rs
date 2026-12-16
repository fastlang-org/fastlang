use crate::frontend::lexer::token::{
    Delim, Span, TokenKind as LexTokenKind, TokenStream, TokenTree,
};
use crate::frontend::parser::ast::*;
use crate::frontend::parser::parser::Parser;
use crate::middle_end::interpreter::Interpreter;
use crate::middle_end::interpreter::env::InterpreterEnv;
use crate::middle_end::interpreter::eval::strip_type_wrapper;
use crate::middle_end::semantic::analyzer::resolve_call_generics;
use std::collections::HashMap;

/// `impl type<T>` / attribute `item` method names handled by
/// `eval_type_decl_method`.
pub const TYPE_DECL_METHODS: &[&str] = &[
    "name",
    "kind",
    "fields",
    "methods",
    "params",
    "return_type",
    "body",
    "attrs",
    "prepend_fields",
    "add_field",
    "prepend_body",
    "append_body",
    "add_attr",
    "remove_attr",
    "replace",
];

/// Map a lexer `TokenKind` onto the comptime `TokenKind` enum variant names
/// exposed by `std::types::comptime` (`Ident`, `Keyword`, `LiteralInt`, ...).
fn lex_token_kind_name(kind: &LexTokenKind) -> &'static str {
    use LexTokenKind as K;
    match kind {
        K::Identifier(_) => "Ident",
        K::Int(_) | K::UInt(_) | K::UChar(_) => "LiteralInt",
        K::Bool(_) => "LiteralBool",
        K::Float(_) => "LiteralFloat",
        K::String(_) | K::UString(_) | K::TemplateText(_) | K::RawText { .. } => "LiteralStr",
        K::Char(_) => "LiteralChar",
        K::Unknown { .. } | K::Error(_) => "Unknown",
        K::MultiLineComment | K::InlineComment => "Comment",
        K::EOF => "Eof",
        K::LParen
        | K::RParen
        | K::LBrace
        | K::RBrace
        | K::LBracket
        | K::RBracket
        | K::DoubleLBrace
        | K::DoubleRBrace => "Delimiter",
        K::TokenStream(_) => "Group",
        // All keyword / type / punctuation tokens.
        _ => {
            if is_operator_kind(kind) {
                "Operator"
            } else {
                "Keyword"
            }
        }
    }
}

/// Parsed payload injected into the comptime `TokenKind` enum variant.
fn lex_token_payload(kind: &LexTokenKind) -> Expr {
    use LexTokenKind as K;
    match kind {
        K::Int(i) => Expr::LiteralInt(*i),
        K::UInt(u) => Expr::LiteralInt(*u as i128),
        K::UChar(c) => std::char::from_u32(*c)
            .map(Expr::LiteralChar)
            .unwrap_or(Expr::LiteralInt(*c as i128)),
        K::Bool(b) => Expr::LiteralBool(*b),
        K::Float(f) => Expr::LiteralFloat(*f),
        K::String(s) | K::UString(s) | K::TemplateText(s) => Expr::LiteralString(s.clone()),
        K::RawText { content, .. } => Expr::LiteralString(content.clone()),
        K::Char(c) => Expr::LiteralChar(*c),
        K::Identifier(s) => Expr::LiteralString(s.clone()),
        K::Unknown { text, .. } => Expr::LiteralString(text.clone()),
        K::Error(msg) => Expr::LiteralString(msg.clone()),
        K::TokenStream(inner) => {
            Expr::ArrayLiteral(inner.trees.iter().filter_map(token_tree_expr).collect())
        }
        _ => Expr::LiteralString(kind.as_str().to_string()),
    }
}

fn is_operator_kind(kind: &LexTokenKind) -> bool {
    use LexTokenKind as K;
    matches!(
        kind,
        K::Assign
            | K::Arrow
            | K::FatArrow
            | K::Dot
            | K::Not
            | K::Plus
            | K::Minus
            | K::Multiply
            | K::Divide
            | K::PlusPlus
            | K::MinusMinus
            | K::PlusAssign
            | K::MinusAssign
            | K::MulAssign
            | K::DivAssign
            | K::DotDotDot
            | K::DotDot
            | K::DashDot
            | K::Mod
            | K::ModAssign
            | K::Underscore
            | K::And
            | K::Or
            | K::Pipe
            | K::Eq
            | K::NotEq
            | K::Greater
            | K::Less
            | K::GreaterEq
            | K::LessEq
            | K::Ampersand
            | K::At
            | K::Caret
            | K::ShiftLeft
            | K::ShiftRight
            | K::Hash
            | K::DollarSign
            | K::Tilde
            | K::Colon
            | K::DoubleColon
            | K::Walrus
            | K::Comma
            | K::SemiColon
            | K::Question
    )
}

/// Best-effort source-ish text for a token (literals render their value).
fn lex_token_text(kind: &LexTokenKind) -> String {
    use LexTokenKind as K;
    match kind {
        K::Int(i) => i.to_string(),
        K::UInt(u) => u.to_string(),
        K::Float(f) => f.to_string(),
        K::String(s) | K::UString(s) => format!("\"{}\"", s),
        K::Char(c) => format!("'{}'", c),
        K::UChar(c) => format!("U'\\U{:08X}'", c),
        K::Bool(b) => b.to_string(),
        K::Unknown { text, .. } => text.clone(),
        K::RawText { content, .. } => content.clone(),
        K::TemplateText(t) => t.clone(),
        K::TokenStream(ts) => ts.as_str(),
        K::Error(msg) => msg.clone(),
        _ => kind.as_str().to_string(),
    }
}

/// Render one top-level `TokenTree` as a comptime `Token` object literal.
/// Shape: `{ kind = { tag = "<TokenKind variant>", value = <payload> },
///          text = "...", line = N, col = N }` — matching the `Token`
/// blueprint declared in `std::types::comptime`. `kind.value` carries the
/// parsed payload of the corresponding `TokenKind` enum variant.
pub(crate) fn token_tree_expr(tree: &TokenTree) -> Option<Expr> {
    let (kind_name, payload, text, line, col) = match tree {
        TokenTree::Token(tok) => {
            let name = lex_token_kind_name(&tok.kind);
            if name == "Eof" {
                return None;
            }
            (
                name.to_string(),
                lex_token_payload(&tok.kind),
                lex_token_text(&tok.kind),
                tok.line as i128,
                tok.column as i128,
            )
        }
        TokenTree::Group {
            delim,
            stream,
            span,
        } => {
            let (open, close) = match delim {
                Delim::Parenthesis => ("(", ")"),
                Delim::Brace => ("{", "}"),
                Delim::Bracket => ("[", "]"),
                Delim::None => ("", ""),
            };
            (
                "Group".to_string(),
                Expr::ArrayLiteral(stream.trees.iter().filter_map(token_tree_expr).collect()),
                format!("{}{}{}", open, stream.as_str(), close),
                0,
                span.lo as i128,
            )
        }
        TokenTree::RawText { content, span } => (
            "LiteralStr".to_string(),
            Expr::LiteralString(content.clone()),
            content.clone(),
            0,
            span.lo as i128,
        ),
    };
    let kind_bag =
        object_literal_expr(&[("tag", Expr::LiteralString(kind_name)), ("value", payload)]);
    Some(object_literal_expr(&[
        ("kind", kind_bag),
        ("text", Expr::LiteralString(text)),
        ("line", Expr::LiteralInt(line)),
        ("col", Expr::LiteralInt(col)),
    ]))
}

/// Build the comptime object-literal representation used for `Token`,
/// `MemberType`, and `item` field bags: `{ name = value, ... }` stmts.
pub(crate) fn object_literal_expr(fields: &[(&str, Expr)]) -> Expr {
    let stmts = fields
        .iter()
        .map(|(name, value)| Stmt::ReassignStmt {
            target: Expr::Identifier((*name).to_string()),
            value: value.clone(),
            op: "=".to_string(),
        })
        .collect();
    Expr::ObjectLiteral(stmts)
}

/// Look up `name` inside an `Expr::ObjectLiteral` field bag.
pub(crate) fn object_field_value(stmts: &[Stmt], name: &str) -> Option<Expr> {
    for stmt in stmts {
        let (field, value) = match stmt {
            Stmt::ReassignStmt {
                target: Expr::Identifier(field),
                value,
                ..
            } => (field.as_str(), value),
            Stmt::Declaration(Decl::VarDecl { name, value, .. }) => (name.as_str(), value),
            Stmt::ExpressionStmt(Expr::BinaryOp {
                left,
                operator,
                right,
            }) if operator == "=" => match &**left {
                Expr::Identifier(field) => (field.as_str(), &**right),
                _ => continue,
            },
            _ => continue,
        };
        if field == name {
            return Some(value.clone());
        }
    }
    None
}

/// True when `expr` is a comptime `Token` object bag
/// (`{kind, text, line, col}`) hydrated from a `TokenTree`.
pub(crate) fn is_comptime_token_bag(expr: &Expr) -> bool {
    let Expr::ObjectLiteral(stmts) = expr else {
        return false;
    };
    ["kind", "text", "line", "col"]
        .iter()
        .all(|f| object_field_value(stmts, f).is_some())
}

/// True when `expr` is a comptime array of `Token` bags (e.g. the result of
/// `TokenStream::tokens()` or a `TokenKind::Group` payload). Such arrays
/// only exist at compile time, so `.len`/`.is_empty` may fold safely.
pub(crate) fn is_comptime_token_array(expr: &Expr) -> bool {
    match expr {
        Expr::ArrayLiteral(elems) => {
            !elems.is_empty() && elems.iter().all(is_comptime_token_bag)
        }
        _ => false,
    }
}

/// Unwrap comptime `Option` values: `Some(x)` -> `x`, `None` stays.
pub(crate) fn unwrap_option(expr: Expr) -> Expr {
    match expr {
        Expr::Call { callee, args, .. }
            if args.len() == 1 && matches!(&*callee, Expr::Identifier(id) if id == "Some") =>
        {
            args.into_iter().next().unwrap()
        }
        other => other,
    }
}

fn is_none_ident(expr: &Expr) -> bool {
    matches!(expr, Expr::Identifier(id) if id == "None")
}

impl Interpreter {
    /// Evaluate `Option` methods (`is_some`, `is_none`, `get`) on comptime
    /// `Some(x)`/`None` values. Returns `None` when `obj` is not an Option.
    pub fn eval_option_method(
        &mut self,
        obj: &Expr,
        property: &str,
        args: &[Expr],
    ) -> Option<Expr> {
        let is_some = matches!(
            obj,
            Expr::Call {
                callee,
                ..
            } if matches!(&**callee, Expr::Identifier(id) if id == "Some")
        );
        let is_none = is_none_ident(obj);
        if !is_some && !is_none {
            return None;
        }
        match property {
            "is_some" => Some(Expr::LiteralBool(is_some)),
            "is_none" => Some(Expr::LiteralBool(is_none)),
            // `get()` is declared `(val: T, ok: bool)` — return an object
            // bag so `.val` / `.ok` (and tuple destructuring) work. Only in
            // compile-time contexts: at runtime the real `Option::get`
            // method must run so codegen sees a real tuple.
            "get" if self.in_compile_block => {
                let (inner, ok) = if is_some
                    && let Expr::Call { args, .. } = obj
                    && let Some(inner) = args.first()
                {
                    (inner.clone(), true)
                } else {
                    (Expr::LiteralUndefined, false)
                };
                Some(object_literal_expr(&[
                    ("val", inner),
                    ("ok", Expr::LiteralBool(ok)),
                ]))
            }
            "unwrap_or" | "get_or" => {
                let default = match args.first() {
                    Some(a) => self.eval_expr(a).unwrap_or_else(|_| a.clone()),
                    None => Expr::LiteralUndefined,
                };
                if is_some
                    && let Expr::Call { args, .. } = obj
                    && let Some(inner) = args.first()
                {
                    Some(inner.clone())
                } else {
                    Some(default)
                }
            }
            _ => None,
        }
    }

    /// `@compile::token_kind` / `@compile::token_payload` /
    /// `@compile::tokenstream_concat` intrinsic handlers backing the real
    /// FastLang method bodies declared in `std::types::comptime`.
    pub fn eval_token_intrinsic(
        &mut self,
        name: &str,
        args: &[Expr],
    ) -> Result<Option<Expr>, String> {
        match name {
            "token_kind" | "token_payload" => {
                let Some(arg) = args.first() else {
                    return Err(format!("@compile::{} requires 1 argument", name));
                };
                let val = self.eval_expr(arg).unwrap_or_else(|_| arg.clone());
                // Accept either a whole `Token` bag or its `kind` sub-bag.
                let kind_stmts = match &val {
                    Expr::ObjectLiteral(stmts) => {
                        if let Some(kind) = object_field_value(stmts, "kind") {
                            match kind {
                                Expr::ObjectLiteral(inner) => inner,
                                _ => return Ok(None),
                            }
                        } else {
                            stmts.clone()
                        }
                    }
                    _ => return Ok(None),
                };
                match name {
                    "token_kind" => match object_field_value(&kind_stmts, "tag") {
                        Some(Expr::LiteralString(tag)) => Ok(Some(Expr::LiteralString(tag))),
                        _ => Ok(None),
                    },
                    _ => Ok(object_field_value(&kind_stmts, "value")),
                }
            }
            "tokenstream_concat" => {
                if args.len() < 2 {
                    return Err("@compile::tokenstream_concat requires 2 arguments".into());
                }
                let a = self.eval_expr(&args[0]).unwrap_or_else(|_| args[0].clone());
                let b = self.eval_expr(&args[1]).unwrap_or_else(|_| args[1].clone());
                let (Expr::TokenStream(a_ts), Expr::TokenStream(b_ts)) = (&a, &b) else {
                    // Defer: `this`/params may be unbound during the
                    // declaration fold pass.
                    return Ok(None);
                };
                let mut trees = a_ts.trees.clone();
                trees.extend(b_ts.trees.iter().cloned());
                let mut source_text = a_ts.as_str();
                source_text.push_str(&b_ts.as_str());
                Ok(Some(Expr::TokenStream(TokenStream {
                    trees,
                    span: a_ts.span,
                    source_text,
                    interpolated: a_ts.interpolated && b_ts.interpolated,
                })))
            }
            _ => Ok(None),
        }
    }

    /// Extract the `TokenKind` tag from a comptime kind bag
    /// (`{ tag = "...", value = ... }`) so `token.kind == TokenKind::X`
    /// comparisons can fold against the variant-name string.
    pub(crate) fn comptime_kind_tag(&self, expr: &Expr) -> Option<String> {
        let Expr::ObjectLiteral(stmts) = expr else {
            return None;
        };
        object_field_value(stmts, "value")?;
        match object_field_value(stmts, "tag") {
            Some(Expr::LiteralString(tag)) => Some(tag),
            _ => None,
        }
    }

    /// Best-effort comptime type name for a method-call receiver value.
    fn comptime_value_type_name(&mut self, object: &Expr, obj_val: &Expr) -> Option<String> {
        match obj_val {
            Expr::TokenStream(_) => Some("TokenStream".to_string()),
            Expr::ObjectLiteral(stmts) => {
                // Comptime `Token` bags carry {kind, text, line, col};
                // other object bags defer to the receiver's declared type.
                if is_comptime_token_bag(&Expr::ObjectLiteral(stmts.clone())) {
                    Some("Token".to_string())
                } else {
                    self.comptime_expression_type_name(object)
                }
            }
            _ => self.comptime_expression_type_name(object),
        }
    }

    fn comptime_expression_type_name(&mut self, expr: &Expr) -> Option<String> {
        let inferred = self.get_expr_type(expr);
        if inferred != "unknown" {
            return Some(inferred);
        }
        if let Expr::IndexAccess { object, .. } = expr {
            let container_type = self.get_expr_type(object);
            if let Some(element_type) = container_type.strip_suffix("[]") {
                return Some(element_type.trim().to_string());
            }
            if container_type.starts_with("array<") && container_type.ends_with('>') {
                return Some(container_type[6..container_type.len() - 1].trim().to_string());
            }
        }
        self.receiver_declared_type(expr)
    }

    fn receiver_declared_type(&self, object: &Expr) -> Option<String> {
        match object {
            Expr::Identifier(id) => self.var_types.get(id).cloned(),
            Expr::This => self.current_type.clone(),
            _ => None,
        }
    }

    /// General comptime method dispatch: resolve `obj.method(args)` through
    /// the `Type::method` function entries registered from `impl`, `struct`,
    /// `enum`, and blueprint declarations, binding `this` to the receiver.
    /// Returns `Ok(None)` when no matching method is registered.
    pub fn eval_value_method_call(
        &mut self,
        object: &Expr,
        obj_val: &Expr,
        method: &str,
        args: &[Expr],
    ) -> Result<Option<Expr>, String> {
        // Only materialized comptime values (object bags, `TokenStream`s)
        // or explicit compile-time contexts dispatch here — runtime
        // receivers must keep their normal call semantics.
        if !(self.in_compile_block
            || matches!(obj_val, Expr::ObjectLiteral(_) | Expr::TokenStream(_)))
        {
            return Ok(None);
        }
        let Some(type_name) = self.comptime_value_type_name(object, obj_val) else {
            return Ok(None);
        };
        let clean = self.extract_clean_blueprint_name(&type_name);
        let key = format!("{}::{}", clean, method);

        let Some((fn_generics, params, body)) = self.functions.get(&key).cloned() else {
            return Ok(None);
        };
        if fn_generics
            .iter()
            .any(|g| matches!(g, BaseType::GenericParam(_)))
        {
            // Generic impl methods (e.g. `impl type<T>`) are handled by the
            // dedicated type-declaration evaluator, not value dispatch.
            return Ok(None);
        }

        let mut eval_args = Vec::new();
        for a in args {
            eval_args.push(self.eval_expr(a).unwrap_or_else(|_| a.clone()));
        }
        let arg_types: Vec<String> = eval_args.iter().map(|a| self.fastlang_typeof(a)).collect();
        let generic_map = resolve_call_generics(
            &fn_generics,
            &params,
            &[],
            &arg_types,
            &std::collections::HashMap::new(),
        );

        let mut func_interp = Interpreter {
            env: InterpreterEnv::with_parent(self.env.clone()),
            functions: self.functions.clone(),
            compile_functions: self.compile_functions.clone(),
            macros: self.macros.clone(),
            macro_aliases: self.macro_aliases.clone(),
            macro_hygiene_id: self.macro_hygiene_id,
            var_types: self.var_types.clone(),
            current_env: self.current_env.clone(),
            fn_overloads: self.fn_overloads.clone(),
            split_functions: self.split_functions.clone(),
            in_function_body: true,
            in_compile_block: true,
            current_switch_type: None,
            current_type: Some(clean.clone()),
            target_backend: self.target_backend.clone(),
            type_decls: self.type_decls.clone(),
            attribute_items: self.attribute_items.clone(),
            attribute_replacements: self.attribute_replacements.clone(),
            pending_dependencies: self.pending_dependencies.clone(),
            macro_expand_depth: self.macro_expand_depth,
        };
        func_interp.env.define("this".to_string(), obj_val.clone());
        for (g_name, g_type) in &generic_map {
            func_interp.env.define(
                g_name.clone(),
                Expr::LiteralString(format!("type<{}>", g_type.as_str())),
            );
        }
        for (i, param) in params.iter().enumerate() {
            if param.is_variadic {
                let rest: Vec<Expr> = eval_args[i..].to_vec();
                func_interp
                    .env
                    .define(param.name.clone(), Expr::ArrayLiteral(rest));
                break;
            }
            let arg_val = if let Some(val) = eval_args.get(i) {
                Some(val.clone())
            } else if let Some(ref def) = param.default_value {
                let folded = func_interp.eval_expr(def).unwrap_or_else(|_| def.clone());
                Some(folded)
            } else {
                None
            };
            if let Some(val) = arg_val {
                func_interp.env.define(param.name.clone(), val.clone());
                let arg_t = func_interp.get_expr_type(&val);
                func_interp.var_types.insert(param.name.clone(), arg_t);
            }
        }

        match func_interp.eval_method(&body, &params, &eval_args)? {
            Some(ret) => Ok(Some(ret)),
            None => Ok(Some(Expr::LiteralVoid)),
        }
    }

    /// Parse a `TokenStream` back into statements (or declarations when
    /// `global` is true) for splicing / `item.body()` round-trips.
    pub fn tokenstream_to_stmts(
        &self,
        ts: &TokenStream,
        global: bool,
    ) -> Result<Vec<Stmt>, String> {
        let text = ts.as_str();
        if text.trim().is_empty() {
            return Ok(Vec::new());
        }
        let tokens = crate::frontend::lexer::scanner::Scanner::scan_all(&text);
        let mut parser = Parser::new(tokens);
        let mut stmts = Vec::new();
        while !parser.is_at_end() {
            let scope = if global {
                ScopeType::Global
            } else {
                ScopeType::Block
            };
            if let Some(stmt) = parser.parse_statement(scope)? {
                stmts.push(stmt);
            }
        }
        Ok(stmts)
    }

    /// Look up the `Decl` bound to a `type<...>` name: attribute items first,
    /// then the program-level type registry.
    pub fn decl_for_type_name(&self, type_name: &str) -> Option<Decl> {
        let clean = strip_type_wrapper(type_name).trim().to_string();
        let base = clean
            .split('<')
            .next()
            .unwrap_or(clean.as_str())
            .trim_end_matches("[]")
            .trim_end_matches('*')
            .trim_end_matches('&')
            .trim()
            .to_string();
        if let Some(decl) = self
            .attribute_items
            .get(&clean)
            .or_else(|| self.attribute_items.get(&base))
        {
            return Some(decl.clone());
        }
        self.type_decls
            .get(&clean)
            .or_else(|| self.type_decls.get(&base))
            .cloned()
    }

    fn decl_display_name(decl: &Decl) -> String {
        match decl {
            Decl::StructDecl { name, .. }
            | Decl::EnumDecl { name, .. }
            | Decl::BlueprintDecl { name, .. }
            | Decl::FnDecl { name, .. }
            | Decl::MacroDecl { name, .. }
            | Decl::ObjectDecl { name, .. }
            | Decl::BlockDecl { name, .. }
            | Decl::DefineDecl { name, .. }
            | Decl::VarDecl { name, .. }
            | Decl::ArrayDecl { name, .. }
            | Decl::LabelDecl { name, .. } => name.clone(),
            Decl::ImplDecl { target, .. } => target.clone(),
            Decl::NamespaceDecl { name, .. } => name.clone(),
            Decl::CompileDecl { name, .. } => name.clone(),
            _ => "unknown".to_string(),
        }
    }

    fn decl_kind_name(decl: &Decl) -> &'static str {
        match decl {
            Decl::FnDecl { .. } | Decl::FnAliasDecl { .. } | Decl::ExternFnDecl { .. } => "fn",
            Decl::StructDecl { .. } => "struct",
            Decl::EnumDecl { .. } => "enum",
            Decl::BlueprintDecl { .. } => "blueprint",
            Decl::ImplDecl { .. } => "impl",
            Decl::MacroDecl { .. } => "macro",
            Decl::DefineDecl { .. } => "define",
            Decl::VarDecl { .. }
            | Decl::ArrayDecl { .. }
            | Decl::DestructureDecl { .. }
            | Decl::ObjectDestructureDecl { .. } => "var",
            Decl::ObjectDecl { .. } => "object",
            Decl::BlockDecl { .. } => "block",
            Decl::NamespaceDecl { .. } => "module",
            Decl::CompileDecl { .. } => "compile",
            Decl::LabelDecl { .. } => "label",
            Decl::Import { .. } => "import",
            Decl::ExternBlockDecl { .. } => "extern",
        }
    }

    fn decl_attributes_mut(decl: &mut Decl) -> Option<&mut Vec<Attribute>> {
        match decl {
            Decl::StructDecl { attributes, .. }
            | Decl::ImplDecl { attributes, .. }
            | Decl::EnumDecl { attributes, .. }
            | Decl::FnDecl { attributes, .. }
            | Decl::DefineDecl { attributes, .. }
            | Decl::MacroDecl { attributes, .. } => Some(attributes),
            _ => None,
        }
    }

    fn decl_attributes(decl: &Decl) -> &[Attribute] {
        match decl {
            Decl::StructDecl { attributes, .. }
            | Decl::ImplDecl { attributes, .. }
            | Decl::EnumDecl { attributes, .. }
            | Decl::FnDecl { attributes, .. }
            | Decl::DefineDecl { attributes, .. }
            | Decl::MacroDecl { attributes, .. } => attributes,
            _ => &[],
        }
    }

    /// Ordered `(name, type)` pairs for a decl's fields.
    fn decl_fields(decl: &Decl) -> Vec<(String, BaseType)> {
        match decl {
            Decl::BlueprintDecl {
                definition: BlueprintDef::Explicit(fields),
                ..
            } => fields
                .iter()
                .map(|f| (f.name.clone(), f.type_node.clone()))
                .collect(),
            Decl::StructDecl {
                layout_fields,
                public_block,
                private_block,
                protected_block,
                ..
            } => {
                let mut out = Vec::new();
                for d in layout_fields
                    .iter()
                    .chain(public_block)
                    .chain(private_block)
                    .chain(protected_block)
                {
                    if let Decl::VarDecl {
                        name, type_node, ..
                    }
                    | Decl::ArrayDecl {
                        name, type_node, ..
                    } = d
                    {
                        // `-> { ... }` struct syntax can surface the same
                        // field in both layout_fields and a visibility block.
                        if out.iter().any(|(n, _)| n == name) {
                            continue;
                        }
                        out.push((name.clone(), type_node.clone()));
                    }
                }
                out
            }
            _ => Vec::new(),
        }
    }

    /// Ordered `(name, signature)` pairs for a decl's methods.
    fn decl_methods(&self, decl: &Decl) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let collect = |methods: &[Decl], out: &mut Vec<(String, String)>| {
            for m in methods {
                if let Decl::FnDecl {
                    name, return_type, ..
                } = m
                {
                    out.push((name.clone(), return_type.as_str()));
                }
            }
        };
        match decl {
            Decl::FnDecl { .. } => {}
            Decl::StructDecl {
                public_block,
                private_block,
                protected_block,
                handle_block,
                static_block,
                ..
            } => {
                for b in [
                    public_block,
                    private_block,
                    protected_block,
                    handle_block,
                    static_block,
                ] {
                    collect(b, &mut out);
                }
            }
            Decl::EnumDecl { handle_block, .. } => collect(handle_block, &mut out),
            Decl::ImplDecl {
                methods,
                handle_block,
                static_block,
                ..
            } => {
                for b in [methods, handle_block, static_block] {
                    collect(b, &mut out);
                }
            }
            Decl::BlueprintDecl { .. } => {
                // Blueprint methods live in env blueprint metadata.
                let name = Self::decl_display_name(decl);
                if let Some(ref env_rc) = self.current_env
                    && let Some(bp) = env_rc.borrow().lookup_blueprint(&name)
                {
                    for (mname, sig) in &bp.methods {
                        out.push((mname.clone(), sig.return_type.as_str()));
                    }
                }
            }
            _ => {}
        }
        out
    }

    fn member_type_expr(name: &str, ty: &str) -> Expr {
        object_literal_expr(&[
            ("name", Expr::LiteralString(name.to_string())),
            ("ty", Expr::LiteralString(format!("type<{}>", ty))),
        ])
    }

    /// Evaluate `impl type<T>` / attribute `item` methods.
    /// `type_name` is the already-stripped type name (e.g. `MyStruct`,
    /// `__fl_item_0`, `int32`).
    pub fn eval_type_decl_method(
        &mut self,
        type_name: &str,
        method: &str,
        args: &[Expr],
    ) -> Result<Expr, String> {
        if !TYPE_DECL_METHODS.contains(&method) {
            return Err(format!("Unknown type method '{}'", method));
        }

        let decl_opt = self.decl_for_type_name(type_name);
        let is_attribute_item = self
            .attribute_items
            .keys()
            .any(|k| strip_type_wrapper(type_name).contains(k.as_str()));

        match method {
            "name" => {
                if let Some(decl) = &decl_opt {
                    return Ok(Expr::LiteralString(Self::decl_display_name(decl)));
                }
                Ok(Expr::LiteralString(
                    strip_type_wrapper(type_name).to_string(),
                ))
            }
            "kind" => {
                if let Some(decl) = &decl_opt {
                    return Ok(Expr::LiteralString(Self::decl_kind_name(decl).to_string()));
                }
                Ok(Expr::LiteralString("primitive".to_string()))
            }
            "fields" => {
                let mut out = Vec::new();
                if let Some(decl) = &decl_opt {
                    for (name, ty) in Self::decl_fields(decl) {
                        out.push(Self::member_type_expr(&name, &ty.as_str()));
                    }
                }
                Ok(Expr::ArrayLiteral(out))
            }
            "methods" => {
                let mut out = Vec::new();
                if let Some(decl) = &decl_opt {
                    for (name, ret) in self.decl_methods(decl) {
                        out.push(Self::member_type_expr(&name, &ret));
                    }
                }
                Ok(Expr::ArrayLiteral(out))
            }
            "params" => {
                let mut out = Vec::new();
                if let Some(decl) = &decl_opt {
                    let params: &[Param] = match decl {
                        Decl::FnDecl { params, .. } | Decl::MacroDecl { params, .. } => params,
                        _ => &[],
                    };
                    for p in params {
                        out.push(Self::member_type_expr(&p.name, &p.type_node.as_str()));
                    }
                }
                Ok(Expr::ArrayLiteral(out))
            }
            "return_type" => {
                if let Some(decl) = &decl_opt {
                    let rt = match decl {
                        Decl::FnDecl { return_type, .. } => return_type.as_str(),
                        Decl::MacroDecl { .. } => "void".to_string(),
                        _ => "void".to_string(),
                    };
                    return Ok(Expr::LiteralString(format!("type<{}>", rt)));
                }
                Ok(Expr::LiteralString(format!(
                    "type<{}>",
                    strip_type_wrapper(type_name)
                )))
            }
            "body" => {
                if let Some(decl) = &decl_opt {
                    let stmts: &[Stmt] = match decl {
                        Decl::FnDecl { body, .. } | Decl::MacroDecl { body, .. } => body,
                        _ => &[],
                    };
                    let source = Self::stmts_source(stmts);
                    return Ok(Expr::TokenStream(
                        crate::frontend::lexer::scanner::Scanner::token_stream_for(
                            &source,
                            Span::DUMMY,
                            false,
                        ),
                    ));
                }
                Ok(Expr::TokenStream(
                    crate::frontend::lexer::scanner::Scanner::token_stream_for(
                        "",
                        Span::DUMMY,
                        false,
                    ),
                ))
            }
            "attrs" => {
                let names: Vec<Expr> = decl_opt
                    .as_ref()
                    .map(|d| {
                        Self::decl_attributes(d)
                            .iter()
                            .map(|a| Expr::LiteralString(a.name.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(Expr::ArrayLiteral(names))
            }
            "add_attr" | "remove_attr" | "prepend_fields" | "add_field" | "prepend_body"
            | "append_body" | "replace" => {
                self.eval_type_decl_mutation(type_name, method, args, is_attribute_item)
            }
            _ => unreachable!(),
        }
    }

    fn eval_type_decl_mutation(
        &mut self,
        type_name: &str,
        method: &str,
        args: &[Expr],
        is_attribute_item: bool,
    ) -> Result<Expr, String> {
        // Resolve the mutable decl: attribute items live in their own map so
        // mutations are visible to the attribute expansion pass; ordinary
        // type decls mutate the shared registry.
        let clean = strip_type_wrapper(type_name).trim().to_string();
        let base = clean
            .split('<')
            .next()
            .unwrap_or(clean.as_str())
            .trim_end_matches("[]")
            .trim_end_matches('*')
            .trim_end_matches('&')
            .trim()
            .to_string();
        let key = if self.attribute_items.contains_key(&clean) {
            clean.clone()
        } else if self.attribute_items.contains_key(&base) {
            base.clone()
        } else if self.type_decls.contains_key(&clean) {
            clean.clone()
        } else {
            base.clone()
        };
        let in_attrs = self.attribute_items.contains_key(&key);
        let mut decl = if in_attrs {
            self.attribute_items
                .get(&key)
                .cloned()
                .ok_or_else(|| format!("Unknown type item '{}'", type_name))?
        } else {
            self.type_decls
                .get(&key)
                .cloned()
                .ok_or_else(|| format!("Unknown type '{}'", type_name))?
        };

        match method {
            "add_attr" => {
                let name = match args.first() {
                    Some(a) => self.extract_string_from_expr(a),
                    None => return Err("add_attr requires a name".into()),
                };
                let mut attr_args = Vec::new();
                for a in &args[1.min(args.len())..] {
                    attr_args.push(self.eval_expr(a).unwrap_or_else(|_| a.clone()));
                }
                if let Some(slot) = Self::decl_attributes_mut(&mut decl) {
                    slot.push(Attribute {
                        name,
                        args: attr_args,
                        span: Span::DUMMY,
                        binding: None,
                    });
                } else {
                    return Err(format!(
                        "add_attr is not supported on {} decls",
                        Self::decl_kind_name(&decl)
                    ));
                }
            }
            "remove_attr" => {
                let name = match args.first() {
                    Some(a) => self.extract_string_from_expr(a),
                    None => return Err("remove_attr requires a name".into()),
                };
                if let Some(slot) = Self::decl_attributes_mut(&mut decl) {
                    slot.retain(|a| a.name != name);
                }
            }
            "prepend_fields" | "add_field" => {
                // Accept MemberType object literals `{name, ty}` or
                // `(name, type)` argument pairs.
                let mut fields: Vec<(String, BaseType)> = Vec::new();
                if method == "add_field" {
                    if args.len() < 2 {
                        return Err("add_field requires (name, type)".into());
                    }
                    let fname = self.extract_string_from_expr(&args[0]);
                    let fty = self.extract_type_or_name(&args[1]);
                    fields.push((fname, BaseType::from_str(&fty)));
                } else {
                    for a in args {
                        let val = self.eval_expr(a).unwrap_or_else(|_| a.clone());
                        if let Expr::ObjectLiteral(stmts) = val {
                            let name = object_field_value(&stmts, "name")
                                .map(|e| self.extract_string_from_expr(&e))
                                .unwrap_or_default();
                            let ty = object_field_value(&stmts, "ty")
                                .or_else(|| object_field_value(&stmts, "type"))
                                .map(|e| self.extract_type_or_name(&e))
                                .unwrap_or_else(|| "unknown".to_string());
                            if !name.is_empty() {
                                fields.push((name, BaseType::from_str(&ty)));
                            }
                        }
                    }
                }
                if fields.is_empty() {
                    return Err(format!("{} requires field arguments", method));
                }
                match &mut decl {
                    Decl::StructDecl {
                        public_block,
                        layout_fields,
                        ..
                    } => {
                        let mut new_decls: Vec<Decl> = fields
                            .into_iter()
                            .map(|(name, ty)| Decl::VarDecl {
                                visibility: Visibility::Public,
                                editability: Editability::Editable,
                                type_node: ty.clone(),
                                place: Place::Local,
                                assign_op: "=".to_string(),
                                name,
                                value: Expr::Default(Some(ty)),
                            })
                            .collect();
                        let mut layout_additions = new_decls.clone();
                        layout_additions.append(layout_fields);
                        *layout_fields = layout_additions;
                        new_decls.append(public_block);
                        *public_block = new_decls;
                    }
                    Decl::BlueprintDecl {
                        definition: BlueprintDef::Explicit(bp_fields),
                        ..
                    } => {
                        let mut new_fields: Vec<BlueprintField> = fields
                            .into_iter()
                            .map(|(name, ty)| BlueprintField {
                                is_static: false,
                                name,
                                type_node: ty,
                                default_value: None,
                            })
                            .collect();
                        new_fields.append(bp_fields);
                        *bp_fields = new_fields;
                    }
                    _ => {
                        return Err(format!(
                            "{} is not supported on {} decls",
                            method,
                            Self::decl_kind_name(&decl)
                        ));
                    }
                }
            }
            "prepend_body" | "append_body" => {
                let ts = match args.first() {
                    Some(a) => match self.eval_expr(a).unwrap_or_else(|_| a.clone()) {
                        Expr::TokenStream(ts) => ts,
                        other => {
                            return Err(format!(
                                "{} requires a TokenStream argument, got {:?}",
                                method, other
                            ));
                        }
                    },
                    None => return Err(format!("{} requires a TokenStream", method)),
                };
                let new_stmts = self.tokenstream_to_stmts(&ts, false)?;
                match &mut decl {
                    Decl::FnDecl { body, .. } | Decl::MacroDecl { body, .. } => {
                        if method == "prepend_body" {
                            let mut combined = new_stmts;
                            combined.append(body);
                            *body = combined;
                        } else {
                            body.extend(new_stmts);
                        }
                    }
                    _ => {
                        return Err(format!(
                            "{} is not supported on {} decls",
                            method,
                            Self::decl_kind_name(&decl)
                        ));
                    }
                }
            }
            "replace" => {
                let stmts = match args.first() {
                    Some(a) => {
                        let val = self.eval_expr(a).unwrap_or_else(|_| a.clone());
                        match val {
                            Expr::TokenStream(ts) => self.tokenstream_to_stmts(&ts, true)?,
                            _ => {
                                return Err("replace requires a TokenStream of declarations".into());
                            }
                        }
                    }
                    None => return Err("replace requires a TokenStream".into()),
                };
                if in_attrs || is_attribute_item {
                    self.attribute_replacements.insert(key.clone(), stmts);
                } else {
                    // Ordinary type replacement: store as a splice-ready stmt
                    // list under the same key for downstream consumers.
                    self.attribute_replacements.insert(key.clone(), stmts);
                }
            }
            _ => unreachable!(),
        }

        if in_attrs {
            self.attribute_items.insert(key, decl);
        } else {
            self.type_decls.insert(key, decl);
        }
        Ok(Expr::LiteralVoid)
    }

    /// Best-effort source rendering of statements for `item.body()`.
    /// Covers the common statement/expression forms; exotic nodes degrade
    /// to their `as_str` rendering.
    pub fn stmts_source(stmts: &[Stmt]) -> String {
        stmts
            .iter()
            .map(Self::stmt_source)
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn stmt_source(stmt: &Stmt) -> String {
        match stmt {
            Stmt::ExpressionStmt(e) | Stmt::CallStmt(e) => format!("{};", Self::expr_source(e)),
            Stmt::ReturnStmt(Some(e)) => format!("return {};", Self::expr_source(e)),
            Stmt::ReturnStmt(None) => "return;".to_string(),
            Stmt::Declaration(decl) => Self::decl_source(decl),
            Stmt::ReassignStmt { target, op, value } => format!(
                "{} {} {};",
                Self::expr_source(target),
                op,
                Self::expr_source(value)
            ),
            Stmt::Block(inner) | Stmt::ThisBlock(inner) => {
                format!("{{\n{}\n}}", Self::stmts_source(inner))
            }
            Stmt::IfStmt {
                condition,
                then_block,
                else_block,
            } => {
                let mut s = format!(
                    "if ({}) {{\n{}\n}}",
                    Self::expr_source(condition),
                    Self::stmts_source(then_block)
                );
                if let Some(eb) = else_block {
                    s.push_str(&format!(" else {{\n{}\n}}", Self::stmts_source(eb)));
                }
                s
            }
            Stmt::Splice(inner) => Self::stmts_source(inner),
            _ => format!("{:?}", stmt),
        }
    }

    fn decl_source(decl: &Decl) -> String {
        match decl {
            Decl::VarDecl {
                type_node,
                name,
                value,
                ..
            } => format!(
                "{} {} = {};",
                type_node.as_str(),
                name,
                Self::expr_source(value)
            ),
            Decl::FnDecl {
                name,
                params,
                return_type,
                body,
                ..
            } => {
                let ps: Vec<String> = params
                    .iter()
                    .map(|p| format!("{}: {}", p.name, p.type_node.as_str()))
                    .collect();
                format!(
                    "fn {}({}) -> {} {{\n{}\n}}",
                    name,
                    ps.join(", "),
                    return_type.as_str(),
                    Self::stmts_source(body)
                )
            }
            _ => format!("{:?}", decl),
        }
    }

    pub fn expr_source(expr: &Expr) -> String {
        match expr {
            Expr::BinaryOp {
                left,
                operator,
                right,
            } => format!(
                "({} {} {})",
                Self::expr_source(left),
                operator,
                Self::expr_source(right)
            ),
            Expr::UnaryOp { operator, operand } => {
                format!("{}{}", operator, Self::expr_source(operand))
            }
            Expr::Call { callee, args, .. } => format!(
                "{}({})",
                Self::expr_source(callee),
                args.iter()
                    .map(Self::expr_source)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Expr::MacroCall { callee, args } => format!(
                "{}({})",
                Self::expr_source(callee),
                args.iter()
                    .map(Self::expr_source)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Expr::PropertyAccess { object, property } => {
                format!("{}.{}", Self::expr_source(object), property)
            }
            Expr::IndexAccess { object, indices } => format!(
                "{}[{}]",
                Self::expr_source(object),
                indices
                    .iter()
                    .map(Self::expr_source)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Expr::ArrayLiteral(elems) => format!(
                "[{}]",
                elems
                    .iter()
                    .map(Self::expr_source)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Expr::TokenStream(ts) => format!("#{{{}}}", ts.as_str()),
            _ => expr.as_str(),
        }
    }
}

/// Register a top-level (or namespaced) decl into `type_decls` so
/// `impl type<T>` inspection methods can resolve it.
pub fn register_type_decl(registry: &mut HashMap<String, Decl>, prefix: &str, decl: &Decl) {
    let key = |name: &str| {
        if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{}::{}", prefix, name)
        }
    };
    match decl {
        Decl::StructDecl { name, .. }
        | Decl::EnumDecl { name, .. }
        | Decl::BlueprintDecl { name, .. }
        | Decl::FnDecl { name, .. }
        | Decl::MacroDecl { name, .. }
        | Decl::ObjectDecl { name, .. }
        | Decl::BlockDecl { name, .. }
        | Decl::DefineDecl { name, .. }
        | Decl::VarDecl { name, .. }
        | Decl::ArrayDecl { name, .. } => {
            registry.insert(key(name), decl.clone());
        }
        Decl::NamespaceDecl { name, decls, .. } => {
            let inner_prefix = key(name);
            for d in decls {
                register_type_decl(registry, &inner_prefix, d);
            }
        }
        Decl::CompileDecl { name, decls } => {
            // Anonymous `@compile :: { ... }` blocks declare compile-time
            // types that behave as program-level decls for reflection;
            // named `@compile Ns :: { ... }` blocks keep their namespace.
            let inner_prefix = if name == "@compile" {
                prefix.to_string()
            } else if prefix.is_empty() {
                name.clone()
            } else {
                format!("{}::{}", prefix, name)
            };
            for d in decls {
                register_type_decl(registry, &inner_prefix, d);
            }
        }
        _ => {}
    }
}
