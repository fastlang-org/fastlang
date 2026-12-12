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
    /// Parameter index for a trailing homogeneous variadic array.
    pub variadic_index: Option<usize>,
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
    pub source_name: String,
    pub generic_args: Vec<BaseType>,
    pub variants: Vec<EnumVariantDef>,
    pub module: String,
}

#[derive(Debug, Clone)]
pub struct GenericEnumDef {
    pub name: String,
    pub generic_params: Vec<String>,
    pub generic_defaults: HashMap<String, BaseType>,
    pub variants: Vec<EnumVariantDef>,
    pub module: String,
}

#[derive(Debug, Clone)]
pub struct GenericVariadicTemplate {
    pub c_name: String,
    pub base_name: String,
    pub ns: String,
    pub module: String,
    pub return_type: BaseType,
    pub params: Vec<Param>,
    pub body: Vec<Stmt>,
    pub labels: Vec<Decl>,
    pub handle_block: Vec<Decl>,
    pub is_inline: bool,
    pub is_public: bool,
}

#[derive(Debug, Clone)]
pub struct GenericVariadicInstance {
    pub c_name: String,
    pub return_type: BaseType,
    pub params: Vec<Param>,
    pub body: Vec<Stmt>,
    pub labels: Vec<Decl>,
    pub handle_block: Vec<Decl>,
    pub pack_param_name: String,
    pub pack_values: Vec<(String, BaseType)>,
    pub template_ns: String,
}

