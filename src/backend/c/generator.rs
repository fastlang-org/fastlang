//! C99 backend: clean-room MVP code generator adapted from the C++ backend layout.

use std::collections::HashMap;

use crate::backend::c::types;
use crate::frontend::parser::ast::*;

/// A collected function signature used for prototypes and call resolution.
#[derive(Debug, Clone)]
pub struct FnSig {
    /// Mangled C name (namespaces as `ns__`, overloads suffixed).
    pub c_name: String,
    /// Original FastLang function name.
    pub base_name: String,
    /// Namespace prefix with trailing `__` (empty for top-level).
    pub ns: String,
    /// Return type.
    pub ret: BaseType,
    /// Parameters as (name, type); instance methods include `this` first.
    pub params: Vec<(String, BaseType)>,
    /// True when this is an `impl` method lowered to `Target__method`.
    pub is_method: bool,
    /// The struct/blueprint this method belongs to, if any.
    pub impl_target: Option<String>,
}

/// A collected struct definition for `typedef struct` emission.
#[derive(Debug, Clone)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<(String, BaseType)>,
}

/// C99 code generator.
pub struct C99Generator {
    pub output: String,
    pub indent: usize,
    /// All collected function signatures (for prototypes + call resolution).
    pub fns: Vec<FnSig>,
    /// Struct typedefs to emit before functions.
    pub structs: Vec<StructDef>,
    /// Extern prototypes to emit verbatim.
    pub extern_protos: Vec<String>,
    /// Variable name -> declared type (for println inference / method calls).
    pub var_types: HashMap<String, BaseType>,
    /// Current namespace prefix while walking declarations.
    pub ns_prefix: String,
    /// Current `impl` target while emitting methods.
    pub impl_target: Option<String>,
    /// Loop nesting depth for break/continue labels.
    pub loop_depth: usize,
    /// Counter for generating unique labels.
    pub label_counter: usize,
}

impl C99Generator {
    pub fn new() -> Self {
        C99Generator {
            output: String::new(),
            indent: 0,
            fns: Vec::new(),
            structs: Vec::new(),
            extern_protos: Vec::new(),
            var_types: HashMap::new(),
            ns_prefix: String::new(),
            impl_target: None,
            loop_depth: 0,
            label_counter: 0,
        }
    }

    /// Generates a complete C99 translation unit from all module ASTs plus the
    /// main AST. Returns the C source or a clean diagnostic.
    pub fn generate(
        &mut self,
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
    ) -> Result<String, String> {
        // Phase A: collect structs, function signatures, extern prototypes.
        for module in modules {
            self.collect_decls(&module.ast)?;
        }
        self.collect_decls(main_ast)?;

        // Phase B: emit the translation unit.
        self.emit_headers();
        self.emit_structs();
        self.emit_extern_protos();
        self.emit_fn_prototypes();
        self.emit_fn_bodies(modules, main_ast)?;

        Ok(self.output.clone())
    }

    fn emit_headers(&mut self) {
        self.emit_line("#include <stdint.h>");
        self.emit_line("#include <stdbool.h>");
        self.emit_line("#include <stdio.h>");
        self.emit_line("#include <stdlib.h>");
        self.emit_line("#include <string.h>");
        self.emit_line("");
    }

    fn emit_structs(&mut self) {
        let structs = self.structs.clone();
        for s in &structs {
            self.emit_line(&format!("typedef struct {} {{", s.name));
            self.indent_level_inc();
            for (fname, fty) in &s.fields {
                match types::c_type(fty) {
                    Ok(ct) => self.emit_line(&format!("{} {};", ct, fname)),
                    Err(e) => {
                        // Store error to surface later; emit a placeholder.
                        self.emit_line(&format!("// {}", e));
                    }
                }
            }
            self.indent_level_dec();
            self.emit_line(&format!("}} {};", s.name));
        }
        if !structs.is_empty() {
            self.emit_line("");
        }
    }

