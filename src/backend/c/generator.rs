//! C99 backend: clean-room MVP code generator adapted from the C++ backend layout.

use std::collections::{BTreeSet, HashMap};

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
    /// Default expressions aligned with `params`; implicit `this` has no default.
    pub default_values: Vec<Option<Expr>>,
    /// True when this is an `impl` method lowered to `Target__method`.
    pub is_method: bool,
    /// The struct/blueprint this method belongs to, if any.
    pub impl_target: Option<String>,
    pub is_inline: bool,
    /// Safe module name this function was collected from ("" for main file).
    pub module: String,
    /// Declared visibility (`public` free functions are exported via headers).
    pub is_public: bool,
}

/// Modular C99 output: the main translation unit plus `lib/` files
/// (`<mod>.h`, `<mod>.c` per used module). No shared runtime header is
/// emitted; each TU carries only the standard C99 includes it needs.
#[derive(Debug, Clone)]
pub struct C99Output {
    pub main_c: String,
    pub lib_files: Vec<(String, String)>,
}

/// Maps a module name (`std/fmt`) to a file/symbol-safe name (`std_fmt`).
pub fn safe_module_name(name: &str) -> String {
    name.replace('/', "_")
}

/// A collected struct definition for `typedef struct` emission.
#[derive(Debug, Clone)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<(String, BaseType)>,
    pub repr_c: bool,
    pub is_packed: bool,
    /// Safe module name this struct was collected from ("" for main file).
    pub module: String,
}

#[derive(Debug, Clone)]
pub struct EnumDef {
    pub name: String,
    pub variants: Vec<EnumVariantDef>,
    pub module: String,
}

#[derive(Debug, Clone)]
pub struct EnumVariantDef {
    pub name: String,
    pub tag: i128,
    pub payload: EnumVariantPayload,
}

/// C99 code generator.
pub struct C99Generator {
    pub output: String,
    pub indent: usize,
    /// All collected function signatures (for prototypes + call resolution).
    pub fns: Vec<FnSig>,
    /// Struct typedefs to emit before functions.
    pub structs: Vec<StructDef>,
    /// Flat tagged enum definitions emitted as C structs.
    pub enums: Vec<EnumDef>,
    /// Extern prototypes to emit verbatim, tagged by owning module.
    pub extern_protos: Vec<(String, String)>,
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
    /// Safe name of the module currently being collected/emitted ("" = main).
    pub current_module: String,
    /// When true, only `#[inline]` function definitions are emitted
    /// (used while generating module headers).
    pub header_inline_only: bool,
    pub fn_label_states: Option<HashMap<String, usize>>,
    pub fn_label_next: Option<usize>,
    pub fn_label_leave_body: Option<Vec<Stmt>>,
    pub runtime_helpers: BTreeSet<crate::backend::c::runtime::C99RuntimeHelper>,
}

