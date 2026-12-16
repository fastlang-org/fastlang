pub mod expr;
pub mod macro_exec;
pub mod reflection;
pub mod stmt;
pub mod substitute;
pub mod user_attributes;

#[allow(unused_imports)]
pub use expr::*;
#[allow(unused_imports)]
pub use macro_exec::*;
#[allow(unused_imports)]
pub use reflection::*;
#[allow(unused_imports)]
pub use stmt::*;
pub use substitute::*;

use crate::frontend::parser::ast::*;
use crate::middle_end::interpreter::env::InterpreterEnv;
use crate::middle_end::semantic::environment::{Environment, FnSignature, SymbolKind};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub fn is_literal(expr: &Expr) -> bool {
    match expr {
        Expr::LiteralInt(_)
        | Expr::LiteralUInt(_)
        | Expr::LiteralFloat(_)
        | Expr::LiteralBool(_)
        | Expr::LiteralChar(_)
        | Expr::LiteralUChar(_)
        | Expr::LiteralString(_)
        | Expr::LiteralVoid
        | Expr::TokenStream(_) => true,
        Expr::ArrayLiteral(elems) => elems.iter().all(is_literal),
        // Comptime `Option` constructors and object literal bags are values.
        Expr::Identifier(id) if id == "None" => true,
        Expr::Call { callee, args, .. } if matches!(&**callee, Expr::Identifier(id) if id == "Some") => {
            args.iter().all(is_literal)
        }
        Expr::ObjectLiteral(stmts) => stmts.iter().all(|s| match s {
            Stmt::ReassignStmt { value, .. } => is_literal(value),
            Stmt::Declaration(Decl::VarDecl { value, .. }) => is_literal(value),
            _ => false,
        }),
        _ => false,
    }
}

pub fn apply_reassign_op(cur: &Expr, op: &str, rhs: &Expr) -> Option<Expr> {
    match (cur, op, rhs) {
        (Expr::LiteralInt(a), "+=", Expr::LiteralInt(b)) => Some(Expr::LiteralInt(a + b)),
        (Expr::LiteralInt(a), "-=", Expr::LiteralInt(b)) => Some(Expr::LiteralInt(a - b)),
        (Expr::LiteralInt(a), "*=", Expr::LiteralInt(b)) => Some(Expr::LiteralInt(a * b)),
        (Expr::LiteralInt(a), "/=", Expr::LiteralInt(b)) if *b != 0 => {
            Some(Expr::LiteralInt(a / b))
        }
        (Expr::LiteralFloat(a), "+=", Expr::LiteralFloat(b)) => Some(Expr::LiteralFloat(a + b)),
        (Expr::LiteralFloat(a), "-=", Expr::LiteralFloat(b)) => Some(Expr::LiteralFloat(a - b)),
        (Expr::LiteralFloat(a), "*=", Expr::LiteralFloat(b)) => Some(Expr::LiteralFloat(a * b)),
        (Expr::LiteralFloat(a), "/=", Expr::LiteralFloat(b)) if *b != 0.0 => {
            Some(Expr::LiteralFloat(a / b))
        }
        (Expr::LiteralInt(a), "+=", Expr::LiteralFloat(b)) => {
            Some(Expr::LiteralFloat(*a as f64 + b))
        }
        (Expr::LiteralFloat(a), "+=", Expr::LiteralInt(b)) => {
            Some(Expr::LiteralFloat(a + *b as f64))
        }
        (Expr::LiteralString(a), "+=", Expr::LiteralString(b)) => {
            Some(Expr::LiteralString(format!("{}{}", a, b)))
        }
        (Expr::LiteralString(a), "+=", Expr::LiteralChar(b)) => {
            Some(Expr::LiteralString(format!("{}{}", a, b)))
        }
        (Expr::LiteralString(a), "+=", Expr::LiteralUChar(b)) => {
            let ch = std::char::from_u32(*b).unwrap_or('\0');
            Some(Expr::LiteralString(format!("{}{}", a, ch)))
        }
        _ => None,
    }
}

pub fn is_known_type_name(s: &str) -> bool {
    let clean = s.trim_end_matches("[]").trim();
    let base = clean.split('<').next().unwrap_or(clean);
    matches!(
        base,
        "int8"
            | "int16"
            | "int32"
            | "int"
            | "int64"
            | "int128"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint"
            | "uint64"
            | "uint128"
            | "usize"
            | "isize"
            | "float32"
            | "float"
            | "float64"
            | "float128"
            | "char"
            | "uchar"
            | "str"
            | "ustr"
            | "bool"
            | "void"
            | "type"
            | "array"
    )
}