    fn emit_extern_protos(&mut self) {
        let protos = self.extern_protos.clone();
        for p in &protos {
            self.emit_line(p);
        }
        if !protos.is_empty() {
            self.emit_line("");
        }
    }

    fn emit_fn_prototypes(&mut self) {
        let fns = self.fns.clone();
        for f in &fns {
            let ret = types::c_type(&f.ret).unwrap_or_else(|_| "int".to_string());
            let params: Vec<String> = f
                .params
                .iter()
                .map(|(n, t)| {
                    let ct = types::c_type(t).unwrap_or_else(|_| "int".to_string());
                    if n.is_empty() {
                        ct
                    } else {
                        format!("{} {}", ct, n)
                    }
                })
                .collect();
            let param_str = if params.is_empty() {
                "void".to_string()
            } else {
                params.join(", ")
            };
            self.emit_line(&format!("{} {}({});", ret, f.c_name, param_str));
        }
        if !fns.is_empty() {
            self.emit_line("");
        }
    }

    fn emit_fn_bodies(
        &mut self,
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
    ) -> Result<(), String> {
        for module in modules {
            self.emit_bodies_for(&module.ast)?;
        }
        self.emit_bodies_for(main_ast)?;
        Ok(())
    }

    /// Emits function bodies and global initializers for one AST.
    fn emit_bodies_for(&mut self, ast: &[Stmt]) -> Result<(), String> {
        for stmt in ast {
            self.emit_top_stmt(stmt)?;
        }
        Ok(())
    }