fn collect_body_type_names(stmts: &[Stmt], out: &mut std::collections::HashSet<String>) {
    fn collect_ty(ty: &BaseType, out: &mut std::collections::HashSet<String>) {
        match ty {
            BaseType::Struct { name, .. } | BaseType::Blueprint { name, .. } => {
                out.insert(name.clone());
            }
            BaseType::Tuple(fields) => {
                if let Some(tuple_name) = ty.tuple_struct_name() {
                    out.insert(tuple_name);
                }
                for (_, elem) in fields {
                    collect_ty(elem, out);
                }
            }
            BaseType::RawPointer(t) | BaseType::Address(t) | BaseType::Type(t) => {
                collect_ty(t, out)
            }
            BaseType::Array { base_type, .. } => collect_ty(base_type, out),
            BaseType::Generic(ts) => {
                for t in ts {
                    collect_ty(t, out);
                }
            }
            _ => {}
        }
    }
    fn collect_expr(expr: &Expr, out: &mut std::collections::HashSet<String>) {
        match expr {
            Expr::Instantiate { target, args } => {
                if let Expr::Identifier(name) = &**target {
                    out.insert(name.clone());
                }
                collect_expr(target, out);
                for a in args {
                    collect_expr(a, out);
                }
            }
            Expr::New { type_node, target } => {
                collect_ty(type_node, out);
                collect_expr(target, out);
            }
            Expr::Cast { expr, target_type } => {
                collect_ty(target_type, out);
                collect_expr(expr, out);
            }
            Expr::ArrayAllocate {
                type_node,
                size,
                length,
            } => {
                collect_ty(type_node, out);
                collect_expr(size, out);
                if let Some(length) = length {
                    collect_expr(length, out);
                }
            }
            Expr::Call { callee, args, .. } | Expr::MacroCall { callee, args } => {
                collect_expr(callee, out);
                for a in args {
                    collect_expr(a, out);
                }
            }
            Expr::BinaryOp { left, right, .. } => {
                collect_expr(left, out);
                collect_expr(right, out);
            }
            Expr::UnaryOp { operand, .. } => collect_expr(operand, out),
            Expr::Spread(e) | Expr::QuestionMark(e) => collect_expr(e, out),
            Expr::ArrayLiteral(elems) => {
                for e in elems {
                    collect_expr(e, out);
                }
            }
            Expr::ObjectLiteral(stmts) => collect_body_type_names(stmts, out),
            Expr::IndexAccess { object, indices } => {
                collect_expr(object, out);
                for i in indices {
                    collect_expr(i, out);
                }
            }
            Expr::PropertyAccess { object, .. } => collect_expr(object, out),
            Expr::HandleCall { object, args, .. } => {
                collect_expr(object, out);
                for a in args {
                    collect_expr(a, out);
                }
            }
            Expr::NamespaceAccess { property, .. } => collect_expr(property, out),
            Expr::PrefixUpdate { right, .. } => collect_expr(right, out),
            Expr::PostfixUpdate { left, .. } => collect_expr(left, out),
            Expr::Lambda { body, .. } => collect_body_type_names(body, out),
            Expr::IfExpr {
                condition,
                then_branch,
                else_branch,
            } => {
                collect_expr(condition, out);
                collect_expr(then_branch, out);
                collect_expr(else_branch, out);
            }
            Expr::BlockExpr {
                statements,
                final_expr,
            } => {
                collect_body_type_names(statements, out);
                if let Some(fe) = final_expr {
                    collect_expr(fe, out);
                }
            }
            Expr::InPlaceBlock { body } => collect_body_type_names(body, out),
            Expr::ForeignBlock { chunks, .. } => {
                for chunk in chunks {
                    match chunk {
                        ForeignChunk::Interpolation(e) => collect_expr(e, out),
                        ForeignChunk::Statements(stmts) => collect_body_type_names(stmts, out),
                        ForeignChunk::Static(_) => {}
                    }
                }
            }
            _ => {}
        }
    }
    fn collect_either(block: &EitherBlock, out: &mut std::collections::HashSet<String>) {
        match block {
            EitherBlock::Inline(stmts) => collect_body_type_names(stmts, out),
            EitherBlock::External(e) => collect_expr(e, out),
        }
    }
    for stmt in stmts {
        match stmt {
            Stmt::Declaration(decl) => match decl {
                Decl::VarDecl {
                    type_node, value, ..
                } => {
                    collect_ty(type_node, out);
                    collect_expr(value, out);
                }
                Decl::ArrayDecl {
                    type_node,
                    length,
                    value,
                    ..
                } => {
                    collect_ty(type_node, out);
                    collect_expr(length, out);
                    collect_expr(value, out);
                }
                Decl::DestructureDecl {
                    type_node,
                    assignments,
                    ..
                } => {
                    collect_ty(type_node, out);
                    for (_, _, e) in assignments {
                        collect_expr(e, out);
                    }
                }
                Decl::ObjectDestructureDecl { rhs, .. } => collect_expr(rhs, out),
                Decl::BlockDecl { statements, .. } => collect_body_type_names(statements, out),
                _ => {}
            },
            Stmt::Splice(s) | Stmt::Block(s) | Stmt::ThisBlock(s) => {
                collect_body_type_names(s, out)
            }
            Stmt::CompileValidation { body, args } => {
                collect_body_type_names(body, out);
                for a in args {
                    collect_expr(a, out);
                }
            }
            Stmt::CaseStmt { option, set, body } => {
                collect_expr(option, out);
                collect_expr(set, out);
                collect_body_type_names(body, out);
            }
            Stmt::SwitchStmt {
                condition, cases, ..
            } => {
                collect_expr(condition, out);
                collect_body_type_names(cases, out);
            }
            Stmt::ReturnStmt(e) | Stmt::YieldStmt(e) => {
                if let Some(e) = e {
                    collect_expr(e, out);
                }
            }
            Stmt::ForIn {
                item_decl,
                iterable,
                body,
            } => {
                collect_body_type_names(std::slice::from_ref(item_decl.as_ref()), out);
                collect_expr(iterable, out);
                collect_body_type_names(body, out);
            }
            Stmt::CallStmt(e) | Stmt::ExpressionStmt(e) | Stmt::ThrowStmt(e) => {
                collect_expr(e, out)
            }
            Stmt::TryCatchStmt { try_block, catches } => {
                collect_body_type_names(try_block, out);
                for c in catches {
                    if let Some(pt) = &c.param_type {
                        collect_ty(pt, out);
                    }
                    collect_body_type_names(&c.body, out);
                }
            }
            Stmt::ReassignStmt { target, value, .. } => {
                collect_expr(target, out);
                collect_expr(value, out);
            }
            Stmt::AddPropertyStmt { value, .. } => collect_expr(value, out),
            Stmt::GotoStmt(e) => collect_expr(e, out),
            Stmt::IfStmt {
                condition,
                then_block,
                else_block,
            } => {
                collect_expr(condition, out);
                collect_body_type_names(then_block, out);
                if let Some(eb) = else_block {
                    collect_body_type_names(eb, out);
                }
            }
            Stmt::LoopStmt { count, body } => {
                if let Some(c) = count {
                    collect_expr(c, out);
                }
                collect_either(body, out);
            }
            Stmt::WhileStmt { condition, body } => {
                collect_expr(condition, out);
                collect_either(body, out);
            }
            Stmt::DoWhileStmt { body, condition } => {
                collect_either(body, out);
                collect_expr(condition, out);
            }
            Stmt::ForStmt {
                init,
                condition,
                increment,
                body,
            } => {
                if let Some(i) = init {
                    collect_body_type_names(std::slice::from_ref(i.as_ref()), out);
                }
                if let Some(c) = condition {
                    collect_expr(c, out);
                }
                if let Some(i) = increment {
                    collect_body_type_names(std::slice::from_ref(i.as_ref()), out);
                }
                collect_either(body, out);
            }
            Stmt::ForInStmt {
                item,
                iterable,
                body,
            } => {
                collect_body_type_names(std::slice::from_ref(item.as_ref()), out);
                collect_expr(iterable, out);
                collect_either(body, out);
            }
            Stmt::DelStmt { target, .. } => collect_expr(target, out),
            Stmt::BreakStmt | Stmt::ContinueStmt | Stmt::LeaveStmt | Stmt::UsingStmt(_) => {}
        }
    }
}

