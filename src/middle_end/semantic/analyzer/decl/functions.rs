use super::super::*;
use super::params_match_by_type;
use std::collections::HashMap;

fn collect_goto_targets(stmts: &[Stmt], targets: &mut Vec<String>) {
    for stmt in stmts {
        match stmt {
            Stmt::GotoStmt(Expr::Label(name)) | Stmt::GotoStmt(Expr::Identifier(name)) => {
                targets.push(name.trim_start_matches('@').to_string())
            }
            Stmt::Block(inner) | Stmt::ThisBlock(inner) | Stmt::Splice(inner) => {
                collect_goto_targets(inner, targets)
            }
            Stmt::IfStmt {
                then_block,
                else_block,
                ..
            } => {
                collect_goto_targets(then_block, targets);
                if let Some(block) = else_block {
                    collect_goto_targets(block, targets);
                }
            }
            Stmt::WhileStmt {
                body: EitherBlock::Inline(inner),
                ..
            }
            | Stmt::DoWhileStmt {
                body: EitherBlock::Inline(inner),
                ..
            } => collect_goto_targets(inner, targets),
            Stmt::ForStmt { init, body, .. } => {
                if let Some(init) = init {
                    collect_goto_targets(std::slice::from_ref(init), targets);
                }
                if let EitherBlock::Inline(inner) = body {
                    collect_goto_targets(inner, targets);
                }
            }
            Stmt::ForIn { body, .. } => collect_goto_targets(body, targets),
            Stmt::ForInStmt {
                body: EitherBlock::Inline(inner),
                ..
            } => collect_goto_targets(inner, targets),
            Stmt::LoopStmt {
                body: EitherBlock::Inline(inner),
                ..
            } => collect_goto_targets(inner, targets),
            Stmt::SwitchStmt { cases, .. } => collect_goto_targets(cases, targets),
            Stmt::CaseStmt { body, .. } => collect_goto_targets(body, targets),
            Stmt::TryCatchStmt { try_block, catches } => {
                collect_goto_targets(try_block, targets);
                for catch in catches {
                    collect_goto_targets(&catch.body, targets);
                }
            }
            _ => {}
        }
    }
}