#[derive(Clone)]
struct LateGenericMethodDefinition {
    signature: FnSig,
    target: String,
    params: Vec<Param>,
    body: Vec<Stmt>,
    is_inline: bool,
    is_instance: bool,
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
    /// Generic enum templates specialized for concrete C99 uses.
    pub generic_enums: HashMap<String, GenericEnumDef>,
    /// Generated helpers for concrete generic enum method calls.
    pub generic_enum_functions: Vec<String>,
    /// Generic heterogeneous variadic templates specialized at C99 call sites.
    pub generic_variadic_templates: HashMap<String, GenericVariadicTemplate>,
    pub generic_variadic_instances: Vec<GenericVariadicInstance>,
    pub generic_variadic_instance_names: std::collections::HashSet<String>,
    pub generic_variadic_prototypes: Vec<String>,
    /// Methods first reached while specializing heterogeneous variadic packs.
    pub late_generic_methods: std::collections::HashSet<String>,
    /// Concrete argument packs active while emitting a specialized template.
    pub generic_variadic_packs: HashMap<String, Vec<(String, BaseType)>>,
    /// Extern prototypes to emit verbatim, tagged by owning module.
    pub extern_protos: Vec<(String, String)>,
    /// Variable name -> declared type (for println inference / method calls).
    pub var_types: HashMap<String, BaseType>,
    /// Hidden length parameter names for homogeneous variadic arrays.
    pub variadic_lengths: HashMap<String, String>,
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
    pub current_expected_type: Option<BaseType>,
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
            BaseType::Struct { name, .. } => {
                out.insert(name.clone());
            }
            BaseType::Blueprint { name, generics, .. } | BaseType::Enum { name, generics, .. } => {
                out.insert(name.clone());
                if !generics.is_empty() {
                    out.insert(format!("__fl_enum_inst:{}", ty.as_str()));
                    for generic in generics {
                        collect_ty(generic, out);
                    }
                }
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
            Expr::Spread { operand, .. } => collect_expr(operand, out),
            Expr::QuestionMark(e) => collect_expr(e, out),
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
            generic_enums: HashMap::new(),
            generic_enum_functions: Vec::new(),
            generic_variadic_templates: HashMap::new(),
            generic_variadic_instances: Vec::new(),
            generic_variadic_instance_names: std::collections::HashSet::new(),
            generic_variadic_prototypes: Vec::new(),
            late_generic_methods: std::collections::HashSet::new(),
            generic_variadic_packs: HashMap::new(),
            extern_protos: Vec::new(),
            var_types: HashMap::new(),
            variadic_lengths: HashMap::new(),
            ns_prefix: String::new(),
            impl_target: None,
            loop_depth: 0,
            label_counter: 0,
            current_return_type: None,
            current_expected_type: None,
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
        let mut needed_structs = self.compute_needed_structs(modules, main_ast);
        self.instantiate_generic_enums(&mut needed_structs)?;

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
        for e in &self.enums {
            if needed_structs.contains(&e.name)
                && !e.module.is_empty()
                && !used_modules.contains(&e.module)
            {
                used_modules.push(e.module.clone());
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
            self.emit_generic_enums_for(&safe)?;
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
        self.emit_generic_enums_for("")?;
        self.emit_generic_enum_functions();
        self.emit_fn_prototypes_for("", false);
        let main_definitions_start = self.output.len();
        self.emit_bodies_for(main_ast)?;
        self.emit_generic_variadic_instances()?;
        self.emit_late_generic_method_definitions(modules, main_ast)?;
        let mut main_c = std::mem::take(&mut self.output);
        if !self.generic_variadic_prototypes.is_empty() {
            let prototypes = format!("{}\n", self.generic_variadic_prototypes.join("\n"));
            main_c.insert_str(main_definitions_start, &prototypes);
        }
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

    fn emit_generic_variadic_instances(&mut self) -> Result<(), String> {
        let mut next = 0;
        let mut emitted = std::collections::HashSet::new();
        while next < self.generic_variadic_instances.len() {
            let instance = self.generic_variadic_instances[next].clone();
            next += 1;
            if !emitted.insert(instance.c_name.clone()) {
                continue;
            }
            let saved_ns = self.ns_prefix.clone();
            let saved_module = self.current_module.clone();
            self.ns_prefix = instance.template_ns.clone();
            self.current_module.clear();
            let previous_pack = self.generic_variadic_packs.insert(
                instance.pack_param_name.clone(),
                instance.pack_values.clone(),
            );
            let result = self.emit_fn_definition(
                &instance.c_name,
                &instance.return_type,
                &instance.params,
                &instance.body,
                &instance.labels,
                &instance.handle_block,
                None,
                false,
                false,
                true,
            );
            if let Some(previous_pack) = previous_pack {
                self.generic_variadic_packs
                    .insert(instance.pack_param_name.clone(), previous_pack);
            } else {
                self.generic_variadic_packs
                    .remove(&instance.pack_param_name);
            }
            self.ns_prefix = saved_ns;
            self.current_module = saved_module;
            result?;
        }
        Ok(())
    }

    fn emit_late_generic_method_definitions(
        &mut self,
        modules: &[&crate::loader::LoadedModule],
        main_ast: &[Stmt],
    ) -> Result<(), String> {
        if self.late_generic_methods.is_empty() {
            return Ok(());
        }
        let mut definitions = Vec::new();
        for module in modules {
            let namespace = format!("{}__", safe_module_name(&module.name));
            self.collect_method_definitions(&module.ast, &namespace, &mut definitions);
        }
        self.collect_method_definitions(main_ast, "", &mut definitions);

        for definition in &definitions {
            let signature = &definition.signature;
            if !self.late_generic_methods.contains(&signature.c_name) {
                continue;
            }
            let prototype = format!(
                "{} {}({});",
                types::c_type(&signature.ret)?,
                signature.c_name,
                Self::sig_param_str(signature)
            );
            if !self.generic_variadic_prototypes.contains(&prototype) {
                self.generic_variadic_prototypes.push(prototype);
            }

            let saved_namespace = self.ns_prefix.clone();
            let saved_module = self.current_module.clone();
            self.ns_prefix = signature.ns.clone();
            self.current_module.clear();
            let result = self.emit_fn_definition(
                &signature.c_name,
                &signature.ret,
                &definition.params,
                &definition.body,
                &[],
                &[],
                Some(&definition.target),
                definition.is_inline,
                definition.is_instance,
                false,
            );
            self.ns_prefix = saved_namespace;
            self.current_module = saved_module;
            result?;
        }

        if let Some(missing) = self.late_generic_methods.iter().find(|name| {
            !definitions
                .iter()
                .any(|definition| &definition.signature.c_name == *name)
        }) {
            return Err(format!(
                "C99 could not find a body for variadic method `{}`",
                missing
            ));
        }
        Ok(())
    }

    fn collect_method_definitions(
        &self,
        stmts: &[Stmt],
        namespace: &str,
        out: &mut Vec<LateGenericMethodDefinition>,
    ) {
        for stmt in stmts {
            match stmt {
                Stmt::Declaration(decl) => {
                    self.collect_method_declaration(decl, namespace, out);
                }
                Stmt::Splice(stmts) => self.collect_method_definitions(stmts, namespace, out),
                _ => {}
            }
        }
    }

    fn collect_method_declaration(
        &self,
        decl: &Decl,
        namespace: &str,
        out: &mut Vec<LateGenericMethodDefinition>,
    ) {
        match decl {
            Decl::NamespaceDecl { name, decls, .. } => {
                let nested_namespace = format!("{}{}__", namespace, name);
                for decl in decls {
                    self.collect_method_declaration(decl, &nested_namespace, out);
                }
            }
            Decl::ImplDecl {
                target, methods, ..
            } => {
                for method in methods {
                    if let Decl::FnDecl {
                        name,
                        params,
                        body,
                        is_prototype,
                        is_inline,
                        ..
                    } = method
                    {
                        let is_instance = method.is_instance_method();
                        if *is_prototype {
                            continue;
                        }
                        if let Some(signature) = self.fns.iter().find(|signature| {
                            signature.is_method
                                && signature.base_name == *name
                                && signature.ns == namespace
                                && signature.impl_target.as_deref() == Some(target.as_str())
                                && signature.params.len() == params.len() + usize::from(is_instance)
                        }) {
                            out.push(LateGenericMethodDefinition {
                                signature: signature.clone(),
                                target: target.clone(),
                                params: params.clone(),
                                body: body.clone(),
                                is_inline: *is_inline,
                                is_instance,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn emit_enums_for(&mut self, module: &str) -> Result<(), String> {
        let enums = self.enums.clone();
        for def in enums
            .iter()
            .filter(|def| def.module == module && def.generic_args.is_empty())
        {
            self.emit_enum_def(def)?;
        }
        Ok(())
    }

    fn emit_generic_enums_for(&mut self, module: &str) -> Result<(), String> {
        let enums = self.enums.clone();
        for def in enums
            .iter()
            .filter(|def| def.module == module && !def.generic_args.is_empty())
        {
            self.emit_enum_def(def)?;
        }
        Ok(())
    }

    fn emit_enum_def(&mut self, def: &EnumDef) -> Result<(), String> {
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
        Ok(())
    }

    fn emit_generic_enum_functions(&mut self) {
        for function in self.generic_enum_functions.clone() {
            self.output.push_str(&function);
            self.output.push('\n');
        }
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

    pub(crate) fn sig_param_str(f: &FnSig) -> String {
        let params: Vec<String> = f
            .params
            .iter()
            .enumerate()
            .flat_map(|(index, (n, t))| {
                let ct = types::c_type(t).unwrap_or_else(|_| "int".to_string());
                let parameter = if n.is_empty() {
                    ct
                } else {
                    format!("{} {}", ct, n)
                };
                if f.variadic_index == Some(index) {
                    vec![parameter, format!("size_t __fl_len_{}", n)]
                } else {
                    vec![parameter]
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
                BaseType::Struct { name, .. } => {
                    out.insert(name.clone());
                }
                BaseType::Blueprint { name, generics, .. }
                | BaseType::Enum { name, generics, .. } => {
                    out.insert(name.clone());
                    if !generics.is_empty() {
                        out.insert(format!("__fl_enum_inst:{}", ty.as_str()));
                        for generic in generics {
                            collect_type_names(generic, out);
                        }
                    }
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

    fn instantiate_generic_enums(
        &mut self,
        needed_types: &mut std::collections::HashSet<String>,
    ) -> Result<(), String> {
        let instantiations: Vec<BaseType> = needed_types
            .iter()
            .filter_map(|name| name.strip_prefix("__fl_enum_inst:"))
            .map(BaseType::from_str)
            .collect();

        for instantiation in instantiations {
            let (source_name, provided_args) = match &instantiation {
                BaseType::Blueprint { name, generics, .. }
                | BaseType::Enum { name, generics, .. } => {
                    (name.rsplit("::").next().unwrap_or(name), generics)
                }
                _ => continue,
            };
            let Some(template) = self.generic_enums.get(source_name).cloned() else {
                continue;
            };

            let mut concrete_args = provided_args.clone();
            let mut substitutions = HashMap::new();
            for (index, param) in template.generic_params.iter().enumerate() {
                if index >= concrete_args.len() {
                    let Some(default) = template.generic_defaults.get(param) else {
                        return Err(format!(
                            "generic enum `{}` requires a type argument for `{}`",
                            template.name, param
                        ));
                    };
                    concrete_args.push(default.substitute_generics(&substitutions));
                }
                substitutions.insert(param.clone(), concrete_args[index].clone());
            }
            if concrete_args.len() != template.generic_params.len() {
                return Err(format!(
                    "generic enum `{}` expects {} type arguments, got {}",
                    template.name,
                    template.generic_params.len(),
                    concrete_args.len()
                ));
            }

            let c_name = types::generic_enum_c_name(&template.name, &concrete_args);
            if self.enums.iter().any(|enum_def| enum_def.name == c_name) {
                continue;
            }
            let variants = template
                .variants
                .iter()
                .map(|variant| {
                    let payload = match &variant.payload {
                        EnumVariantPayload::None => EnumVariantPayload::None,
                        EnumVariantPayload::Tuple(fields) => EnumVariantPayload::Tuple(
                            fields
                                .iter()
                                .map(|field| field.substitute_generics(&substitutions))
                                .collect(),
                        ),
                        EnumVariantPayload::Struct(fields) => {
                            let mut fields = fields.clone();
                            for field in &mut fields {
                                field.type_node =
                                    field.type_node.substitute_generics(&substitutions);
                            }
                            EnumVariantPayload::Struct(fields)
                        }
                    };
                    EnumVariantDef {
                        name: variant.name.clone(),
                        tag: variant.tag,
                        payload,
                    }
                })
                .collect();
            self.enums.push(EnumDef {
                name: c_name.clone(),
                source_name: template.name.clone(),
                generic_args: concrete_args.clone(),
                variants,
                module: String::new(),
            });
            needed_types.insert(c_name.clone());
            self.register_generic_enum_helpers(
                &template.name,
                &c_name,
                &concrete_args,
                needed_types,
            )?;
        }
        Ok(())
    }

    fn register_generic_enum_helpers(
        &mut self,
        source_name: &str,
        enum_c_name: &str,
        generic_args: &[BaseType],
        needed_types: &mut std::collections::HashSet<String>,
    ) -> Result<(), String> {
        if !matches!(source_name, "Option" | "Result") {
            return Ok(());
        }
        let value_type = generic_args
            .first()
            .ok_or_else(|| format!("generic enum `{}` requires a value type", source_name))?;
        let value_c_type = types::c_type(value_type)?;
        let (success_variant, failure_variant, error_type) = if source_name == "Option" {
            ("Some", "None", None)
        } else {
            ("Ok", "Err", generic_args.get(1))
        };
        self.enum_variant_tag(enum_c_name, success_variant)?;
        self.enum_variant_tag(enum_c_name, failure_variant)?;
        let tuple_type = BaseType::Tuple(vec![
            (Some("val".to_string()), value_type.clone()),
            (Some("ok".to_string()), BaseType::Bool),
        ]);
        let tuple_name = tuple_type
            .tuple_struct_name()
            .ok_or_else(|| "could not name generic enum result tuple".to_string())?;
        self.register_tuple_structs(&tuple_type);
        needed_types.insert(tuple_name);
        let tuple_c_type = types::c_type(&tuple_type)?;
        let zero_value = format!("(({}){{0}})", value_c_type);

        let success_field = format!("{}_0", success_variant);
        self.generic_enum_functions.push(format!(
            "{} {}__get(const {}* self) {{\n    if (self->tag == {}_{}) return ({}){{.val = self->{}, .ok = true}};\n    return ({}){{.val = {}, .ok = false}};\n}}",
            tuple_c_type,
            enum_c_name,
            enum_c_name,
            enum_c_name,
            success_variant,
            tuple_c_type,
            success_field,
            tuple_c_type,
            zero_value
        ));
        let helper_args = format!("const {}* self, {} fallback", enum_c_name, value_c_type);
        for method in ["get_or", "unwrap_or"] {
            self.generic_enum_functions.push(format!(
                "{} {}__{}({}) {{\n    if (self->tag == {}_{}) return self->{};\n    return fallback;\n}}",
                value_c_type,
                enum_c_name,
                method,
                helper_args,
                enum_c_name,
                success_variant,
                success_field
            ));
        }

        if let Some(error_type) = error_type {
            let error_c_type = types::c_type(error_type)?;
            let error_tuple_type = BaseType::Tuple(vec![
                (Some("err".to_string()), error_type.clone()),
                (Some("ok".to_string()), BaseType::Bool),
            ]);
            let error_tuple_name = error_tuple_type
                .tuple_struct_name()
                .ok_or_else(|| "could not name generic enum error tuple".to_string())?;
            self.register_tuple_structs(&error_tuple_type);
            needed_types.insert(error_tuple_name);
            let error_tuple_c_type = types::c_type(&error_tuple_type)?;
            self.generic_enum_functions.push(format!(
                "{} {}__get_err(const {}* self) {{\n    if (self->tag == {}_{}) return ({}){{.err = self->{}_0, .ok = true}};\n    return ({}){{.err = (({}){{0}}), .ok = false}};\n}}",
                error_tuple_c_type,
                enum_c_name,
                enum_c_name,
                enum_c_name,
                failure_variant,
                error_tuple_c_type,
                failure_variant,
                error_tuple_c_type,
                error_c_type
            ));
        }
        Ok(())
    }

    pub(crate) fn enum_variant_tag(
        &self,
        enum_name: &str,
        variant_name: &str,
    ) -> Result<i128, String> {
        self.enums
            .iter()
            .find(|def| def.name == enum_name)
            .and_then(|def| {
                def.variants
                    .iter()
                    .find(|variant| variant.name == variant_name)
            })
            .map(|variant| variant.tag)
            .ok_or_else(|| {
                format!(
                    "generic enum `{}` is missing variant `{}`",
                    enum_name, variant_name
                )
            })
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
            let registered_type = if p.is_variadic {
                BaseType::Array {
                    base_type: Box::new(param_type.clone()),
                    size: Box::new(None),
                }
            } else {
                param_type.clone()
            };
            let ct = types::c_type(&registered_type)
                .map_err(|e| format!("{} (in function `{}`, param `{}`)", e, c_name, p.name))?;
            let pname = if p.name.is_empty() {
                format!("arg{}", param_strs.len())
            } else {
                p.name.clone()
            };
            param_strs.push(format!("{} {}", ct, pname));
            param_names.push(pname.clone());
            self.var_types.insert(pname.clone(), registered_type);
            if p.is_variadic {
                let length_name = format!("__fl_len_{}", pname);
                param_strs.push(format!("size_t {}", length_name));
                param_names.push(length_name.clone());
                self.variadic_lengths.insert(pname, length_name);
            }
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
        for param in params.iter().filter(|param| param.is_variadic) {
            self.emit_line(&format!("(void){};", param.name));
            self.emit_line(&format!("(void)__fl_len_{};", param.name));
        }
        // Register param types for println inference.
        for p in params {
            let param_type = self.inferred_parameter_type(p);
            let registered_type = if p.is_variadic {
                BaseType::Array {
                    base_type: Box::new(param_type),
                    size: Box::new(None),
                }
            } else {
                param_type
            };
            self.var_types.insert(p.name.clone(), registered_type);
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
        Expr::Spread { operand, .. } => expr_uses_this(operand),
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