impl C99Generator {
    pub fn new() -> Self {
        C99Generator {
            output: String::new(),
            indent: 0,
            fns: Vec::new(),
            structs: Vec::new(),
            enums: Vec::new(),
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
            current_module: String::new(),
            header_inline_only: false,
            fn_label_states: None,
            fn_label_next: None,
            fn_label_leave_body: None,
            runtime_helpers: BTreeSet::new(),
        }
    }

    /// Generates a modular C99 output: `main.c` plus `lib/<mod>.h` / `lib/<mod>.c`
    /// pairs for modules that actually contribute reachable declarations.
    pub fn generate_modules(
        &mut self,
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
    ) -> Result<C99Output, String> {
        // Phase A: collect structs, function signatures, extern prototypes,
        // tagging each with its owning module and mangling free functions
        // with the module prefix (`<mod>__<fn>`).
        for module in modules {
            let safe = safe_module_name(&module.name);
            let saved_ns = self.ns_prefix.clone();
            let saved_mod = self.current_module.clone();
            self.ns_prefix = format!("{}__", safe);
            self.current_module = safe;
            let result = self.collect_decls(&module.ast);
            self.ns_prefix = saved_ns;
            self.current_module = saved_mod;
            result?;
        }
        self.collect_decls(main_ast)?;

        // Phase A2: reachability (single DCE pass over the C call graph).
        self.compute_needed_fns(modules, main_ast);
        let needed_structs = self.compute_needed_structs(modules, main_ast);

        // Modules with zero reachable declarations emit no files at all.
        let mut used_modules: Vec<String> = Vec::new();
        for f in &self.fns {
            if self.needed_fns.contains(&f.c_name)
                && !f.module.is_empty()
                && !used_modules.contains(&f.module)
            {
                used_modules.push(f.module.clone());
            }
        }
        for s in &self.structs {
            if needed_structs.contains(&s.name)
                && !s.module.is_empty()
                && !used_modules.contains(&s.module)
            {
                used_modules.push(s.module.clone());
            }
        }
        used_modules.sort();

        let mut lib_files: Vec<(String, String)> = Vec::new();

        for module in modules {
            let safe = safe_module_name(&module.name);
            if !used_modules.contains(&safe) {
                continue;
            }
            // Header: guard, runtime + dependency includes, extern protos,
            // reachable structs, public prototypes, inline definitions.
            self.output = String::new();
            let guard = format!("FAST_MOD_{}_H", safe.to_uppercase());
            self.emit_line(&format!("#ifndef {}", guard));
            self.emit_line(&format!("#define {}", guard));
            self.output
                .push_str(crate::backend::c::runtime::c99_header_includes());
            for dep in &used_modules {
                if dep != &safe {
                    self.emit_line(&format!("#include \"{}.h\"", dep));
                }
            }
            self.emit_line("");
            self.emit_extern_protos_for(&safe);
            self.emit_enums_for(&safe)?;
            self.emit_structs_for(&safe, &needed_structs);
            self.emit_fn_prototypes_for(&safe, true);
            self.header_inline_only = true;
            self.current_module = safe.clone();
            let saved_ns = self.ns_prefix.clone();
            self.ns_prefix = format!("{}__", safe);
            let inline_result = self.emit_bodies_for(&module.ast);
            self.ns_prefix = saved_ns;
            self.current_module = String::new();
            self.header_inline_only = false;
            inline_result?;
            self.emit_line(&format!("#endif /* {} */", guard));
            let header = std::mem::take(&mut self.output);
            lib_files.push((format!("{}.h", safe), header));

            // Source: own header, standard includes (+ exception runtime
            // only when this TU uses try/catch/throw), static prototypes
            // for private helpers, then definitions (inline bodies live
            // in the header).
            self.emit_line(&format!("#include \"{}.h\"", safe));
            let uses_exc = {
                let saved_ns = self.ns_prefix.clone();
                self.ns_prefix = format!("{}__", safe);
                let used = self.module_uses_exceptions(&module.ast);
                self.ns_prefix = saved_ns;
                used
            };
            self.output
                .push_str(&crate::backend::c::runtime::c99_source_includes(uses_exc));
            if uses_exc {
                self.runtime_helpers
                    .insert(crate::backend::c::runtime::C99RuntimeHelper::Exception);
            }
            self.emit_static_prototypes_for(&safe);
            self.current_module = safe.clone();
            let saved_ns = self.ns_prefix.clone();
            self.ns_prefix = format!("{}__", safe);
            let body_result = self.emit_bodies_for(&module.ast);
            self.ns_prefix = saved_ns;
            self.current_module = String::new();
            body_result?;
            let source = std::mem::take(&mut self.output);
            lib_files.push((format!("{}.c", safe), source));
        }

        // Main translation unit: standard includes (+ exception runtime
        // only when main uses try/catch/throw), used module headers,
        // then main-file declarations.
        self.output
            .push_str(crate::backend::c::runtime::c99_header_includes());
        let main_uses_exc = self.module_uses_exceptions(main_ast);
        self.output
            .push_str(&crate::backend::c::runtime::c99_source_includes(
                main_uses_exc,
            ));
        if main_uses_exc {
            self.runtime_helpers
                .insert(crate::backend::c::runtime::C99RuntimeHelper::Exception);
        }
        for dep in &used_modules {
            self.emit_line(&format!("#include \"{}.h\"", dep));
        }
        self.emit_line("");
        self.emit_extern_protos_for("");
        self.emit_enums_for("")?;
        self.emit_structs_for("", &needed_structs);
        self.emit_fn_prototypes_for("", false);
        self.emit_bodies_for(main_ast)?;
        let mut main_c = std::mem::take(&mut self.output);
        let runtime_header = crate::backend::c::runtime::emit_runtime_header(&self.runtime_helpers);
        if !runtime_header.is_empty() {
            for (_, source) in lib_files
                .iter_mut()
                .filter(|(name, _)| name.ends_with(".c"))
            {
                source.insert_str(0, "#include \"lib/runtime.h\"\n");
            }
            main_c.insert_str(0, "#include \"lib/runtime.h\"\n");
            lib_files.push(("runtime.h".to_string(), runtime_header));
        }
        Ok(C99Output { main_c, lib_files })
    }