impl SemanticAnalyzer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn visit_fn_decl(
        &mut self,
        visibility: &Visibility,
        name: &str,
        params: &[Param],
        return_type: &BaseType,
        body: &[Stmt],
        labels: &[Decl],
        handle_block: &[Decl],
        is_abstract: bool,
        is_prototype: bool,
        generics: &[BaseType],
        generic_defaults: &[(String, BaseType)],
    ) -> Result<(), String> {
        if name == "init"
            && let Some(type_name) = &self.scope.current_type_name
        {
            let return_name = return_type.as_str();
            let return_name = return_name
                .rsplit("::")
                .next()
                .unwrap_or(&return_name)
                .split('<')
                .next()
                .unwrap_or(&return_name);
            let short_type_name = type_name
                .rsplit("::")
                .next()
                .unwrap_or(type_name)
                .split('<')
                .next()
                .unwrap_or(type_name);
            if return_name != "Self" && return_name != short_type_name {
                return Err(format!(
                    "Semantic Error: Constructor 'init' for '{}' must return '{}' or 'Self', found '{}'.",
                    short_type_name, short_type_name, return_name
                ));
            }
        }
        if !generic_defaults.is_empty() {
            self.fn_generic_defaults
                .insert(name.to_string(), generic_defaults.iter().cloned().collect());
        }
        // Temporarily bind generic params in the current scope so default
        // value expressions like `y: T = T.default()` can resolve `T`.
        // Restored after validation; the real bindings happen in the
        // function's inner scope below.
        let mut temp_generic_bindings: Vec<(String, Option<SymbolInfo>)> = Vec::new();
        {
            let mut env = self.current_env.borrow_mut();
            for g in generics {
                let g_name = match g {
                    BaseType::GenericParam(name) => name.clone(),
                    BaseType::New(name) => name.clone(),
                    _ => g.as_str(),
                };
                if !g_name.is_empty() && g_name != "unknown" {
                    let clean_name = g_name.trim_start_matches("...").to_string();
                    let g_info = SymbolInfo {
                        name: clean_name.clone(),
                        kind: SymbolKind::Variable {
                            type_node: BaseType::Type(Box::new(BaseType::GenericParam(
                                clean_name.clone(),
                            ))),
                            editability: Editability::NotEditable,
                            is_array: false,
                        },
                        visibility: Visibility::Public,
                        dependencies: vec![],
                        is_used: true,
                        is_param: false,
                        is_uninitialized: false,
                        is_compilable: false,
                    };
                    let prev = env.symbols.insert(clean_name.clone(), g_info);
                    temp_generic_bindings.push((clean_name, prev));
                }
            }
        }
        let mut resolved_params = params.to_vec();
        for p in &mut resolved_params {
            if let Some(ref def_val) = p.default_value {
                let inferred = self.visit_expression(def_val)?;
                if matches!(p.type_node, BaseType::Unknown | BaseType::Auto) {
                    let generic_name = generics
                        .iter()
                        .find_map(|generic| match generic {
                            BaseType::GenericParam(name) if name == &inferred => Some(name.clone()),
                            BaseType::Blueprint { name, .. } if name == &inferred => {
                                Some(name.clone())
                            }
                            _ => None,
                        })
                        .or_else(|| {
                            let info = self.current_env.borrow().lookup(&inferred)?;
                            let type_node = match info.kind {
                                SymbolKind::Variable { type_node, .. } => type_node,
                                _ => return None,
                            };
                            match type_node {
                                BaseType::Type(inner) => match *inner {
                                    BaseType::GenericParam(name) => Some(name),
                                    _ => None,
                                },
                                BaseType::GenericParam(name) => Some(name),
                                _ => None,
                            }
                        });
                    if let Some(name) = generic_name {
                        p.type_node = BaseType::GenericParam(name);
                    } else if self
                        .current_env
                        .borrow()
                        .lookup_blueprint(&inferred)
                        .is_some()
                    {
                        p.type_node = BaseType::Struct {
                            name: inferred.clone(),
                            fields: Box::new(HashMap::new()),
                            methods: Box::new(HashMap::new()),
                            generics: Vec::new(),
                        };
                    } else if self.global_metadata.contains_key(&inferred) {
                        p.type_node = BaseType::Struct {
                            name: inferred.clone(),
                            fields: Box::new(HashMap::new()),
                            methods: Box::new(HashMap::new()),
                            generics: Vec::new(),
                        };
                    } else {
                        p.type_node = match inferred.as_str() {
                            "int" | "int32" => BaseType::Int(Size::S32),
                            "int8" => BaseType::Int(Size::S8),
                            "int16" => BaseType::Int(Size::S16),
                            "int64" => BaseType::Int(Size::S64),
                            "uint" | "uint32" => BaseType::UInt(Size::S32),
                            "uint8" => BaseType::UInt(Size::S8),
                            "uint16" => BaseType::UInt(Size::S16),
                            "uint64" => BaseType::UInt(Size::S64),
                            "float" | "float32" => BaseType::Float(Size::S32),
                            "float64" => BaseType::Float(Size::S64),
                            "bool" => BaseType::Bool,
                            "char" => BaseType::Char,
                            "uchar" => BaseType::UChar,
                            "str" => BaseType::Str,
                            "ustr" => BaseType::UStr,
                            _ => BaseType::Blueprint {
                                name: inferred.clone(),
                                fields: Box::new(HashMap::new()),
                                methods: Box::new(HashMap::new()),
                                generics: Vec::new(),
                            },
                        };
                    }
                } else if !self.types_are_compatible(&p.type_node.as_str(), &inferred) {
                    return Err(format!(
                        "Semantic Error: Default value for parameter '{}' has type '{}', incompatible with declared type '{}'.",
                        p.name,
                        inferred,
                        p.type_node.as_str()
                    ));
                }
            }
        }

        {
            let mut env = self.current_env.borrow_mut();
            for (n, prev) in temp_generic_bindings {
                match prev {
                    Some(old) => {
                        env.symbols.insert(n, old);
                    }
                    None => {
                        env.symbols.remove(&n);
                    }
                }
            }
        }

        let mut seen_default = false;
        for p in &resolved_params {
            if p.default_value.is_some() {
                seen_default = true;
            } else if seen_default {
                return Err(format!(
                    "Semantic Error: Required parameter '{}' cannot follow a parameter with a default value in function '{}'.",
                    p.name, name
                ));
            }
        }

        let is_member_method = self.scope.is_member_context();
        let is_directive_member = name.starts_with("@compile::") || name.starts_with("@sys::");

        if !is_member_method && !is_directive_member {
            let sig = FnSignature {
                name: name.to_string(),
                generics: generics.to_vec(),
                params: resolved_params.clone(),
                return_type: return_type.clone(),
                is_abstract,
            };
            if is_prototype {
                self.forward_prototypes.push(sig);
            } else {
                self.fn_implementations.push(sig);
            }
        }

        if !is_member_method {
            let _is_var = resolved_params
                .last()
                .map(|p| p.is_variadic)
                .unwrap_or(false);
            let min_args = resolved_params
                .iter()
                .take_while(|p| p.default_value.is_none() && !p.is_variadic)
                .count();

            if let Some(existing_sigs) = self.fn_overloads.get(name) {
                for ex in existing_sigs {
                    if params_match_by_type(&ex.params, &resolved_params)
                        && ex.generics == *generics
                        && ex.return_type == *return_type
                    {
                        continue;
                    }
                    let ex_min = ex
                        .params
                        .iter()
                        .take_while(|p| p.default_value.is_none() && !p.is_variadic)
                        .count();
                    let ex_max = ex.params.len();
                    for ex_len in ex_min..=ex_max {
                        let ex_prefix: Vec<String> = ex.params[..ex_len]
                            .iter()
                            .map(|p| p.type_node.as_str())
                            .collect();
                        for len in min_args..=resolved_params.len() {
                            let prefix: Vec<String> = resolved_params[..len]
                                .iter()
                                .map(|p| p.type_node.as_str())
                                .collect();
                            if prefix == ex_prefix {
                                return Err(format!(
                                    "Semantic Error: Overload conflict for function '{}': default parameters create an ambiguity with existing overload.",
                                    name
                                ));
                            }
                        }
                    }
                }
            }

            let sigs = self.fn_overloads.entry(name.to_string()).or_default();
            if !sigs.iter().any(|s| {
                params_match_by_type(&s.params, &resolved_params) && s.generics == *generics
            }) {
                sigs.push(FnSignature {
                    name: name.to_string(),
                    generics: generics.to_vec(),
                    params: resolved_params.clone(),
                    return_type: return_type.clone(),
                    is_abstract,
                });
            }
        }
        let exec_mode = detect_execution_mode(body);
        let is_compilable_fn =
            name.starts_with("@compile::") || exec_mode == ExecutionMode::FullyCompilable;

        let fn_info = SymbolInfo {
            name: name.to_string(),
            kind: SymbolKind::Function {
                params: resolved_params.clone(),
                return_type: return_type.clone(),
                generics: generics.to_vec(),
                body: Some(body.to_vec()),
            },
            visibility: visibility.clone(),
            dependencies: vec![],
            is_used: false,
            is_param: false,
            is_uninitialized: false,
            is_compilable: is_compilable_fn,
        };
        self.current_env
            .borrow_mut()
            .define(name.to_string(), fn_info)?;

        let prev_in_generic = self.scope.in_generic_template;
        if !generics.is_empty() {
            self.scope.in_generic_template = true;
        }
        let prev_flags = self.active_flags.clone();
        let prev_return = self.active_return_type.clone();
        let prev_context = self.scope.current_context.clone();
        let prev_deleted = self.memory.deleted_vars.clone();
        let prev_heap = self.memory.heap_allocated_vars.clone();
        self.memory.deleted_vars.clear();
        self.memory.heap_allocated_vars.clear();
        let ctx_name = if let Some(ref tname) = self.scope.current_type_name {
            format!("{}::{}", tname, name)
        } else {
            name.to_string()
        };
        self.scope.current_context = Some(ctx_name.clone());
        let sig_key = super::make_sig_key(name, &resolved_params);
        self.dependency_graph
            .entry(sig_key)
            .or_default()
            .insert(ctx_name.clone());

        self.active_flags.insert(Flag::HasReturn);
        self.active_flags.insert(Flag::HasThrow);
        self.active_flags.insert(Flag::HasYield);
        self.active_flags.insert(Flag::HasLeave);
        self.active_return_type = Some(return_type.clone());

        self.enter_scope();
        for g in generics {
            let g_name = match g {
                BaseType::GenericParam(name) => name.clone(),
                BaseType::New(name) => name.clone(),
                _ => g.as_str(),
            };
            if !g_name.is_empty() && g_name != "unknown" {
                let clean_name = g_name.trim_start_matches("...").to_string();
                let g_info = SymbolInfo {
                    name: clean_name.clone(),
                    kind: SymbolKind::Variable {
                        type_node: BaseType::Type(Box::new(BaseType::GenericParam(
                            clean_name.clone(),
                        ))),
                        editability: Editability::NotEditable,
                        is_array: false,
                    },
                    visibility: Visibility::Public,
                    dependencies: vec![],
                    is_used: true,
                    is_param: false,
                    is_uninitialized: false,
                    is_compilable: false,
                };
                let _ = self
                    .current_env
                    .borrow_mut()
                    .define(clean_name.clone(), g_info.clone());
                if g_name != clean_name {
                    let _ = self.current_env.borrow_mut().define(g_name, g_info);
                }
            }
        }
        for p in &resolved_params {
            self.record_type_dependencies(&p.type_node);
            let (param_type, is_arr) = if p.is_variadic {
                (
                    BaseType::Array {
                        base_type: Box::new(self.resolve_type(&p.type_node)),
                        size: Box::new(None),
                    },
                    true,
                )
            } else {
                (self.resolve_type(&p.type_node), false)
            };
            let param_info = SymbolInfo {
                name: p.name.clone(),
                kind: SymbolKind::Variable {
                    type_node: param_type,
                    editability: Editability::Editable,
                    is_array: is_arr,
                },
                visibility: Visibility::Public,
                dependencies: vec![],
                is_used: body.is_empty() || is_abstract || p.name.starts_with('_'),
                is_param: true,
                is_uninitialized: false,
                is_compilable: false,
            };
            self.current_env
                .borrow_mut()
                .define(p.name.clone(), param_info)?;
        }

        let mut resolved_fn_return = return_type.clone();
        if let BaseType::TypeExpr(expr) = return_type {
            let ret_t = self.visit_expression(expr)?;
            let clean_t = if ret_t.starts_with("type<") && ret_t.ends_with('>') {
                strip_wrapper(&ret_t, "type<").to_string()
            } else {
                ret_t
            };
            if generics.iter().any(|g| g.as_str() == clean_t)
                || clean_t == "generic"
                || clean_t.starts_with("Generic")
            {
                return Err("Semantic Error: 'typeof' is currently not supported for generic or runtime types. This feature will be supported in future versions.".to_string());
            }
            resolved_fn_return = BaseType::from_str(&clean_t);
            if let Some(sigs) = self.fn_overloads.get_mut(name) {
                for sig in sigs.iter_mut() {
                    if matches!(sig.return_type, BaseType::TypeExpr(_)) {
                        sig.return_type = resolved_fn_return.clone();
                    }
                }
            }
            let info_opt = self.current_env.borrow().lookup(name);
            if let Some(mut info) = info_opt {
                if let SymbolKind::Function {
                    ref mut return_type,
                    ..
                } = info.kind
                {
                    *return_type = resolved_fn_return.clone();
                }
                self.current_env
                    .borrow_mut()
                    .define_or_update(name.to_string(), info);
            }
        }
        self.active_return_type = Some(resolved_fn_return.clone());

        self.record_type_dependencies(&resolved_fn_return);
        for s in body {
            self.visit_statement(s)?;
        }

        {
            let label_names: std::collections::HashSet<String> = labels
                .iter()
                .filter_map(|decl| match decl {
                    Decl::LabelDecl { name, .. } => Some(name.trim_start_matches('@').to_string()),
                    _ => None,
                })
                .collect();
            let mut goto_targets = Vec::new();
            collect_goto_targets(body, &mut goto_targets);
            for label in labels {
                if let Decl::LabelDecl {
                    body: label_body, ..
                } = label
                {
                    collect_goto_targets(label_body, &mut goto_targets);
                }
            }
            for handle in handle_block {
                if let Decl::FnDecl {
                    body: handle_body, ..
                } = handle
                {
                    collect_goto_targets(handle_body, &mut goto_targets);
                }
            }
            if let Some(target) = goto_targets
                .iter()
                .find(|target| !label_names.contains(*target))
            {
                return Err(format!(
                    "Semantic Error: goto target '@{}' is not declared in function '{}'",
                    target, name
                ));
            }
        }
        for label in labels {
            if let Decl::LabelDecl {
                name: label_name,
                body: label_body,
                ..
            } = label
            {
                self.visit_label_decl(label_name, label_body)?;
            }
        }
        for handle in handle_block {
            if let Decl::FnDecl {
                params: handle_params,
                body: handle_body,
                ..
            } = handle
            {
                self.enter_scope();
                for param in handle_params {
                    let type_node = self.resolve_type(&param.type_node);
                    let info = SymbolInfo {
                        name: param.name.clone(),
                        kind: SymbolKind::Variable {
                            type_node,
                            editability: Editability::NotEditable,
                            is_array: false,
                        },
                        visibility: Visibility::Private,
                        dependencies: Vec::new(),
                        is_used: true,
                        is_param: true,
                        is_uninitialized: false,
                        is_compilable: false,
                    };
                    self.current_env
                        .borrow_mut()
                        .define(param.name.clone(), info)?;
                }
                for statement in handle_body {
                    self.visit_statement(statement)?;
                }
                self.leave_scope();
            }
        }

        if name != "main"
            && !body.is_empty()
            && resolved_fn_return != BaseType::Void
            && !self.block_always_terminates(body)
        {
            return Err(format!(
                "Semantic Error: Not all control paths return a value in function '{}' (declared return type '{}').",
                name,
                return_type.as_str()
            ));
        }

        self.leave_scope();

        self.active_flags = prev_flags;
        self.active_return_type = prev_return;
        self.scope.current_context = prev_context;
        self.memory.deleted_vars = prev_deleted;
        self.memory.heap_allocated_vars = prev_heap;
        self.scope.in_generic_template = prev_in_generic;
        Ok(())
    }

    pub(crate) fn visit_macro_decl(
        &mut self,
        name: &str,
        params: &[Param],
        pattern: &[MacroPatternItem],
        body: &[Stmt],
        visibility: &Visibility,
    ) -> Result<(), String> {
        // Macro bodies execute at compile time, so local variable
        // declarations are allowed: they live in the compile-time
        // interpreter environment and are never spliced into the caller
        // (only `in { ... }` / `return in { ... }` blocks inject code).
        self.macro_overloads
            .entry(name.to_string())
            .or_default()
            .push((params.to_vec(), BaseType::Void, body.to_vec()));
        let without_dollar = name.trim_start_matches('$');
        if without_dollar != name {
            self.macro_overloads
                .entry(without_dollar.to_string())
                .or_default()
                .push((params.to_vec(), BaseType::Void, body.to_vec()));
        }
        for item in pattern {
            if let MacroPatternItem::Keyword(MacroKeyword::Custom(kw)) = item {
                self.macro_aliases
                    .entry(kw.clone())
                    .or_insert_with(|| name.to_string());
            }
        }
        let info = SymbolInfo {
            name: name.to_string(),
            kind: SymbolKind::Macro {
                params: params.to_vec(),
                return_type: BaseType::Void,
                body: body.to_vec(),
            },
            visibility: visibility.clone(),
            dependencies: vec![],
            is_used: false,
            is_param: false,
            is_uninitialized: false,
            is_compilable: false,
        };
        let _ = self.current_env.borrow_mut().define(name.to_string(), info);
        Ok(())
    }

    /// Context A: resolve every body-less `fn` prototype inside `@compile`
    /// against the compiler's intrinsic table.
    fn resolve_compile_intrinsics(&mut self, decls: &[Decl]) -> Result<(), String> {
        use crate::middle_end::interpreter::intrinsics::CompilerIntrinsics;
        for d in decls {
            match d {
                Decl::FnDecl {
                    name: fn_name,
                    params,
                    return_type,
                    is_prototype: true,
                    ..
                } => {
                    self.check_compile_intrinsic(fn_name, params, return_type)?;
                }
                Decl::ImplDecl {
                    target, methods, ..
                } if target.starts_with("type") => {
                    for m in methods {
                        let Decl::FnDecl {
                            name: fn_name,
                            is_prototype: true,
                            ..
                        } = m
                        else {
                            continue;
                        };
                        if !CompilerIntrinsics::is_type_property(fn_name) {
                            return Err(format!(
                                "no compiler intrinsic `{}` in `@compile`",
                                fn_name
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn check_compile_intrinsic(
        &self,
        fn_name: &str,
        params: &[Param],
        return_type: &BaseType,
    ) -> Result<(), String> {
        use crate::middle_end::interpreter::intrinsics::CompilerIntrinsics;
        let Some(sig) = CompilerIntrinsics::find_compile_member(fn_name) else {
            return Err(format!("no compiler intrinsic `{}` in `@compile`", fn_name));
        };
        let arg_count = params.len();
        if arg_count < sig.min_args || arg_count > sig.max_args {
            return Err(format!(
                "signature mismatch for compiler intrinsic `{}` in `@compile`: expected {}..={} argument(s) returning `{}`, declared {} argument(s) returning `{}`",
                fn_name,
                sig.min_args,
                sig.max_args,
                sig.return_type,
                arg_count,
                return_type.as_str()
            ));
        }
        if !Self::intrinsic_return_matches(return_type, sig.return_type) {
            return Err(format!(
                "signature mismatch for compiler intrinsic `{}` in `@compile`: expected return type `{}`, declared `{}`",
                fn_name,
                sig.return_type,
                return_type.as_str()
            ));
        }
        Ok(())
    }

    fn intrinsic_return_matches(declared: &BaseType, expected: &str) -> bool {
        fn norm(s: &str) -> String {
            let s = s.trim().trim_end_matches('*').trim();
            let s = match s.find('<') {
                Some(idx) => &s[..idx],
                None => s,
            };
            let s = match s.rfind("::") {
                Some(idx) => s[idx + 2..].trim(),
                None => s,
            };
            s.to_lowercase()
        }
        let d = norm(&declared.as_str());
        let e = norm(expected);
        if d == e {
            return true;
        }
        let wildcard = |s: &str| matches!(s, "auto" | "unknown" | "t" | "generic" | "any");
        wildcard(&d) || wildcard(&e)
    }

    pub(crate) fn visit_compile_decl(&mut self, name: &str, decls: &[Decl]) -> Result<(), String> {
        if name.starts_with("@compile") {
            self.resolve_compile_intrinsics(decls)?;
        }
        for d in decls {
            let mut namespaced_d = d.clone();
            match &mut namespaced_d {
                Decl::FnDecl {
                    name: fn_name,
                    visibility,
                    ..
                } => {
                    *fn_name = format!("{}::{}", name, fn_name);
                    *visibility = Visibility::Public;
                }
                Decl::MacroDecl {
                    name: m_name,
                    visibility,
                    ..
                } => {
                    *m_name = format!("{}::{}", name, m_name);
                    *visibility = Visibility::Public;
                }
                _ => {}
            }
            self.visit_declaration(&namespaced_d)?;
            if let Decl::MacroDecl {
                name: ref m_name,
                params,
                body,
                visibility,
                ..
            } = namespaced_d
            {
                let prefix = format!("{}::", name);
                let short_name = m_name.replace(&prefix, "");
                let without_dollar = short_name.trim_start_matches('$').to_string();
                let aliases = vec![
                    format!("{}::{}", name, without_dollar),
                    short_name.clone(),
                    without_dollar.clone(),
                ];
                for alias in aliases {
                    if alias != *m_name {
                        self.macro_overloads
                            .entry(alias.clone())
                            .or_default()
                            .push((params.clone(), BaseType::Void, body.clone()));
                        let alias_info = SymbolInfo {
                            name: alias.clone(),
                            kind: SymbolKind::Macro {
                                params: params.clone(),
                                return_type: BaseType::Void,
                                body: body.clone(),
                            },
                            visibility: visibility.clone(),
                            dependencies: vec![],
                            is_used: false,
                            is_param: false,
                            is_uninitialized: false,
                            is_compilable: false,
                        };
                        let _ = self.current_env.borrow_mut().define(alias, alias_info);
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn visit_extern_fn_decl(
        &mut self,
        name: &str,
        params: &[Param],
        return_type: &BaseType,
        alias: &Option<String>,
    ) -> Result<(), String> {
        let sym_name = alias.as_ref().unwrap_or(&name.to_string()).clone();
        let info = SymbolInfo {
            name: sym_name.clone(),
            kind: SymbolKind::Function {
                return_type: return_type.clone(),
                params: params.to_vec(),
                generics: vec![],
                body: None,
            },
            visibility: Visibility::Public,
            dependencies: vec![],
            is_used: false,
            is_param: false,
            is_uninitialized: false,
            is_compilable: false,
        };
        self.current_env.borrow_mut().define(sym_name, info)?;
        Ok(())
    }

    pub(crate) fn visit_extern_block_decl(&mut self, decls: &[Decl]) -> Result<(), String> {
        for d in decls {
            self.visit_declaration(d)?;
        }
        Ok(())
    }
}