#[inline]
pub fn strip_generic_wrapper<'a>(s: &'a str, prefix: &str) -> &'a str {
    if let Some(rest) = s.strip_prefix(prefix) {
        if let Some(inner) = rest.strip_suffix('>') {
            return inner;
        }
    }
    s
}

#[inline]
pub fn strip_type_wrapper(s: &str) -> &str {
    let mut res = strip_generic_wrapper(s, "type<");
    for prefix in &["blueprint::", "struct::", "enum::"] {
        if let Some(rest) = res.strip_prefix(prefix) {
            res = rest;
            break;
        }
    }
    res
}

pub fn is_typeof_callee(callee: &Expr) -> bool {
    match callee {
        Expr::Identifier(id) => id == "typeof",
        Expr::NamespaceAccess {
            namespace,
            property,
        } if namespace == "@compile" => match &**property {
            Expr::Identifier(id) => id == "typeof",
            _ => false,
        },
        _ => false,
    }
}

pub fn has_compile_operations(stmts: &[Stmt]) -> bool {
    fn check_expr(e: &Expr) -> bool {
        match e {
            Expr::NamespaceAccess { namespace, .. } if namespace == "@compile" => true,
            Expr::Call { callee, args, .. } => {
                if check_expr(callee) {
                    return true;
                }
                args.iter().any(check_expr)
            }
            Expr::BinaryOp { left, right, .. } => check_expr(left) || check_expr(right),
            Expr::UnaryOp { operand, .. } => check_expr(operand),
            Expr::Cast { expr, .. } => check_expr(expr),
            Expr::PropertyAccess { object, .. } => check_expr(object),
            Expr::ArrayLiteral(elements) => elements.iter().any(check_expr),
            _ => false,
        }
    }

    fn check_stmt(s: &Stmt) -> bool {
        match s {
            Stmt::CompileValidation { .. } => true,
            Stmt::Declaration(Decl::CompileDecl { .. }) => true,
            Stmt::CallStmt(e) | Stmt::ExpressionStmt(e) => check_expr(e),
            Stmt::ReturnStmt(Some(e)) => check_expr(e),
            Stmt::ReassignStmt { value, .. } => check_expr(value),
            Stmt::IfStmt {
                condition,
                then_block,
                else_block,
            } => {
                check_expr(condition)
                    || then_block.iter().any(check_stmt)
                    || else_block
                        .as_ref()
                        .is_some_and(|eb| eb.iter().any(check_stmt))
            }
            Stmt::WhileStmt {
                condition, body, ..
            } => {
                check_expr(condition)
                    || match body {
                        EitherBlock::Inline(stmts) => stmts.iter().any(check_stmt),
                        EitherBlock::External(e) => check_expr(e),
                    }
            }
            Stmt::LoopStmt { count, body } => {
                count.as_ref().is_some_and(check_expr)
                    || match body {
                        EitherBlock::Inline(stmts) => stmts.iter().any(check_stmt),
                        EitherBlock::External(e) => check_expr(e),
                    }
            }
            Stmt::ForStmt { body, .. } => match body {
                EitherBlock::Inline(stmts) => stmts.iter().any(check_stmt),
                EitherBlock::External(e) => check_expr(e),
            },
            Stmt::Block(stmts) | Stmt::ThisBlock(stmts) => stmts.iter().any(check_stmt),
            _ => false,
        }
    }

    stmts.iter().any(check_stmt)
}

pub(crate) fn substitute_this_in_expr(expr: &Expr, replacement: &Expr) -> Expr {
    match expr {
        Expr::This => replacement.clone(),
        Expr::PropertyAccess { object, property } => Expr::PropertyAccess {
            object: Box::new(substitute_this_in_expr(object, replacement)),
            property: property.clone(),
        },
        Expr::UnaryOp { operator, operand } => Expr::UnaryOp {
            operator: operator.clone(),
            operand: Box::new(substitute_this_in_expr(operand, replacement)),
        },
        Expr::BinaryOp {
            left,
            operator,
            right,
        } => Expr::BinaryOp {
            left: Box::new(substitute_this_in_expr(left, replacement)),
            operator: operator.clone(),
            right: Box::new(substitute_this_in_expr(right, replacement)),
        },
        _ => expr.clone(),
    }
}