    fn emit_enums_for(&mut self, module: &str) -> Result<(), String> {
        let enums = self.enums.clone();
        for def in enums.iter().filter(|def| def.module == module) {
            self.emit_line(&format!("typedef struct {} {{", def.name));
            self.indent_level_inc();
            self.emit_line("int32_t tag;");
            for variant in &def.variants {
                match &variant.payload {
                    EnumVariantPayload::None => {}
                    EnumVariantPayload::Tuple(tuple_types) => {
                        for (index, ty) in tuple_types.iter().enumerate() {
                            let c_ty = types::c_type(ty)?;
                            self.emit_line(&format!("{} {}_{};", c_ty, variant.name, index));
                        }
                    }
                    EnumVariantPayload::Struct(fields) => {
                        for field in fields {
                            let c_ty = types::c_type(&field.type_node)?;
                            self.emit_line(&format!("{} {}_{};", c_ty, variant.name, field.name));
                        }
                    }
                }
            }
            self.indent_level_dec();
            self.emit_line(&format!("}} {};", def.name));
            for variant in &def.variants {
                self.emit_line(&format!(
                    "#define {}_{} {}",
                    def.name, variant.name, variant.tag
                ));
            }
            self.emit_line("");
        }
        Ok(())
    }

    fn emit_structs_for(
        &mut self,
        module: &str,
        needed_structs: &std::collections::HashSet<String>,
    ) {
        let structs = self.structs.clone();
        let struct_names: std::collections::HashSet<String> =
            structs.iter().map(|s| s.name.clone()).collect();
        for s in structs
            .iter()
            .filter(|s| s.module == module && needed_structs.contains(&s.name))
        {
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
            .filter(|f| f.module == module)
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

    fn emit_extern_protos_for(&mut self, module: &str) {
        let protos: Vec<String> = self
            .extern_protos
            .iter()
            .filter(|(m, _)| m == module)
            .map(|(_, p)| p.clone())
            .collect();
        for p in &protos {
            self.emit_line(p);
        }
        if !protos.is_empty() {
            self.emit_line("");
        }
    }

    fn sig_param_str(f: &FnSig) -> String {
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
        if params.is_empty() {
            "void".to_string()
        } else {
            params.join(", ")
        }
    }

    fn emit_fn_prototypes_for(&mut self, module: &str, public_only: bool) {
        let fns = self.fns.clone();
        let mut emitted = false;
        for f in &fns {
            if f.module != module || f.is_inline || !self.needed_fns.contains(&f.c_name) {
                continue;
            }
            if public_only && !f.is_public && !f.is_method {
                continue;
            }
            let ret = types::c_type(&f.ret).unwrap_or_else(|_| "int".to_string());
            let param_str = Self::sig_param_str(f);
            let linkage = if !public_only && !f.is_public && !f.is_method && f.c_name != "main" {
                "static "
            } else {
                ""
            };
            self.emit_line(&format!("{}{} {}({});", linkage, ret, f.c_name, param_str));
            emitted = true;
        }
        if emitted {
            self.emit_line("");
        }
    }

    fn emit_static_prototypes_for(&mut self, module: &str) {
        let fns = self.fns.clone();
        let mut emitted = false;
        for f in &fns {
            if f.module != module
                || f.is_inline
                || f.is_public
                || f.is_method
                || !self.needed_fns.contains(&f.c_name)
            {
                continue;
            }
            let ret = types::c_type(&f.ret).unwrap_or_else(|_| "int".to_string());
            let param_str = Self::sig_param_str(f);
            self.emit_line(&format!("static {} {}({});", ret, f.c_name, param_str));
            emitted = true;
        }
        if emitted {
            self.emit_line("");
        }
    }

    /// Whether any needed function body in `ast` uses try/catch or throw
    /// (drives per-TU `<setjmp.h>` + exception-runtime emission).
    fn module_uses_exceptions(&self, ast: &[Stmt]) -> bool {
        fn walk_stmts(stmts: &[Stmt]) -> bool {
            stmts.iter().any(|stmt| match stmt {
                Stmt::TryCatchStmt { .. } | Stmt::ThrowStmt(_) => true,
                Stmt::Splice(s) | Stmt::Block(s) | Stmt::ThisBlock(s) => walk_stmts(s),
                Stmt::Declaration(Decl::FnDecl {
                    body,
                    labels,
                    handle_block,
                    ..
                }) => {
                    walk_stmts(body)
                        || !labels.is_empty()
                        || labels.iter().any(|label| {
                            matches!(
                                label,
                                Decl::LabelDecl {
                                    max_runs: Some(_),
                                    ..
                                }
                            )
                        })
                        || handle_block.iter().any(
                            |decl| matches!(decl, Decl::FnDecl { name, .. } if name == "error"),
                        )
                }
                Stmt::Declaration(Decl::BlockDecl { statements, .. }) => walk_stmts(statements),
                Stmt::IfStmt {
                    then_block,
                    else_block,
                    ..
                } => walk_stmts(then_block) || else_block.as_deref().is_some_and(walk_stmts),
                Stmt::WhileStmt { body, .. }
                | Stmt::LoopStmt { body, .. }
                | Stmt::DoWhileStmt { body, .. }
                | Stmt::ForStmt { body, .. }
                | Stmt::ForInStmt { body, .. } => match body {
                    EitherBlock::Inline(s) => walk_stmts(s),
                    EitherBlock::External(_) => false,
                },
                Stmt::ForIn { body, .. } => walk_stmts(body),
                Stmt::SwitchStmt { cases, .. } => walk_stmts(cases),
                Stmt::CaseStmt { body, .. } => walk_stmts(body),
                Stmt::CompileValidation { body, .. } => walk_stmts(body),
                Stmt::ExpressionStmt(e) | Stmt::CallStmt(e) | Stmt::ReturnStmt(Some(e)) => {
                    walk_expr(e)
                }
                _ => false,
            })
        }
        fn walk_expr(expr: &Expr) -> bool {
            match expr {
                Expr::BlockExpr {
                    statements,
                    final_expr,
                } => walk_stmts(statements) || final_expr.as_deref().is_some_and(walk_expr),
                Expr::Lambda { body, .. } => walk_stmts(body),
                Expr::ObjectLiteral(stmts) => walk_stmts(stmts),
                Expr::InPlaceBlock { body } => walk_stmts(body),
                _ => false,
            }
        }
        let mut bodies = Vec::new();
        self.collect_fn_bodies(ast, &mut bodies);
        fn declaration_has_labels(decl: &Decl) -> bool {
            match decl {
                Decl::FnDecl {
                    labels,
                    body,
                    handle_block,
                    ..
                } => {
                    !labels.is_empty()
                        || statements_have_labels(body)
                        || handle_block.iter().any(declaration_has_labels)
                }
                Decl::NamespaceDecl { decls, .. } => decls.iter().any(declaration_has_labels),
                Decl::ImplDecl {
                    methods,
                    handle_block,
                    static_block,
                    ..
                } => methods
                    .iter()
                    .chain(handle_block)
                    .chain(static_block)
                    .any(declaration_has_labels),
                Decl::StructDecl { handle_block, .. } => {
                    handle_block.iter().any(declaration_has_labels)
                }
                _ => false,
            }
        }
        fn statements_have_labels(stmts: &[Stmt]) -> bool {
            stmts.iter().any(|stmt| match stmt {
                Stmt::Declaration(decl) => declaration_has_labels(decl),
                Stmt::Splice(inner) | Stmt::Block(inner) | Stmt::ThisBlock(inner) => {
                    statements_have_labels(inner)
                }
                _ => false,
            })
        }
        bodies
            .iter()
            .filter(|(c_name, _)| self.needed_fns.contains(c_name))
            .any(|(_, body)| walk_stmts(body))
            || statements_have_labels(ast)
    }

    /// Structs reachable from needed function signatures, transitively
    /// through field types.
    fn compute_needed_structs(
        &self,
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
    ) -> std::collections::HashSet<String> {
        fn collect_type_names(ty: &BaseType, out: &mut std::collections::HashSet<String>) {
            match ty {
                BaseType::Struct { name, .. } | BaseType::Blueprint { name, .. } => {
                    out.insert(name.clone());
                }
                BaseType::Tuple(fields) => {
                    if let Some(tuple_name) = ty.tuple_struct_name() {
                        out.insert(tuple_name);
                    }
                    for (_, elem) in fields {
                        collect_type_names(elem, out);
                    }
                }
                BaseType::RawPointer(t) | BaseType::Address(t) | BaseType::Type(t) => {
                    collect_type_names(t, out)
                }
                BaseType::Array { base_type, .. } => collect_type_names(base_type, out),
                BaseType::Generic(ts) => {
                    for t in ts {
                        collect_type_names(t, out);
                    }
                }
                BaseType::Fn {
                    params,
                    return_type,
                    ..
                }
                | BaseType::Method {
                    params,
                    return_type,
                    ..
                } => {
                    for p in params {
                        collect_type_names(p, out);
                    }
                    collect_type_names(return_type, out);
                }
                _ => {}
            }
        }
        let mut needed: std::collections::HashSet<String> = std::collections::HashSet::new();
        for f in &self.fns {
            if self.needed_fns.contains(&f.c_name) {
                collect_type_names(&f.ret, &mut needed);
                for (_, t) in &f.params {
                    collect_type_names(t, &mut needed);
                }
            }
        }
        // Seed from needed function bodies too: structs referenced only in
        // bodies (catch params, `new`, instantiations, typed locals) must
        // still be emitted.
        {
            let mut bodies: Vec<(String, Vec<Stmt>)> = Vec::new();
            for module in modules {
                let mut module_bodies = Vec::new();
                self.collect_fn_bodies(&module.ast, &mut module_bodies);
                bodies.extend(module_bodies);
            }
            self.collect_fn_bodies(main_ast, &mut bodies);
            for (c_name, body) in &bodies {
                if self.needed_fns.contains(c_name) {
                    collect_body_type_names(body, &mut needed);
                }
            }
        }
        loop {
            let mut added = false;
            for s in &self.structs {
                if needed.contains(&s.name) {
                    for (_, ft) in &s.fields {
                        let mut names = std::collections::HashSet::new();
                        collect_type_names(ft, &mut names);
                        for n in names {
                            if needed.insert(n) {
                                added = true;
                            }
                        }
                    }
                }
            }
            if !added {
                break;
            }
        }
        needed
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
        // Collect and scan per module with its prefix active so unqualified
        // calls resolve to the owning module's functions (same-named private
        // helpers in different modules must not be conflated).
        for module in modules {
            let saved_ns = self.ns_prefix.clone();
            self.ns_prefix = format!("{}__", safe_module_name(&module.name));
            let mut bodies = Vec::new();
            self.collect_fn_bodies(&module.ast, &mut bodies);
            for (c_name, body) in &bodies {
                let mut calls = Vec::new();
                self.scan_body_for_calls(body, &mut calls);
                call_graph.insert(c_name.clone(), calls);
            }
            self.ns_prefix = saved_ns;
        }
        {
            let mut bodies = Vec::new();
            self.collect_fn_bodies(main_ast, &mut bodies);
            for (c_name, body) in &bodies {
                let mut calls = Vec::new();
                self.scan_body_for_calls(body, &mut calls);
                call_graph.insert(c_name.clone(), calls);
            }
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
        let reachable_method_targets = self
            .fns
            .iter()
            .filter(|function| self.needed_fns.contains(&function.c_name))
            .filter_map(|function| function.impl_target.clone())
            .collect::<std::collections::HashSet<_>>();
        for function in &self.fns {
            if function.base_name.starts_with("fastlang_base_")
                && function
                    .impl_target
                    .as_ref()
                    .is_some_and(|target| reachable_method_targets.contains(target))
            {
                queue.push(function.c_name.clone());
            }
        }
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
            Stmt::Declaration(Decl::DestructureDecl { assignments, .. }) => {
                for (_, _, value) in assignments {
                    self.scan_expr_for_calls(value, calls);
                }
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
                        } else if let Some(sig) = self.resolve_constructor_sig(name, args.len()) {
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
                                // Namespace function call: ns::fn — resolve by
                                // property name (file modules mangle with their
                                // full safe name, not the written namespace).
                                if let Some(sig) = self.resolve_fn_sig(p, args.len()) {
                                    calls.push(sig.c_name.clone());
                                }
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
            Expr::Instantiate { target, args } => {
                let type_name = crate::backend::c::expr::expr_name(target);
                let type_name = type_name.strip_prefix("struct::").unwrap_or(&type_name);
                if let Some(signature) = self.resolve_constructor_sig(type_name, args.len()) {
                    calls.push(signature.c_name.clone());
                }
                for arg in args {
                    self.scan_expr_for_calls(arg, calls);
                }
            }
            Expr::New { target, .. } => self.scan_expr_for_calls(target, calls),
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
                labels,
                handle_block,
                is_prototype,
                generics,
                is_inline,
                visibility,
                ..
            } => {
                if *is_prototype || !generics.is_empty() {
                    return Ok(());
                }
                let c_name = self.resolve_fn_c_name(name, params, None)?;
                self.emit_fn_definition(
                    &c_name,
                    return_type,
                    params,
                    body,
                    labels,
                    handle_block,
                    None,
                    *is_inline,
                    false,
                    *visibility != Visibility::Public && name != "main",
                )?;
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
                        &[],
                        &[],
                        Some(target),
                        is_inline,
                        m.is_instance_method(),
                        false,
                    )?;
                }
            }
            Ok(())
        })();
        self.impl_target = saved;
        result
    }

    fn emit_fn_state_machine(
        &mut self,
        labels: &[Decl],
        handles: &[Decl],
        return_type: &BaseType,
    ) -> Result<(), String> {
        let ret = types::c_type(return_type)?;
        let states: HashMap<String, usize> = labels
            .iter()
            .enumerate()
            .filter_map(|(index, decl)| match decl {
                Decl::LabelDecl { name, .. } => {
                    Some((name.trim_start_matches('@').to_string(), index + 1))
                }
                _ => None,
            })
            .collect();
        let leave_body = handles.iter().find_map(|decl| match decl {
            Decl::FnDecl { name, body, .. } if name == "leave" => Some(body.clone()),
            _ => None,
        });
        let error_handler = handles.iter().find_map(|decl| match decl {
            Decl::FnDecl {
                name, params, body, ..
            } if name == "error" => Some((params.first().cloned(), body.clone())),
            _ => None,
        });
        self.fn_label_leave_body = leave_body.clone();
        for decl in labels {
            if let Decl::LabelDecl {
                name,
                max_runs: Some(_),
                ..
            } = decl
            {
                self.emit_line(&format!(
                    "volatile size_t __run_count_{} = 0;",
                    name.trim_start_matches('@')
                ));
            }
        }
        self.emit_line("size_t __target_state = 1;");
        self.emit_line("for (;;) {");
        self.indent_level_inc();
        self.emit_line("int __label_exc_idx = __fast_exc_push();");
        self.emit_line("if (__label_exc_idx < 0) {");
        self.indent_level_inc();
        self.emit_line("__fast_exc_uncaught(\"labelLimitError\", NULL);");
        if ret == "void" {
            self.emit_line("return;");
        } else {
            self.emit_line(&format!("return ({}){{0}};", ret));
        }
        self.indent_level_dec();
        self.emit_line("}");
        self.emit_line("if (setjmp(__fast_exc_bufs[__label_exc_idx]) == 0) {");
        self.indent_level_inc();
        self.try_depth += 1;
        self.emit_line("switch (__target_state) {");
        self.indent_level_inc();
        for (index, decl) in labels.iter().enumerate() {
            let Decl::LabelDecl {
                name,
                max_runs,
                body,
            } = decl
            else {
                continue;
            };
            let clean = name.trim_start_matches('@');
            self.emit_line(&format!("case {}: {{", index + 1));
            self.indent_level_inc();
            self.fn_label_states = Some(states.clone());
            self.fn_label_next = Some(if index + 1 < labels.len() {
                index + 2
            } else {
                0
            });
            if let Some(limit) = max_runs {
                let value = self.visit_expr(limit)?;
                self.emit_line(&format!("if (++__run_count_{} > {}) {{", clean, value));
                self.indent_level_inc();
                let escaped = clean.replace('\\', "\\\\").replace('"', "\\\"");
                self.emit_line(&format!(
                    "__fast_label_limit_errors[__label_exc_idx].labelname = \"{}\";",
                    escaped
                ));
                self.emit_line(&format!(
                    "__fast_label_limit_errors[__label_exc_idx].limit = (int32_t)({});",
                    value
                ));
                self.emit_line(&format!(
                    "__fast_label_limit_errors[__label_exc_idx].count = (int32_t)__run_count_{};",
                    clean
                ));
                self.emit_line("__fast_exc_vals[__label_exc_idx] = (void*)&__fast_label_limit_errors[__label_exc_idx];");
                self.emit_line("__fast_exc_types[__label_exc_idx] = \"labelLimitError\";");
                self.emit_line("longjmp(__fast_exc_bufs[__label_exc_idx], 1);");
                self.indent_level_dec();
                self.emit_line("}");
            }
            for statement in body {
                self.visit_stmt(statement)?;
            }
            if let Some(leave_body) = &leave_body {
                for statement in leave_body {
                    self.visit_stmt(statement)?;
                }
            }
            self.emit_try_pops();
            if ret == "void" {
                self.emit_line("return;");
            } else {
                self.emit_line(&format!("return ({}){{0}};", ret));
            }
            self.indent_level_dec();
            self.emit_line("}");
        }
        self.emit_line("default: break;");
        self.indent_level_dec();
        self.emit_line("}");
        self.try_depth -= 1;
        self.emit_line("__fast_exc_pop();");
        if ret == "void" {
            self.emit_line("return;");
        } else {
            self.emit_line(&format!("return ({}){{0}};", ret));
        }
        self.indent_level_dec();
        self.emit_line("} else {");
        self.indent_level_inc();
        self.emit_line("__fast_exc_pop();");
        if let Some((param, handler_body)) = error_handler {
            if let Some(param) = param {
                self.emit_line(&format!(
                    "__fast_label_limit_error {} = __fast_label_limit_errors[__label_exc_idx];",
                    param.name
                ));
                let fields = HashMap::from([
                    (
                        "labelname".to_string(),
                        BaseType::Array {
                            base_type: Box::new(BaseType::Char),
                            size: Box::new(None),
                        },
                    ),
                    ("limit".to_string(), BaseType::Int(Size::S32)),
                    ("count".to_string(), BaseType::Int(Size::S32)),
                ]);
                self.var_types.insert(
                    param.name,
                    BaseType::Struct {
                        name: "labelLimitError".to_string(),
                        fields: Box::new(fields),
                        methods: Box::default(),
                        generics: Vec::new(),
                    },
                );
            }
            self.fn_label_states = Some(states);
            self.fn_label_next = None;
            for statement in &handler_body {
                self.visit_stmt(statement)?;
            }
            if ret == "void" {
                self.emit_line("return;");
            } else {
                self.emit_line(&format!("return ({}){{0}};", ret));
            }
        } else {
            self.emit_line("__fast_exc_uncaught(__fast_exc_types[__label_exc_idx], __fast_exc_vals[__label_exc_idx]);");
            if ret == "void" {
                self.emit_line("return;");
            } else {
                self.emit_line(&format!("return ({}){{0}};", ret));
            }
        }
        self.indent_level_dec();
        self.emit_line("}");
        self.indent_level_dec();
        self.emit_line("}");
        self.fn_label_states = None;
        self.fn_label_next = None;
        self.fn_label_leave_body = None;
        Ok(())
    }

    /// Emits a full function definition.
    #[allow(clippy::too_many_arguments)]
    fn emit_fn_definition(
        &mut self,
        c_name: &str,
        return_type: &BaseType,
        params: &[Param],
        body: &[Stmt],
        labels: &[Decl],
        handle_block: &[Decl],
        impl_target: Option<&str>,
        is_inline: bool,
        is_instance: bool,
        is_static: bool,
    ) -> Result<(), String> {
        // Skip functions that are not actually called (dead code elimination).
        if !self.needed_fns.contains(c_name) {
            return Ok(());
        }
        // Inline bodies live in module headers; other bodies live in .c files.
        if self.header_inline_only {
            if !is_inline {
                return Ok(());
            }
        } else if !self.current_module.is_empty() && is_inline {
            return Ok(());
        }
        let ret =
            types::c_type(return_type).map_err(|e| format!("{} (in function `{}`)", e, c_name))?;
        let mut param_strs: Vec<String> = Vec::new();
        let mut param_names: Vec<String> = Vec::new();
        // Prepend `this` for instance methods.
        if let Some(target) = impl_target
            && is_instance
        {
            param_strs.push(format!("{}* this", target));
            param_names.push("this".to_string());
        }
        for p in params {
            let param_type = self.inferred_parameter_type(p);
            let ct = types::c_type(&param_type)
                .map_err(|e| format!("{} (in function `{}`, param `{}`)", e, c_name, p.name))?;
            let pname = if p.name.is_empty() {
                format!("arg{}", param_strs.len())
            } else {
                p.name.clone()
            };
            param_strs.push(format!("{} {}", ct, pname));
            param_names.push(pname.clone());
            self.var_types.insert(pname, param_type);
        }
        let param_str = if param_strs.is_empty() {
            "void".to_string()
        } else {
            param_strs.join(", ")
        };
        let linkage = if is_inline {
            "static inline "
        } else if is_static {
            "static "
        } else {
            ""
        };
        self.emit_line(&format!("{}{} {}({}) {{", linkage, ret, c_name, param_str));
        self.indent_level_inc();
        if impl_target.is_some() && is_instance && !self.method_uses_this(body) {
            self.emit_line("(void)this;");
        }
        // Register param types for println inference.
        for p in params {
            let param_type = self.inferred_parameter_type(p);
            self.var_types.insert(p.name.clone(), param_type);
        }
        let saved_ret = self.current_return_type.replace(return_type.clone());
        let saved_fn = std::mem::replace(&mut self.current_fn_name, c_name.to_string());
        if labels.is_empty() {
            for s in body {
                self.visit_stmt(s)?;
            }
        } else {
            self.emit_fn_state_machine(labels, handle_block, return_type)?;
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
        Expr::MacroCall { callee, args } => {
            expr_uses_this(callee) || args.iter().any(expr_uses_this)
        }
        Expr::Instantiate { target, args } => {
            expr_uses_this(target) || args.iter().any(expr_uses_this)
        }
        Expr::ObjectLiteral(stmts) => stmts.iter().any(stmt_uses_this),
        Expr::Spread(inner) => expr_uses_this(inner),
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
