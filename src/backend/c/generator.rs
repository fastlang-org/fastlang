//! C99 backend: clean-room MVP code generator adapted from the C++ backend layout.

use std::collections::HashMap;

use crate::backend::c::decl::is_primitive_type_name;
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
    pub is_inline: bool,
}

/// A collected struct definition for `typedef struct` emission.
#[derive(Debug, Clone)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<(String, BaseType)>,
    pub repr_c: bool,
    pub is_packed: bool,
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
    /// Return type of the function currently being emitted (for `return this`
    /// dereferencing when the return type is a struct value, not a pointer).
    pub current_return_type: Option<BaseType>,
    /// Names of types that are unsupported in C99 (enums, blueprints with
    /// generics, etc.). Impl blocks targeting these are skipped.
    pub unsupported_types: std::collections::HashSet<String>,
    /// Name of the function currently being emitted (for error context).
    pub current_fn_name: String,
    /// C names of functions that are actually called (for dead code elimination).
    pub needed_fns: std::collections::HashSet<String>,
    /// Current try/catch nesting depth (for control-flow exits).
    pub try_depth: usize,
    /// Stack of active try indices (for popping on return/break/continue).
    pub try_indices: Vec<String>,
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
            current_return_type: None,
            unsupported_types: std::collections::HashSet::new(),
            current_fn_name: String::new(),
            needed_fns: std::collections::HashSet::new(),
            try_depth: 0,
            try_indices: Vec::new(),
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

        // Phase A2: compute which functions are actually called (dead code
        // elimination). Only emit bodies for functions reachable from `main`.
        self.compute_needed_fns(modules, main_ast);

        // Phase B: emit the translation unit.
        self.emit_headers();
        self.emit_structs();
        self.emit_extern_protos();
        self.emit_fn_prototypes();
        self.emit_fn_bodies(modules, main_ast)?;

        Ok(self.output.clone())
    }

    fn emit_headers(&mut self) {
        // Embed the C99 runtime header directly (like C++ backend does).
        self.output
            .push_str(&crate::backend::c::runtime::generate_c_runtime_header());
        self.emit_line("");
    }

    fn emit_structs(&mut self) {
        let structs = self.structs.clone();
        let struct_names: std::collections::HashSet<String> =
            structs.iter().map(|s| s.name.clone()).collect();
        for s in &structs {
            let packed = if s.is_packed {
                " __attribute__((packed))"
            } else {
                ""
            };
            self.emit_line(&format!("typedef struct{} {} {{", packed, s.name));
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
        // Emit opaque struct forward declarations for method targets that
        // have no struct definition (e.g. blueprint/generic impl targets in
        // std modules). This allows `Name*` pointers in method prototypes.
        let mut opaque: Vec<String> = self
            .fns
            .iter()
            .filter(|f| f.is_method)
            .filter_map(|f| f.impl_target.clone())
            .filter(|t| !struct_names.contains(t))
            .collect();
        opaque.sort();
        opaque.dedup();
        for name in &opaque {
            // Skip names that collide with C keywords/types; the method
            // prototype will use the built-in C type instead.
            if is_c_keyword(name) {
                continue;
            }
            self.emit_line(&format!("typedef struct {} {};", name, name));
        }
        if !structs.is_empty() || !opaque.is_empty() {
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
            // Only emit prototypes for functions that are actually called.
            if !self.needed_fns.contains(&f.c_name) {
                continue;
            }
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
            let linkage = if f.is_inline { "static inline " } else { "" };
            self.emit_line(&format!("{}{} {}({});", linkage, ret, f.c_name, param_str));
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

    /// Computes which functions are actually called, starting from `main`.
    /// Only these functions will have bodies emitted (dead code elimination).
    fn compute_needed_fns(&mut self, modules: &[&crate::loader::LoadedModule], main_ast: &[Stmt]) {
        // Build a map from function C name to the set of C names it calls.
        let mut call_graph: HashMap<String, Vec<String>> = HashMap::new();
        // Collect all function bodies for scanning.
        let mut all_bodies: Vec<(String, Vec<Stmt>)> = Vec::new();
        for module in modules {
            self.collect_fn_bodies(&module.ast, &mut all_bodies);
        }
        self.collect_fn_bodies(main_ast, &mut all_bodies);
        // Build call graph.
        for (c_name, body) in &all_bodies {
            let mut calls = Vec::new();
            self.scan_body_for_calls(body, &mut calls);
            call_graph.insert(c_name.clone(), calls);
        }
        // BFS from `main`.
        let mut queue = vec!["main".to_string()];
        while let Some(name) = queue.pop() {
            if !self.needed_fns.insert(name.clone()) {
                continue;
            }
            if let Some(callees) = call_graph.get(&name) {
                for callee in callees {
                    if !self.needed_fns.contains(callee) {
                        queue.push(callee.clone());
                    }
                }
            }
        }
        // Debug: print needed functions.
        if std::env::var("C99_DEBUG").is_ok() {
            eprintln!("=== Needed functions ===");
            let mut sorted: Vec<_> = self.needed_fns.iter().collect();
            sorted.sort();
            for f in sorted {
                eprintln!("  {}", f);
            }
        }
    }

    /// Collects function bodies from an AST for call-graph analysis.
    fn collect_fn_bodies(&self, ast: &[Stmt], out: &mut Vec<(String, Vec<Stmt>)>) {
        for stmt in ast {
            match stmt {
                Stmt::Declaration(decl) => self.collect_decl_bodies(decl, out),
                Stmt::Splice(stmts) => self.collect_fn_bodies(stmts, out),
                _ => {}
            }
        }
    }

    /// Collects function bodies from a declaration.
    fn collect_decl_bodies(&self, decl: &Decl, out: &mut Vec<(String, Vec<Stmt>)>) {
        match decl {
            Decl::FnDecl {
                name,
                params,
                body,
                is_prototype,
                ..
            } => {
                if !is_prototype && let Some(sig) = self.resolve_fn_sig(name, params.len()) {
                    out.push((sig.c_name.clone(), body.clone()));
                }
            }
            Decl::NamespaceDecl { decls, .. } => {
                for d in decls {
                    self.collect_decl_bodies(d, out);
                }
            }
            Decl::ImplDecl { methods, .. } => {
                for m in methods {
                    self.collect_decl_bodies(m, out);
                }
            }
            Decl::StructDecl { handle_block, .. } => {
                for m in handle_block {
                    self.collect_decl_bodies(m, out);
                }
            }
            Decl::ClassDecl {
                public_block,
                private_block,
                handle_block,
                ..
            } => {
                for b in public_block.iter().chain(private_block.iter()) {
                    self.collect_decl_bodies(b, out);
                }
                for m in handle_block {
                    self.collect_decl_bodies(m, out);
                }
            }
            _ => {}
        }
    }

    /// Scans a function body for calls to other functions.
    fn scan_body_for_calls(&self, body: &[Stmt], calls: &mut Vec<String>) {
        for stmt in body {
            self.scan_stmt_for_calls(stmt, calls);
        }
    }

    /// Scans a statement for function calls.
    fn scan_stmt_for_calls(&self, stmt: &Stmt, calls: &mut Vec<String>) {
        match stmt {
            Stmt::ExpressionStmt(e) | Stmt::CallStmt(e) | Stmt::ReturnStmt(Some(e)) => {
                self.scan_expr_for_calls(e, calls);
            }
            Stmt::ReturnStmt(None) => {}
            Stmt::Declaration(Decl::VarDecl { value, .. }) => {
                self.scan_expr_for_calls(value, calls);
            }
            Stmt::Block(stmts) | Stmt::ThisBlock(stmts) | Stmt::Splice(stmts) => {
                for s in stmts {
                    self.scan_stmt_for_calls(s, calls);
                }
            }
            Stmt::IfStmt {
                condition,
                then_block,
                else_block,
            } => {
                self.scan_expr_for_calls(condition, calls);
                for s in then_block {
                    self.scan_stmt_for_calls(s, calls);
                }
                if let Some(eb) = else_block {
                    for s in eb {
                        self.scan_stmt_for_calls(s, calls);
                    }
                }
            }
            Stmt::WhileStmt { condition, body } => {
                self.scan_expr_for_calls(condition, calls);
                match body {
                    EitherBlock::Inline(stmts) => {
                        for s in stmts {
                            self.scan_stmt_for_calls(s, calls);
                        }
                    }
                    EitherBlock::External(e) => self.scan_expr_for_calls(e, calls),
                }
            }
            Stmt::ForStmt {
                init,
                condition,
                increment,
                body,
            } => {
                if let Some(s) = init {
                    self.scan_stmt_for_calls(s, calls);
                }
                if let Some(e) = condition {
                    self.scan_expr_for_calls(e, calls);
                }
                if let Some(s) = increment {
                    self.scan_stmt_for_calls(s, calls);
                }
                match body {
                    EitherBlock::Inline(stmts) => {
                        for s in stmts {
                            self.scan_stmt_for_calls(s, calls);
                        }
                    }
                    EitherBlock::External(e) => self.scan_expr_for_calls(e, calls),
                }
            }
            Stmt::ReassignStmt { target, value, .. } => {
                self.scan_expr_for_calls(target, calls);
                self.scan_expr_for_calls(value, calls);
            }
            Stmt::ThrowStmt(e) => self.scan_expr_for_calls(e, calls),
            Stmt::TryCatchStmt { try_block, catches } => {
                for s in try_block {
                    self.scan_stmt_for_calls(s, calls);
                }
                for c in catches {
                    for s in &c.body {
                        self.scan_stmt_for_calls(s, calls);
                    }
                }
            }
            _ => {}
        }
    }

    /// Scans an expression for function calls.
    fn scan_expr_for_calls(&self, expr: &Expr, calls: &mut Vec<String>) {
        match expr {
            Expr::Call { callee, args, .. } => {
                // Resolve the callee to a C name.
                match callee.as_ref() {
                    Expr::Identifier(name) => {
                        if let Some(sig) = self.resolve_fn_sig(name, args.len()) {
                            calls.push(sig.c_name.clone());
                        }
                    }
                    Expr::NamespaceAccess {
                        namespace,
                        property,
                    } => {
                        if let Expr::Identifier(p) = property.as_ref() {
                            // Check if namespace is a type (static method call)
                            // or a namespace (namespace function call).
                            let is_type = self.structs.iter().any(|s| s.name == *namespace)
                                || self
                                    .fns
                                    .iter()
                                    .any(|f| f.impl_target.as_deref() == Some(namespace.as_str()));
                            if is_type {
                                // Static method call: Type::method
                                for f in &self.fns {
                                    if f.impl_target.as_deref() == Some(namespace.as_str())
                                        && f.base_name == *p
                                    {
                                        calls.push(f.c_name.clone());
                                    }
                                }
                            } else {
                                // Namespace function call: ns::fn
                                let ns_prefix = format!("{}__", namespace);
                                for f in &self.fns {
                                    if f.ns == ns_prefix && f.base_name == *p {
                                        calls.push(f.c_name.clone());
                                    }
                                }
                            }
                        }
                    }
                    Expr::PropertyAccess { property, .. } => {
                        // Method call: mark all methods with this name as needed.
                        for f in &self.fns {
                            if f.base_name == *property && f.is_method {
                                calls.push(f.c_name.clone());
                            }
                        }
                    }
                    _ => {}
                }
                for a in args {
                    self.scan_expr_for_calls(a, calls);
                }
            }
            Expr::BinaryOp {
                left,
                operator,
                right,
            } => {
                self.scan_expr_for_calls(left, calls);
                self.scan_expr_for_calls(right, calls);
                // Check for struct operator overloading (handle methods).
                let handle = crate::middle_end::semantic::handle_resolver::op_to_handle(operator);
                if !matches!(
                    handle,
                    crate::frontend::parser::ast::HandleMethods::NotFound
                ) {
                    let handle_name = handle.as_str();
                    // Mark all handle methods with this name as needed.
                    for f in &self.fns {
                        if f.base_name == handle_name && f.is_method {
                            calls.push(f.c_name.clone());
                        }
                    }
                }
            }
            Expr::UnaryOp { operand, .. } => self.scan_expr_for_calls(operand, calls),
            Expr::Cast { expr, .. } => self.scan_expr_for_calls(expr, calls),
            Expr::PropertyAccess { object, .. } => self.scan_expr_for_calls(object, calls),
            Expr::IndexAccess { object, indices } => {
                self.scan_expr_for_calls(object, calls);
                for i in indices {
                    self.scan_expr_for_calls(i, calls);
                }
            }
            Expr::IfExpr {
                condition,
                then_branch,
                else_branch,
            } => {
                self.scan_expr_for_calls(condition, calls);
                self.scan_expr_for_calls(then_branch, calls);
                self.scan_expr_for_calls(else_branch, calls);
            }
            _ => {}
        }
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
                generics,
                is_inline,
                ..
            } => {
                if *is_prototype || !generics.is_empty() {
                    return Ok(());
                }
                let c_name = self.resolve_fn_c_name(name, params, None)?;
                self.emit_fn_definition(&c_name, return_type, params, body, None, *is_inline)?;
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
                target_generics,
                methods,
                handle_block,
                static_block,
                ..
            } => {
                // Skip impl blocks for unsupported types (enums, blueprints
                // with generics), generic impl blocks (not implemented yet,
                // needs monomorphization), and primitive types (C99 uses C
                // operators directly).
                if self.unsupported_types.contains(target)
                    || !target_generics.is_empty()
                    || is_primitive_type_name(target)
                {
                    return Ok(());
                }
                self.emit_methods(target, methods)?;
                self.emit_methods(target, handle_block)?;
                self.emit_methods(target, static_block)
            }
            Decl::StructDecl {
                name, handle_block, ..
            } => {
                // Emit operator-overload (`handle`) method bodies.
                self.emit_methods(name, handle_block)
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
            Decl::Import { .. } | Decl::ExternFnDecl { .. } | Decl::ExternBlockDecl { .. } => {
                Ok(())
            }
            Decl::ClassDecl {
                name,
                public_block,
                private_block,
                handle_block,
                ..
            } => {
                // Lower `class` as `struct`: emit methods from all blocks.
                for b in public_block.iter().chain(private_block.iter()) {
                    self.emit_methods(name, std::slice::from_ref(b))?;
                }
                self.emit_methods(name, handle_block)
            }
            Decl::MachineDecl { .. } => {
                Err("not supported by C99 backend yet: machine".to_string())
            }
            // Compile-time constructs and type declarations have no executable
            // bodies; skip them silently.
            Decl::CompileDecl { .. }
            | Decl::MacroDecl { .. }
            | Decl::BlueprintDecl { .. }
            | Decl::EnumDecl { .. }
            | Decl::DefineDecl { .. } => Ok(()),
            // All other declaration kinds are outside the C99 subset; emit a
            // clean error naming the unsupported feature.
            _ => Err(format!(
                "not supported by C99 backend yet: declaration {:?}",
                decl
            )),
        }
    }

    /// Emits method bodies (`impl` methods and struct `handle` operator
    /// methods) as `Target__method` definitions.
    fn emit_methods(&mut self, target: &str, methods: &[Decl]) -> Result<(), String> {
        let saved = self.impl_target.clone();
        self.impl_target = Some(target.to_string());
        let result = (|| {
            for m in methods {
                if let Decl::FnDecl {
                    name,
                    params,
                    return_type,
                    body,
                    is_prototype,
                    generics,
                    is_inline,
                    ..
                } = m
                {
                    if *is_prototype || !generics.is_empty() {
                        continue;
                    }
                    let c_name = self.resolve_fn_c_name(name, params, Some(target))?;
                    let is_inline = *is_inline;
                    self.emit_fn_definition(
                        &c_name,
                        return_type,
                        params,
                        body,
                        Some(target),
                        is_inline,
                    )?;
                }
            }
            Ok(())
        })();
        self.impl_target = saved;
        result
    }

    /// Emits a full function definition.
    fn emit_fn_definition(
        &mut self,
        c_name: &str,
        return_type: &BaseType,
        params: &[Param],
        body: &[Stmt],
        impl_target: Option<&str>,
        is_inline: bool,
    ) -> Result<(), String> {
        // Skip functions that are not actually called (dead code elimination).
        if !self.needed_fns.contains(c_name) {
            return Ok(());
        }
        let ret =
            types::c_type(return_type).map_err(|e| format!("{} (in function `{}`)", e, c_name))?;
        let mut param_strs: Vec<String> = Vec::new();
        let mut param_names: Vec<String> = Vec::new();
        // Prepend `this` for instance methods.
        if let Some(target) = impl_target
            && self.method_uses_this(body)
        {
            param_strs.push(format!("{}* this", target));
            param_names.push("this".to_string());
        }
        for p in params {
            let ct = types::c_type(&p.type_node)
                .map_err(|e| format!("{} (in function `{}`, param `{}`)", e, c_name, p.name))?;
            let pname = if p.name.is_empty() {
                format!("arg{}", param_strs.len())
            } else {
                p.name.clone()
            };
            param_strs.push(format!("{} {}", ct, pname));
            param_names.push(pname.clone());
            self.var_types.insert(pname, p.type_node.clone());
        }
        let param_str = if param_strs.is_empty() {
            "void".to_string()
        } else {
            param_strs.join(", ")
        };
        let linkage = if is_inline { "static inline " } else { "" };
        self.emit_line(&format!("{}{} {}({}) {{", linkage, ret, c_name, param_str));
        self.indent_level_inc();
        // Register param types for println inference.
        for p in params {
            self.var_types.insert(p.name.clone(), p.type_node.clone());
        }
        let saved_ret = self.current_return_type.replace(return_type.clone());
        let saved_fn = std::mem::replace(&mut self.current_fn_name, c_name.to_string());
        for s in body {
            self.visit_stmt(s)?;
        }
        self.current_fn_name = saved_fn;
        self.current_return_type = saved_ret;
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
                f.base_name == name && f.ns == ns && f.impl_target.as_deref() == impl_target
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

    /// Returns an error message with the current function context.
    pub fn unsupported_with_context(&self, feature: &str) -> String {
        if self.current_fn_name.is_empty() {
            format!("not supported by C99 backend yet: {}", feature)
        } else {
            format!(
                "not supported by C99 backend yet: {} (in function `{}`)",
                feature, self.current_fn_name
            )
        }
    }
}

/// Returns true if any statement in the slice uses `this`.
fn stmt_uses_this(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::ExpressionStmt(e) | Stmt::CallStmt(e) | Stmt::ReturnStmt(Some(e)) => {
            expr_uses_this(e)
        }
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
        Stmt::WhileStmt {
            condition, body, ..
        } => expr_uses_this(condition) || either_block_uses_this(body),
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
        Stmt::ReassignStmt { target, value, .. } => expr_uses_this(target) || expr_uses_this(value),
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

/// Returns true when `name` collides with a C keyword or standard type name,
/// making it invalid as a user-defined struct tag.
fn is_c_keyword(name: &str) -> bool {
    matches!(
        name,
        "auto"
            | "break"
            | "case"
            | "char"
            | "const"
            | "continue"
            | "default"
            | "do"
            | "double"
            | "else"
            | "enum"
            | "extern"
            | "float"
            | "for"
            | "goto"
            | "if"
            | "inline"
            | "int"
            | "long"
            | "register"
            | "restrict"
            | "return"
            | "short"
            | "signed"
            | "sizeof"
            | "static"
            | "struct"
            | "switch"
            | "typedef"
            | "union"
            | "unsigned"
            | "void"
            | "volatile"
            | "while"
            | "bool"
            | "true"
            | "false"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "size_t"
            | "intptr_t"
            | "uintptr_t"
    )
}

impl Default for C99Generator {
    fn default() -> Self {
        Self::new()
    }
}