pub(crate) fn expr_contains_this(expr: &Expr) -> bool {
    match expr {
        Expr::This => true,
        Expr::PropertyAccess { object, .. } => expr_contains_this(object),
        Expr::UnaryOp { operand, .. } => expr_contains_this(operand),
        Expr::BinaryOp { left, right, .. } => expr_contains_this(left) || expr_contains_this(right),
        Expr::Call { callee, args, .. } => {
            expr_contains_this(callee) || args.iter().any(expr_contains_this)
        }
        _ => false,
    }
}

#[allow(clippy::type_complexity)]
pub struct Interpreter {
    pub env: InterpreterEnv,
    pub functions: HashMap<String, (Vec<BaseType>, Vec<Param>, Vec<Stmt>)>,
    pub compile_functions: HashMap<String, (Vec<BaseType>, Vec<Param>, Vec<Stmt>)>,
    pub macros: HashMap<String, Vec<(Vec<Param>, Vec<Stmt>)>>,
    pub macro_aliases: HashMap<String, String>,
    pub macro_hygiene_id: u64,
    pub var_types: HashMap<String, String>,
    pub current_env: Option<Rc<RefCell<Environment>>>,
    pub fn_overloads: HashMap<String, Vec<FnSignature>>,
    pub split_functions: HashMap<String, (Vec<Param>, Vec<(Option<Expr>, String)>)>,
    pub in_function_body: bool,
    pub in_compile_block: bool,
    pub current_switch_type: Option<String>,
    pub current_type: Option<String>,
    pub target_backend: String,
    /// Program-level decl registry for `impl type<T>` inspection
    /// (`item.name()`, `item.fields()`, ...). Keyed by decl name.
    pub type_decls: HashMap<String, Decl>,
    /// Attribute `item` bindings: synthetic type name -> the attributed
    /// decl, mutated in place by `impl type<T>` methods during attribute
    /// expansion.
    pub attribute_items: HashMap<String, Decl>,
    /// `item.replace(...)` results: item key -> replacement statements.
    pub attribute_replacements: HashMap<String, Vec<Stmt>>,
    /// Paths registered via `@compile::insert_dependency`.
    pub pending_dependencies: Vec<String>,
    /// Current macro/attribute expansion nesting depth (hygiene + recursion
    /// guard).
    pub macro_expand_depth: u32,
}

impl Default for Interpreter {
    fn default() -> Self {
        Self::new()
    }
}

impl Interpreter {
    pub fn new() -> Self {
        Self {
            env: InterpreterEnv::new(),
            functions: HashMap::new(),
            compile_functions: HashMap::new(),
            macros: HashMap::new(),
            macro_aliases: HashMap::new(),
            macro_hygiene_id: 0,
            var_types: HashMap::new(),
            current_env: None,
            fn_overloads: HashMap::new(),
            split_functions: HashMap::new(),
            in_function_body: false,
            in_compile_block: false,
            current_switch_type: None,
            current_type: None,
            target_backend: "cpp".to_string(),
            type_decls: HashMap::new(),
            attribute_items: HashMap::new(),
            attribute_replacements: HashMap::new(),
            pending_dependencies: Vec::new(),
            macro_expand_depth: 0,
        }
    }

    pub fn snapshot_compile_functions(&mut self) {
        self.compile_functions = self.functions.clone();
    }