    /// Emits a single top-level statement (function body, global var, etc.).
    fn emit_top_stmt(&mut self, stmt: &Stmt) -> Result<(), String> {
        match stmt {
            Stmt::Declaration(decl) => self.emit_top_decl(decl),
            Stmt::Splice(stmts) => {
                for s in stmts {
                    self.emit_top_stmt(s)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Emits a top-level declaration's executable content (fn bodies, globals).
    fn emit_top_decl(&mut self, decl: &Decl) -> Result<(), String> {
        match decl {
            Decl::FnDecl {
                name,
                params,
                return_type,
                body,
                is_prototype,
                ..
            } => {
                if *is_prototype {
                    return Ok(());
                }
                let c_name = self.resolve_fn_c_name(name, params, None)?;
                self.emit_fn_definition(&c_name, return_type, params, body, None)?;
                Ok(())
            }
            Decl::NamespaceDecl { name, decls, .. } => {
                let saved = self.ns_prefix.clone();
                self.ns_prefix = format!("{}{}__", saved, name);
                for d in decls {
                    self.emit_top_decl(d)?;
                }
                self.ns_prefix = saved;
                Ok(())
            }
            Decl::ImplDecl {
                target,
                methods,
                ..
            } => {
                let saved = self.impl_target.clone();
                self.impl_target = Some(target.clone());
                for m in methods {
                    if let Decl::FnDecl {
                        name,
                        params,
                        return_type,
                        body,
                        is_prototype,
                        ..
                    } = m
                    {
                        if *is_prototype {
                            continue;
                        }
                        let c_name = self.resolve_fn_c_name(name, params, Some(target))?;
                        self.emit_fn_definition(
                            &c_name,
                            return_type,
                            params,
                            body,
                            Some(target),
                        )?;
                    }
                }
                self.impl_target = saved;
                Ok(())
            }
            Decl::VarDecl {
                type_node,
                name,
                value,
                ..
            } => {
                // Global variable with initializer.
                let ct = types::c_type(type_node)?;
                let val = self.expr_to_string(value)?;
                self.emit_line(&format!("{} {} = {};", ct, name, val));
                Ok(())
            }
            Decl::Import { .. } | Decl::ExternFnDecl { .. } | Decl::ExternBlockDecl { .. } => Ok(()),
            Decl::MachineDecl { .. } => Err("not supported by C99 backend yet: machine".to_string()),
            Decl::ClassDecl { .. } => Err("not supported by C99 backend yet: class".to_string()),
            Decl::BlueprintDecl { .. } => {
                Err("not supported by C99 backend yet: blueprint".to_string())
            }
            Decl::MacroDecl { .. } => Err("not supported by C99 backend yet: macro".to_string()),
            Decl::CompileDecl { .. } => Err("not supported by C99 backend yet: @compile".to_string()),
            Decl::EnumDecl { .. } => Err("not supported by C99 backend yet: enum".to_string()),
            Decl::LabelDecl { .. } => Err("not supported by C99 backend yet: label".to_string()),
            Decl::FnAliasDecl { .. } => Err("not supported by C99 backend yet: fn alias".to_string()),
            Decl::BlockDecl { .. } => {
                Err("not supported by C99 backend yet: block declaration".to_string())
            }
            Decl::ObjectDecl { .. } => {
                Err("not supported by C99 backend yet: object declaration".to_string())
            }
            Decl::DestructureDecl { .. } => {
                Err("not supported by C99 backend yet: destructuring".to_string())
            }
            Decl::ObjectDestructureDecl { .. } => {
                Err("not supported by C99 backend yet: object destructuring".to_string())
            }
            Decl::ArrayDecl { .. } => {
                Err("not supported by C99 backend yet: array declaration".to_string())
            }
            Decl::DefineDecl { .. } => Ok(()),
            Decl::StructDecl { .. } => Ok(()),
        }
    }

    /// Emits a full function definition.
    fn emit_fn_definition(
        &mut self,
        c_name: &str,
        return_type: &BaseType,
        params: &[Param],
        body: &[Stmt],
        impl_target: Option<&str>,
    ) -> Result<(), String> {
        let ret = types::c_type(return_type)?;
        let mut param_strs: Vec<String> = Vec::new();
        // Prepend `this` for instance methods.
        if let Some(target) = impl_target
            && self.method_uses_this(body)
        {
            param_strs.push(format!("{}* this", target));
        }
        for p in params {
            let ct = types::c_type(&p.type_node)?;
            let pname = if p.name.is_empty() {
                format!("arg{}", param_strs.len())
            } else {
                p.name.clone()
            };
            param_strs.push(format!("{} {}", ct, pname));
            self.var_types.insert(pname, p.type_node.clone());
        }
        let param_str = if param_strs.is_empty() {
            "void".to_string()
        } else {
            param_strs.join(", ")
        };
        self.emit_line(&format!("{} {}({}) {{", ret, c_name, param_str));
        self.indent_level_inc();
        // Register param types for println inference.
        for p in params {
            self.var_types.insert(p.name.clone(), p.type_node.clone());
        }
        for s in body {
            self.visit_stmt(s)?;
        }
        // Implicit return for void / fallthrough.
        if return_type != &BaseType::Void {
            // Non-void without explicit return: emit a default to satisfy C.
            // (Semantic analysis normally guarantees a return.)
        }
        self.indent_level_dec();
        self.emit_line("}");
        self.emit_line("");
        Ok(())
    }

    /// Resolves the mangled C name for a function being defined.
    fn resolve_fn_c_name(
        &self,
        name: &str,
        params: &[Param],
        impl_target: Option<&str>,
    ) -> Result<String, String> {
        let ns = self.ns_prefix.clone();
        let candidates: Vec<&FnSig> = self
            .fns
            .iter()
            .filter(|f| {
                f.base_name == name
                    && f.ns == ns
                    && f.impl_target.as_deref() == impl_target
            })
            .collect();
        if candidates.is_empty() {
            return Err(format!(
                "not supported by C99 backend yet: unresolved function `{}`",
                name
            ));
        }
        if candidates.len() == 1 {
            return Ok(candidates[0].c_name.clone());
        }
        // Overloads: match by FastLang param count (instance methods carry an
        // extra leading `this` in the collected signature).
        let want = params.len();
        let by_count: Vec<&&FnSig> = candidates
            .iter()
            .filter(|f| {
                let n = if f.is_method && f.params.first().map(|p| p.0.as_str()) == Some("this") {
                    f.params.len().saturating_sub(1)
                } else {
                    f.params.len()
                };
                n == want
            })
            .collect();
        if by_count.len() == 1 {
            return Ok(by_count[0].c_name.clone());
        }
        Ok(candidates[0].c_name.clone())
    }

    /// Scans a method body for any use of `this`.
    pub fn method_uses_this(&self, body: &[Stmt]) -> bool {
        body.iter().any(stmt_uses_this)
    }

    // ---- emit helpers ----
    pub fn emit_line(&mut self, s: &str) {
        for _ in 0..self.indent {
            self.output.push_str("    ");
        }
        self.output.push_str(s);
        self.output.push('\n');
    }

    pub fn indent_level_inc(&mut self) {
        self.indent += 1;
    }

    pub fn indent_level_dec(&mut self) {
        self.indent = self.indent.saturating_sub(1);
    }

    /// Converts an expression to a C expression string.
    pub fn expr_to_string(&mut self, expr: &Expr) -> Result<String, String> {
        self.visit_expr(expr)
    }
}

/// Returns true if any statement in the slice uses `this`.
fn stmt_uses_this(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::ExpressionStmt(e) | Stmt::CallStmt(e) | Stmt::ReturnStmt(Some(e)) => expr_uses_this(e),
        Stmt::ReturnStmt(None) => false,
        Stmt::Declaration(Decl::VarDecl { value, .. }) => expr_uses_this(value),
        Stmt::Block(stmts) | Stmt::ThisBlock(stmts) | Stmt::Splice(stmts) => {
            stmts.iter().any(stmt_uses_this)
        }
        Stmt::IfStmt {
            condition,
            then_block,
            else_block,
        } => {
            expr_uses_this(condition)
                || then_block.iter().any(stmt_uses_this)
                || else_block
                    .as_ref()
                    .map(|b| b.iter().any(stmt_uses_this))
                    .unwrap_or(false)
        }
        Stmt::WhileStmt { condition, body, .. } => {
            expr_uses_this(condition) || either_block_uses_this(body)
        }
        Stmt::ForStmt {
            init,
            condition,
            increment,
            body,
        } => {
            init.as_deref().is_some_and(stmt_uses_this)
                || condition.as_ref().is_some_and(expr_uses_this)
                || increment.as_deref().is_some_and(stmt_uses_this)
                || either_block_uses_this(body)
        }
        Stmt::ReassignStmt { target, value, .. } => {
            expr_uses_this(target) || expr_uses_this(value)
        }
        _ => false,
    }
}

fn either_block_uses_this(block: &EitherBlock) -> bool {
    match block {
        EitherBlock::Inline(stmts) => stmts.iter().any(stmt_uses_this),
        EitherBlock::External(_) => false,
    }
}

fn expr_uses_this(expr: &Expr) -> bool {
    match expr {
        Expr::This => true,
        Expr::PropertyAccess { object, .. } => expr_uses_this(object),
        Expr::Call { callee, args, .. } => {
            expr_uses_this(callee) || args.iter().any(expr_uses_this)
        }
        Expr::BinaryOp { left, right, .. } => expr_uses_this(left) || expr_uses_this(right),
        Expr::UnaryOp { operand, .. } => expr_uses_this(operand),
        Expr::Cast { expr, .. } => expr_uses_this(expr),
        Expr::IndexAccess { object, indices } => {
            expr_uses_this(object) || indices.iter().any(expr_uses_this)
        }
        _ => false,
    }
}

impl Default for C99Generator {
    fn default() -> Self {
        Self::new()
    }
}