    pub fn load_from_program(
        &mut self,
        main_ast: &[Stmt],
        modules: &[crate::loader::LoadedModule],
    ) {
        let mut all_stmts = Vec::new();
        for m in modules {
            all_stmts.extend(m.ast.clone());
        }
        all_stmts.extend(main_ast.to_vec());

        for s in all_stmts {
            if let Stmt::Declaration(decl) = &s {
                crate::middle_end::interpreter::eval::expr::tokenstream::register_type_decl(
                    &mut self.type_decls,
                    "",
                    decl,
                );
            }
            if let Stmt::Declaration(decl) = s {
                match decl {
                    Decl::FnDecl {
                        name,
                        generics,
                        params,
                        body,
                        ..
                    } => {
                        self.functions.insert(name, (generics, params, body));
                    }
                    Decl::MacroDecl {
                        name,
                        params,
                        pattern,
                        body,
                        ..
                    } => {
                        let clean_m = name.trim_start_matches('$');
                        self.macros
                            .entry(name.clone())
                            .or_default()
                            .push((params.clone(), body.clone()));
                        if clean_m != name {
                            self.macros
                                .entry(clean_m.to_string())
                                .or_default()
                                .push((params.clone(), body.clone()));
                        }
                        for item in pattern {
                            if let MacroPatternItem::Keyword(MacroKeyword::Custom(kw)) = item {
                                self.macro_aliases
                                    .entry(kw.clone())
                                    .or_insert_with(|| name.clone());
                            }
                        }
                    }
                    Decl::ImplDecl {
                        target,
                        methods,
                        handle_block,
                        static_block,
                        ..
                    } => {
                        let clean_target = self.extract_clean_blueprint_name(&target);
                        for method in methods
                            .iter()
                            .chain(handle_block.iter())
                            .chain(static_block.iter())
                        {
                            if let Decl::FnDecl {
                                name,
                                generics,
                                params,
                                body,
                                ..
                            } = method
                            {
                                self.functions.insert(
                                    name.clone(),
                                    (generics.clone(), params.clone(), body.clone()),
                                );
                                self.functions.insert(
                                    format!("{}::{}", clean_target, name),
                                    (generics.clone(), params.clone(), body.clone()),
                                );
                            }
                        }
                    }
                    Decl::StructDecl {
                        name,
                        public_block,
                        private_block,
                        protected_block,
                        handle_block,
                        static_block,
                        ..
                    } => {
                        for m in public_block
                            .into_iter()
                            .chain(private_block)
                            .chain(protected_block)
                            .chain(handle_block)
                            .chain(static_block)
                        {
                            if let Decl::FnDecl {
                                name: fn_name,
                                generics,
                                params,
                                body,
                                ..
                            } = m
                            {
                                self.functions.insert(
                                    fn_name.clone(),
                                    (generics.clone(), params.clone(), body.clone()),
                                );
                                self.functions.insert(
                                    format!("{}::{}", name, fn_name),
                                    (generics, params, body),
                                );
                            }
                        }
                    }
                    Decl::EnumDecl {
                        name, handle_block, ..
                    } => {
                        for m in handle_block {
                            if let Decl::FnDecl {
                                name: fn_name,
                                generics,
                                params,
                                body,
                                ..
                            } = m
                            {
                                self.functions.insert(
                                    fn_name.clone(),
                                    (generics.clone(), params.clone(), body.clone()),
                                );
                                self.functions.insert(
                                    format!("{}::{}", name, fn_name),
                                    (generics, params, body),
                                );
                            }
                        }
                    }
                    Decl::NamespaceDecl { name, decls, .. } => {
                        for d in decls {
                            match d {
                                Decl::FnDecl {
                                    name: fn_name,
                                    generics,
                                    params,
                                    body,
                                    ..
                                } => {
                                    self.functions.insert(
                                        format!("{}::{}", name, fn_name),
                                        (generics.clone(), params.clone(), body.clone()),
                                    );
                                }
                                Decl::MacroDecl {
                                    name: m_name,
                                    params,
                                    body,
                                    ..
                                } => {
                                    let clean_m = m_name.trim_start_matches('$');
                                    self.macros
                                        .entry(format!("{}::{}", name, m_name))
                                        .or_default()
                                        .push((params.clone(), body.clone()));
                                    if clean_m != m_name {
                                        self.macros
                                            .entry(format!("{}::{}", name, clean_m))
                                            .or_default()
                                            .push((params.clone(), body.clone()));
                                    }
                                    self.macros
                                        .entry(m_name.clone())
                                        .or_default()
                                        .push((params.clone(), body.clone()));
                                    if clean_m != m_name {
                                        self.macros
                                            .entry(clean_m.to_string())
                                            .or_default()
                                            .push((params, body));
                                    }
                                }
                                Decl::NamespaceDecl {
                                    name: inner,
                                    decls: inner_decls,
                                    ..
                                } => {
                                    self.register_namespaced_decls(
                                        &format!("{}::{}", name, inner),
                                        inner_decls,
                                    );
                                }
                                _ => {}
                            }
                        }
                    }
                    Decl::CompileDecl { name, decls } => {
                        for d in decls {
                            match d {
                                Decl::FnDecl {
                                    name: fn_name,
                                    generics,
                                    params,
                                    body,
                                    ..
                                } => {
                                    self.functions.insert(
                                        format!("{}::{}", name, fn_name),
                                        (generics.clone(), params.clone(), body.clone()),
                                    );
                                }
                                Decl::ImplDecl {
                                    target,
                                    methods,
                                    handle_block,
                                    static_block,
                                    ..
                                } => {
                                    let clean_target = self.extract_clean_blueprint_name(&target);
                                    for method in methods
                                        .iter()
                                        .chain(handle_block.iter())
                                        .chain(static_block.iter())
                                    {
                                        if let Decl::FnDecl {
                                            name: method_name,
                                            generics,
                                            params,
                                            body,
                                            ..
                                        } = method
                                        {
                                            self.functions.insert(
                                                format!("{}::{}", clean_target, method_name),
                                                (generics.clone(), params.clone(), body.clone()),
                                            );
                                        }
                                    }
                                }
                                Decl::MacroDecl {
                                    name: m_name,
                                    params,
                                    body,
                                    ..
                                } => {
                                    let clean_m = m_name.trim_start_matches('$');
                                    self.macros
                                        .entry(format!("{}::{}", name, m_name))
                                        .or_default()
                                        .push((params.clone(), body.clone()));
                                    if clean_m != m_name {
                                        self.macros
                                            .entry(format!("{}::{}", name, clean_m))
                                            .or_default()
                                            .push((params.clone(), body.clone()));
                                    }
                                    self.macros
                                        .entry(m_name.clone())
                                        .or_default()
                                        .push((params.clone(), body.clone()));
                                    if clean_m != m_name {
                                        self.macros
                                            .entry(clean_m.to_string())
                                            .or_default()
                                            .push((params.clone(), body.clone()));
                                    }
                                    self.functions.insert(
                                        format!("{}::{}", name, m_name),
                                        (vec![], params.clone(), body.clone()),
                                    );
                                    self.functions.insert(
                                        format!("{}::{}", name, clean_m),
                                        (vec![], params.clone(), body.clone()),
                                    );
                                    self.functions.insert(
                                        m_name.clone(),
                                        (vec![], params.clone(), body.clone()),
                                    );
                                    self.functions.insert(
                                        clean_m.to_string(),
                                        (vec![], params.clone(), body.clone()),
                                    );
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn register_namespaced_decls(&mut self, ns_path: &str, decls: Vec<Decl>) {
        for d in decls {
            match d {
                Decl::FnDecl {
                    name: fn_name,
                    generics,
                    params,
                    body,
                    ..
                } => {
                    self.functions.insert(
                        format!("{}::{}", ns_path, fn_name),
                        (generics, params, body),
                    );
                }
                Decl::MacroDecl {
                    name: m_name,
                    params,
                    body,
                    ..
                } => {
                    let clean_m = m_name.trim_start_matches('$');
                    self.macros
                        .entry(format!("{}::{}", ns_path, m_name))
                        .or_default()
                        .push((params.clone(), body.clone()));
                    if clean_m != m_name {
                        self.macros
                            .entry(format!("{}::{}", ns_path, clean_m))
                            .or_default()
                            .push((params.clone(), body.clone()));
                    }
                    self.macros
                        .entry(m_name.clone())
                        .or_default()
                        .push((params.clone(), body.clone()));
                    if clean_m != m_name {
                        self.macros
                            .entry(clean_m.to_string())
                            .or_default()
                            .push((params.clone(), body.clone()));
                    }
                }
                Decl::NamespaceDecl {
                    name: inner,
                    decls: inner_decls,
                    ..
                } => {
                    self.register_namespaced_decls(&format!("{}::{}", ns_path, inner), inner_decls);
                }
                _ => {}
            }
        }
    }

    pub fn load_functions_from_env(&mut self, env: &Environment) {
        for (name, info) in &env.symbols {
            if let SymbolKind::Function {
                generics,
                params,
                body: Some(body),
                ..
            } = &info.kind
            {
                self.functions
                    .entry(name.clone())
                    .or_insert_with(|| (generics.clone(), params.clone(), body.clone()));
            } else if let SymbolKind::Macro { params, body, .. } = &info.kind {
                self.functions
                    .entry(name.clone())
                    .or_insert_with(|| (vec![], params.clone(), body.clone()));
            }
        }
        if let Some(ref parent) = env.parent {
            self.load_functions_from_env(&parent.borrow());
        }
    }

    pub fn lookup_fn(&self, name: &str) -> Option<(Vec<BaseType>, Vec<Param>)> {
        if let Some(sigs) = self.fn_overloads.get(name) {
            if let Some(sig) = sigs.iter().find(|s| !s.generics.is_empty()) {
                return Some((sig.generics.clone(), sig.params.clone()));
            }
            if let Some(sig) = sigs.first() {
                return Some((sig.generics.clone(), sig.params.clone()));
            }
        }
        if let Some(ref env_rc) = self.current_env {
            if let Some(info) = env_rc.borrow().lookup(name) {
                if let SymbolKind::Function {
                    generics, params, ..
                } = &info.kind
                {
                    return Some((generics.clone(), params.clone()));
                }
            }
        }
        if let Some((generics, params, _)) = self.functions.get(name) {
            return Some((generics.clone(), params.clone()));
        }
        None
    }
}
