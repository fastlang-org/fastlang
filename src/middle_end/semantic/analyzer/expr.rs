use super::*;
use crate::middle_end::interpreter::eval::strip_type_wrapper;

impl SemanticAnalyzer {
    fn is_struct_constructor_target(&self, type_name: &str) -> bool {
        let clean_name = type_name
            .trim_start_matches("blueprint::")
            .trim_start_matches("struct::")
            .split('<')
            .next()
            .unwrap_or(type_name);
        self.global_metadata
            .get(clean_name)
            .is_some_and(|metadata| matches!(metadata.ty, BaseType::Struct { .. }))
    }

    fn validate_constructor_call(
        &mut self,
        type_name: &str,
        arg_types: &[String],
    ) -> Result<bool, String> {
        if !self.is_struct_constructor_target(type_name) {
            return Ok(false);
        }
        let clean_name = type_name
            .trim_start_matches("blueprint::")
            .trim_start_matches("struct::")
            .split('<')
            .next()
            .unwrap_or(type_name);
        let short_name = clean_name.rsplit("::").next().unwrap_or(clean_name);
        let mut candidates = vec![clean_name.to_string(), short_name.to_string()];
        if clean_name != type_name {
            candidates.push(type_name.to_string());
        }
        let mut resolved_overload = None;
        let mut signatures = Vec::new();
        for candidate in &candidates {
            let key = format!("{}::init", candidate);
            if let Some(found) = self.fn_overloads.get(&key) {
                resolved_overload = Some(key);
                signatures = found.clone();
                break;
            }
        }
        if signatures.is_empty() {
            for candidate in &candidates {
                if let Some(method) = self
                    .current_env
                    .borrow()
                    .lookup_blueprint(candidate)
                    .and_then(|blueprint| {
                        if blueprint.constructor_overloads.is_empty() {
                            blueprint.methods.get("init").cloned().map(|method| {
                                vec![FnSignature {
                                    name: method.name,
                                    generics: method.generics,
                                    params: method.params,
                                    return_type: method.return_type,
                                    is_abstract: method.is_abstract,
                                }]
                            })
                        } else {
                            Some(blueprint.constructor_overloads.clone())
                        }
                    })
                {
                    let key = format!("{}::init", candidate);
                    signatures = method;
                    resolved_overload = Some(key);
                    break;
                }
                if let Some(method) = self.global_metadata.get(candidate) {
                    let key = format!("{}::init", candidate);
                    signatures = method
                        .constructor_overloads
                        .iter()
                        .map(|method| FnSignature {
                            name: key.clone(),
                            generics: method.generics.clone(),
                            params: method.params.clone(),
                            return_type: method.return_type.clone(),
                            is_abstract: false,
                        })
                        .collect();
                    if signatures.is_empty()
                        && let Some(method) = method.methods.get("init")
                    {
                        signatures.push(FnSignature {
                            name: key.clone(),
                            generics: method.generics.clone(),
                            params: method.params.clone(),
                            return_type: method.return_type.clone(),
                            is_abstract: false,
                        });
                    }
                    resolved_overload = Some(key);
                    break;
                }
            }
        }
        if signatures.is_empty()
            && let Some((key, found)) = self
                .fn_overloads
                .iter()
                .find(|(key, _)| key.ends_with(&format!("::{}::init", short_name)))
        {
            resolved_overload = Some(key.clone());
            signatures = found.clone();
        }

        if signatures.is_empty() {
            if arg_types.is_empty() {
                return Ok(false);
            }
            return Err(format!(
                "Semantic Error: Type '{}' has no matching constructor for {} argument(s).",
                type_name,
                arg_types.len()
            ));
        }

        for signature in &signatures {
            let variadic = signature
                .params
                .last()
                .is_some_and(|param| param.is_variadic);
            let required = signature
                .params
                .iter()
                .filter(|param| param.default_value.is_none() && !param.is_variadic)
                .count();
            if arg_types.len() < required || (!variadic && arg_types.len() > signature.params.len())
            {
                continue;
            }
            let matches = arg_types.iter().enumerate().all(|(index, actual)| {
                let Some(param) = signature
                    .params
                    .get(index)
                    .or_else(|| signature.params.last().filter(|param| param.is_variadic))
                else {
                    return false;
                };
                let expected = param.type_node.as_str();
                let string_compatible = actual == "str"
                    && matches!(expected.as_str(), "str" | "char[]" | "array<char>");
                matches!(param.type_node, BaseType::GenericParam(_))
                    || string_compatible
                    || self.types_are_compatible(&param.type_node.as_str(), actual)
            });
            if matches {
                let overload_name = resolved_overload
                    .clone()
                    .unwrap_or_else(|| format!("{}::init", clean_name));
                self.record_dependency(overload_name.clone());
                self.record_dependency(crate::middle_end::semantic::analyzer::decl::make_sig_key(
                    &overload_name,
                    &signature.params,
                ));
                return Ok(true);
            }
        }

        if arg_types.is_empty() {
            return Ok(false);
        }

        Err(format!(
            "Semantic Error: Type '{}' has no matching constructor for argument types ({}).",
            type_name,
            arg_types.join(", ")
        ))
    }

    fn current_type_short(&self) -> Option<String> {
        self.scope
            .current_type_name
            .as_deref()
            .map(|s| s.rsplit("::").next().unwrap_or(s).to_string())
    }

    fn is_derived_from(&self, derived: Option<&str>, ancestor: &str) -> bool {
        let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut queue: Vec<String> = derived.map(|d| vec![d.to_string()]).unwrap_or_default();
        while let Some(cur) = queue.pop() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            let mut parents: Vec<String> = Vec::new();
            if let Some(bp) = self.current_env.borrow().lookup_blueprint(&cur) {
                parents.extend(bp.parents.iter().cloned());
            }
            if let Some(p) = self.type_hierarchy.get(&cur) {
                parents.push(p.clone());
            }
            for p in parents {
                let pn = p.rsplit("::").next().unwrap_or(&p).to_string();
                if pn == ancestor {
                    return true;
                }
                queue.push(pn);
            }
        }
        false
    }

    fn check_member_visibility(
        &self,
        bp: &BlueprintData,
        bp_name: &str,
        property: &str,
    ) -> Result<(), String> {
        let owner = bp_name.rsplit("::").next().unwrap_or(bp_name);
        let current = self.current_type_short();
        let same_type = current.as_deref() == Some(owner);
        if bp.private_fields.contains(property) || bp.private_methods.contains(property) {
            if !same_type {
                return Err(format!(
                    "Semantic Error: Cannot access private member '{}' of '{}' outside its impl block.",
                    property, owner
                ));
            }
        } else if bp.protected_fields.contains(property) || bp.protected_methods.contains(property)
        {
            if !same_type && !self.is_derived_from(current.as_deref(), owner) {
                return Err(format!(
                    "Semantic Error: Cannot access protected member '{}' of '{}' outside its type hierarchy.",
                    property, owner
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn visit_expression(&mut self, expr: &Expr) -> Result<String, String> {
        match expr {
            Expr::LiteralInt(_) => Ok("int".to_string()),
            Expr::LiteralUInt(_) => Ok("uint".to_string()),
            Expr::LiteralFloat(_) => Ok("float".to_string()),
            Expr::LiteralString(_) => Ok("str".to_string()),
            // `#{...}` / `###{...}` produce first-class `TokenStream` values;
            // `str` contexts coerce via `.as_str()` / string emission.
            Expr::TokenStream(_) => Ok("blueprint::TokenStream".to_string()),
            Expr::LiteralChar(_) => Ok("char".to_string()),
            Expr::LiteralUChar(_) => Ok("uchar".to_string()),
            Expr::LiteralBool(_) => Ok("bool".to_string()),
            Expr::LiteralVoid => Ok("void".to_string()),
            Expr::LiteralUndefined => Ok("undefined".to_string()),
            Expr::Label(_) => Ok("str".to_string()),

            Expr::ArrayLiteral(elements) => {
                if elements.is_empty() {
                    return Ok("array<unknown>".to_string());
                }
                let mut element_type: Option<String> = None;
                for el in elements {
                    let inferred = if let Expr::Spread { operand: inner, .. } = el {
                        let inner_t = self.visit_expression(inner)?;
                        if inner_t.starts_with("array<") {
                            inner_t
                                .trim_start_matches("array<")
                                .trim_end_matches('>')
                                .to_string()
                        } else {
                            inner_t
                        }
                    } else {
                        self.visit_expression(el)?
                    };
                    match &element_type {
                        None => {
                            element_type = Some(inferred);
                        }
                        Some(prev) if prev == &inferred => {}
                        Some(_) => {
                            element_type = Some("unknown".to_string());
                            break;
                        }
                    }
                }
                Ok(format!(
                    "array<{}>",
                    element_type.unwrap_or_else(|| "unknown".to_string())
                ))
            }

            Expr::Spread { operand: inner, .. } => {
                let inner_t = self.visit_expression(inner)?;
                if inner_t.starts_with("array<") {
                    Ok(inner_t
                        .trim_start_matches("array<")
                        .trim_end_matches('>')
                        .to_string())
                } else {
                    Ok(inner_t)
                }
            }

            Expr::ObjectLiteral(stmts) => {
                let prev_in_struct = self.scope.in_struct;
                self.scope.in_struct = true;
                self.enter_scope();
                for s in stmts {
                    match s {
                        Stmt::ReassignStmt { value, .. } => {
                            self.visit_expression(value)?;
                        }
                        Stmt::Declaration(Decl::VarDecl { value, .. }) => {
                            self.visit_expression(value)?;
                        }
                        _ => {
                            self.visit_statement(s)?;
                        }
                    }
                }
                self.leave_scope();
                self.scope.in_struct = prev_in_struct;
                Ok("object".to_string())
            }

            Expr::Default(type_arg) => {
                if let Some(t) = type_arg {
                    Ok(t.as_str())
                } else {
                    Ok("default".to_string())
                }
            }

            Expr::Identifier(name) => {
                if matches!(
                    name.trim(),
                    "broken"
                        | "is_done"
                        | "yielded"
                        | "returned"
                        | "leaved"
                        | "continued"
                        | "has_break"
                        | "has_yield"
                        | "has_leave"
                        | "has_return"
                        | "has_call"
                        | "has_error"
                        | "compilable"
                        | "printable"
                        | "throwable"
                        | "shareable"
                ) {
                    return Ok("bool".to_string());
                }
                if matches!(
                    name.as_str(),
                    "bool"
                        | "int8"
                        | "int16"
                        | "int32"
                        | "int64"
                        | "int"
                        | "uint8"
                        | "uint16"
                        | "uint32"
                        | "uint64"
                        | "uint"
                        | "float32"
                        | "float64"
                        | "float"
                        | "char"
                        | "uchar"
                        | "str"
                        | "ustr"
                        | "byte"
                        | "int128"
                        | "uint128"
                        | "float128"
                        | "usize"
                        | "isize"
                        | "type"
                        | "void"
                ) {
                    return Ok(format!("type<{}>", name));
                }
                if self.memory.deleted_vars.contains(name) {
                    return Err(format!(
                        "Semantic Error: Cannot use variable '{}' because it has already been deleted.",
                        name
                    ));
                }
                self.record_dependency(name.clone());
                self.current_env.borrow_mut().mark_used(name);
                if let Some(info) = self.current_env.borrow().lookup(name) {
                    if info.is_uninitialized {
                        return Err(format!(
                            "Semantic Error: Variable '{}' is used before being initialized (undefined value).",
                            name
                        ));
                    }
                    return Ok(info.type_str());
                }
                if self.current_env.borrow().lookup_blueprint(name).is_some()
                    || self.global_metadata.contains_key(name)
                {
                    return Ok(format!("type<{}>", name));
                }
                if name.contains('<') && name.ends_with('>') {
                    let base_name = name.split('<').next().unwrap_or(name);
                    if self
                        .current_env
                        .borrow()
                        .lookup_blueprint(base_name)
                        .is_some()
                        || self.global_metadata.contains_key(base_name)
                        || matches!(base_name, "array")
                    {
                        return Ok(format!("type<{}>", name));
                    }
                }
                for (enum_name, meta) in &self.global_metadata {
                    if let Some(ref variants) = meta.variants {
                        if variants.iter().any(|v| v.name == *name) {
                            return Ok(enum_name.clone());
                        }
                    }
                }
                if let Some(enum_name) = self.current_env.borrow().lookup_enum_for_variant(name) {
                    return Ok(enum_name);
                }
                if let Some(ref type_name) = self.scope.current_type_name {
                    if let Some(bp) = self.current_env.borrow().lookup_blueprint(type_name) {
                        if let Some(field_type) = bp.fields.get(name) {
                            return Ok(field_type.as_str());
                        }
                    }
                    if let Some(meta) = self.global_metadata.get(type_name) {
                        if let Some(field_type) = meta.fields.get(name) {
                            return Ok(field_type.as_str());
                        }
                    }
                }

                if self.scope.in_struct {
                    return Ok("unknown".to_string());
                }

                Err(format!(
                    "Semantic Error: Identifier '{}' is not defined in this scope.",
                    name
                ))
            }

            Expr::NamespaceAccess {
                namespace,
                property,
            } => {
                if namespace.starts_with('@') {
                    if let Expr::Identifier(prop_name) = &**property {
                        if let Some(info) = self.current_env.borrow().lookup(prop_name) {
                            return Ok(info.type_str());
                        }
                    }
                    return Ok("unknown".to_string());
                }

                // Check environment tree for namespace
                if let Expr::Identifier(prop_name) = &**property {
                    let segments: Vec<&str> = namespace.split("::").collect();
                    if let Some(info) = self
                        .current_env
                        .borrow()
                        .lookup_qualified(&segments, prop_name)
                    {
                        return Ok(info.type_str());
                    }
                    if let Some(bp) = self
                        .current_env
                        .borrow()
                        .lookup_blueprint_qualified(&segments, prop_name)
                    {
                        return Ok(bp.name);
                    }
                }

                // Check global metadata first
                if let Some(metadata) = self.global_metadata.get(namespace) {
                    if let Expr::Identifier(prop_name) = &**property {
                        if let Some(t_node) = metadata.fields.get(prop_name) {
                            return Ok(t_node.as_str());
                        }
                    }
                }
                // Then check blueprints
                if let Some(bp) = self.current_env.borrow().lookup_blueprint(namespace) {
                    if let Expr::Identifier(prop_name) = &**property {
                        if let Some(field_type) = bp.fields.get(prop_name) {
                            return Ok(field_type.as_str());
                        }
                    }
                }
                // Check if namespace is a variable with namespace_access forwarding
                if let Expr::Identifier(prop_name) = &**property {
                    let env = self.current_env.borrow();
                    if let Some(info) = env.lookup(namespace) {
                        if let SymbolKind::Variable { type_node, .. } = &info.kind {
                            let obj_type = type_node.as_str();
                            if let Some(target_type) =
                                self.resolve_property_access_target_type(&obj_type)
                            {
                                let target_bp_opt = BaseType::from_str(&target_type)
                                    .blueprint_name()
                                    .map(|s| s.to_string())
                                    .or_else(|| Some(target_type.clone()));
                                if let Some(t_bp_name) = target_bp_opt {
                                    if let Some(t_bp) = env.lookup_blueprint(&t_bp_name) {
                                        if let Some(field_type) = t_bp.fields.get(prop_name) {
                                            return Ok(field_type.as_str());
                                        }
                                        if let Some(sig) = t_bp
                                            .methods
                                            .get(prop_name)
                                            .or_else(|| t_bp.handle_signatures.get(prop_name))
                                        {
                                            return Ok(sig.return_type.as_str());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Ok("unknown".to_string())
            }

            Expr::Call { callee, args, .. } | Expr::MacroCall { callee, args } => {
                if matches!(expr, Expr::Call { .. }) {
                    for arg in args {
                        if let Expr::Spread {
                            operand: inner,
                            line,
                            column,
                        } = arg
                        {
                            let spread_type = self.visit_expression(inner)?;
                            if !matches!(
                                BaseType::from_str(&spread_type),
                                BaseType::Array { .. } | BaseType::Str | BaseType::UStr
                            ) {
                                return Err(format!(
                                    "Semantic Error: cannot spread non-iterable value of type '{}' at line {}, column {}",
                                    spread_type, line, column
                                ));
                            }
                        }
                    }
                }
                let call_generics = if let Expr::Call { generics, .. } = expr {
                    generics.clone()
                } else {
                    Vec::new()
                };
                // Generic Macro lookup and overload-aware type checking
                let macro_name_candidates = match &**callee {
                    Expr::Identifier(fn_name) => {
                        let without_dollar = fn_name.trim_start_matches('$');
                        vec![
                            fn_name.clone(),
                            format!("${}", fn_name),
                            without_dollar.to_string(),
                        ]
                    }
                    Expr::NamespaceAccess {
                        namespace,
                        property,
                    } => {
                        let prop_str = if let Expr::Identifier(p) = &**property {
                            p.as_str()
                        } else {
                            ""
                        };
                        let clean_prop = prop_str.trim_start_matches('$');
                        vec![
                            format!("{}::{}", namespace, prop_str),
                            format!("{}::${}", namespace, prop_str),
                            format!("{}::{}", namespace, clean_prop),
                            prop_str.to_string(),
                            format!("${}", prop_str),
                            clean_prop.to_string(),
                        ]
                    }
                    _ => Vec::new(),
                };

                let mut resolved_overloads = Vec::new();
                let mut resolved_macro_name = String::new();

                for cand in &macro_name_candidates {
                    let resolved = self
                        .macro_aliases
                        .get(cand)
                        .map(String::as_str)
                        .unwrap_or(cand);
                    let lookup_keys = [cand.as_str(), resolved];
                    for key in &lookup_keys {
                        if let Some(overloads) = self.macro_overloads.get(*key) {
                            if !overloads.is_empty() {
                                resolved_overloads = overloads.clone();
                                resolved_macro_name = key.to_string();
                                break;
                            }
                        }
                        if let Some(info) = self.current_env.borrow().lookup(*key) {
                            if let SymbolKind::Macro {
                                params,
                                return_type,
                                body,
                            } = info.kind
                            {
                                resolved_overloads.push((params, return_type, body));
                                resolved_macro_name = key.to_string();
                                break;
                            }
                        }
                    }
                    if !resolved_overloads.is_empty() {
                        break;
                    }
                }

                if !resolved_overloads.is_empty() {
                    let mut arg_types = Vec::with_capacity(args.len());
                    for (i, a) in args.iter().enumerate() {
                        // `ident` params bind a caller-scope identifier name
                        // and `block` captures are spliced into the macro
                        // expansion after semantic analysis, so their contents
                        // may reference bindings introduced by the macro body
                        // itself (e.g. a `for` loop variable). Analyzing them
                        // here in the caller scope would produce false
                        // "not defined" errors, so treat them as opaque.
                        let is_opaque_arg = resolved_overloads.iter().any(|(params, _, _)| {
                            params
                                .get(i)
                                .map(|p| {
                                    matches!(p.type_node, BaseType::Identifier)
                                        || (matches!(p.type_node, BaseType::Block { .. })
                                            && matches!(
                                                a,
                                                Expr::BlockExpr { .. } | Expr::ObjectLiteral(_)
                                            ))
                                })
                                .unwrap_or(false)
                        });
                        if is_opaque_arg {
                            arg_types.push("unknown".to_string());
                        } else {
                            arg_types.push(self.visit_expression(a)?);
                        }
                    }

                    let mut matched_ret = None;
                    let mut count_mismatch_counts = Vec::new();
                    let mut type_mismatches = Vec::new();

                    for (params, return_type, _) in &resolved_overloads {
                        if params.len() != args.len() {
                            count_mismatch_counts.push(params.len());
                            continue;
                        }

                        let mut types_match = true;
                        for ((arg, arg_type), param) in
                            args.iter().zip(arg_types.iter()).zip(params.iter())
                        {
                            let param_type_str = param.type_node.as_str();
                            let is_block_arg = matches!(param.type_node, BaseType::Block { .. })
                                && matches!(arg, Expr::BlockExpr { .. } | Expr::ObjectLiteral(_));
                            // `ident` params bind a caller-scope identifier and
                            // generic params (K, V, ...) bind any captured type,
                            // so neither participates in rigid type checking.
                            let is_flexible_param = matches!(
                                param.type_node,
                                BaseType::Identifier | BaseType::GenericParam(_)
                            );
                            if !is_block_arg
                                && !is_flexible_param
                                && arg_type != "unknown"
                                && param_type_str != "unknown"
                                && !self.types_are_compatible(&param_type_str, arg_type)
                            {
                                type_mismatches.push((
                                    param.name.clone(),
                                    param_type_str,
                                    arg_type.clone(),
                                ));
                                types_match = false;
                                break;
                            }
                        }

                        if types_match {
                            matched_ret = Some(return_type.as_str());
                            break;
                        }
                    }

                    if matched_ret.is_some() {
                        // Macros do not have a rigid return type before expansion.
                        // The actual type check happens on the injected/folded AST.
                        return Ok("unknown".to_string());
                    }

                    if let Some((p_name, expected, got)) = type_mismatches.first() {
                        return Err(format!(
                            "Semantic Error: Macro '{}' parameter '{}' type mismatch. Expected '{}', got '{}'",
                            resolved_macro_name, p_name, expected, got
                        ));
                    }

                    if let Some(expected_len) = count_mismatch_counts.first() {
                        return Err(format!(
                            "Semantic Error: Macro '{}' expects {} arguments, but got {}.",
                            resolved_macro_name,
                            expected_len,
                            args.len()
                        ));
                    }

                    return Err(format!(
                        "Semantic Error: Macro '{}' has no matching overload for argument types ({}).",
                        resolved_macro_name,
                        arg_types.join(", ")
                    ));
                }

                if let Expr::PropertyAccess { object, property } = &**callee {
                    let obj_type = self.visit_expression(object)?;
                    if property == "default"
                        && (obj_type.starts_with("type<") || obj_type == "type")
                    {
                        for arg in args {
                            self.visit_expression(arg)?;
                        }
                        if obj_type.starts_with("type<") {
                            let inner = strip_type_wrapper(&obj_type).to_string();
                            return Ok(inner);
                        } else {
                            return Ok("unknown".to_string());
                        }
                    }
                    let unwrap_address = if obj_type.starts_with("address<") {
                        strip_wrapper(&obj_type, "address<").to_string()
                    } else if obj_type.ends_with('&') {
                        obj_type[..obj_type.len() - 1].trim().to_string()
                    } else {
                        obj_type.clone()
                    };
                    let normalized_type = if unwrap_address == "char[]" || unwrap_address == "str" {
                        "array<char>".to_string()
                    } else if unwrap_address == "uchar[]" || unwrap_address == "ustr" {
                        "array<uchar>".to_string()
                    } else if unwrap_address.ends_with("[]") {
                        format!("array<{}>", &unwrap_address[..unwrap_address.len() - 2])
                    } else {
                        unwrap_address
                    };

                    let (specialized_type_name, primary_type_name) =
                        if let Some(bp) = BaseType::from_str(&normalized_type).blueprint_name() {
                            (None, bp.to_string())
                        } else if let Some(idx) = normalized_type.find('<') {
                            let base = normalized_type[..idx].trim().to_string();
                            (Some(normalized_type.clone()), base)
                        } else {
                            (None, normalized_type.clone())
                        };

                    let type_name = primary_type_name.clone();

                    let has_handle = if let Some(spec_name) = &specialized_type_name {
                        if let Some(bp) = self.current_env.borrow().lookup_blueprint(spec_name) {
                            bp.handles.iter().any(|h| h.as_str() == property)
                        } else if let Some(meta) = self.global_metadata.get(spec_name) {
                            meta.handles.iter().any(|h| h.as_str() == property)
                        } else {
                            false
                        }
                    } else {
                        false
                    } || if let Some(bp) = self
                        .current_env
                        .borrow()
                        .lookup_blueprint(&primary_type_name)
                    {
                        bp.handles.iter().any(|h| h.as_str() == property)
                    } else if let Some(meta) = self.global_metadata.get(&primary_type_name) {
                        meta.handles.iter().any(|h| h.as_str() == property)
                    } else {
                        false
                    };

                    if has_handle || property == "display" {
                        return Err(format!(
                            "Semantic Error: Handle '{}' cannot be called directly as a method on target '{}'.",
                            property, type_name
                        ));
                    }

                    // Two-tier method lookup:
                    // 1. Check specialized type (e.g. array<char>)
                    // 2. Fall back to primary type (e.g. array)
                    let (chosen_bp_name, bp_method_info) = {
                        let env = self.current_env.borrow();
                        let mut res = None;
                        let mut name = primary_type_name.clone();
                        if let Some(spec_name) = &specialized_type_name {
                            if let Some(bp) = env.lookup_blueprint(spec_name) {
                                if let Some(sig) = bp
                                    .methods
                                    .get(property)
                                    .or_else(|| bp.handle_signatures.get(property))
                                {
                                    res = Some(sig.clone());
                                    name = spec_name.clone();
                                }
                            }
                        }
                        if res.is_none() {
                            if let Some(bp) = env.lookup_blueprint(&primary_type_name) {
                                if let Some(sig) = bp
                                    .methods
                                    .get(property)
                                    .or_else(|| bp.handle_signatures.get(property))
                                {
                                    res = Some(sig.clone());
                                    name = primary_type_name.clone();
                                }
                            }
                        }
                        (name, res)
                    };

                    if let Some(method_sig) = bp_method_info {
                        self.record_dependency(format!("{}::{}", chosen_bp_name, property));
                        self.record_dependency(property.clone());
                        self.record_dependency(chosen_bp_name.clone());
                        self.record_type_dependencies(&method_sig.return_type);
                        for p in &method_sig.params {
                            self.record_type_dependencies(&p.type_node);
                        }
                        for arg in args {
                            self.visit_expression(arg)?;
                        }
                        let ret_type = if let Some(start) = normalized_type.find('<') {
                            if let Some(end) = normalized_type.rfind('>') {
                                let inner = &normalized_type[start + 1..end];
                                let arg_types: Vec<BaseType> = inner
                                    .split(',')
                                    .map(|s| BaseType::from_str(s.trim()))
                                    .collect();
                                let mut gen_map = std::collections::HashMap::new();
                                let mut gen_names = Vec::new();
                                if let Some(bp) = self
                                    .current_env
                                    .borrow()
                                    .lookup_blueprint(&primary_type_name)
                                {
                                    if !bp.generics.is_empty() {
                                        gen_names = bp.generics.clone();
                                    }
                                }
                                if gen_names.is_empty() {
                                    if let Some(meta) = self.global_metadata.get(&primary_type_name)
                                    {
                                        gen_names = meta.ty.extract_generic_params();
                                    }
                                }
                                for (idx, g_name) in gen_names.iter().enumerate() {
                                    if idx < arg_types.len() {
                                        gen_map.insert(g_name.clone(), arg_types[idx].clone());
                                    }
                                }
                                method_sig.return_type.substitute_generics(&gen_map)
                            } else {
                                method_sig.return_type.clone()
                            }
                        } else {
                            method_sig.return_type.clone()
                        };
                        return Ok(ret_type.as_str());
                    }

                    let (_chosen_meta_name, method_deps_and_ret) = {
                        let find_in_meta = |t_name: &str| {
                            if let Some(meta) = self.global_metadata.get(t_name) {
                                if let Some(fn_type) = meta
                                    .methods
                                    .get(property)
                                    .or_else(|| meta.handle_signatures.get(property))
                                {
                                    let mut deps = vec![
                                        format!("{}::{}", t_name, property),
                                        property.clone(),
                                        t_name.to_string(),
                                    ];
                                    fn_type.return_type.collect_type_dependencies(&mut deps);
                                    for p in &fn_type.params {
                                        p.type_node.collect_type_dependencies(&mut deps);
                                    }
                                    Some((deps, fn_type.return_type.clone()))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        };

                        let mut res = None;
                        let mut name = primary_type_name.clone();
                        if let Some(spec_name) = &specialized_type_name {
                            if let Some(found) = find_in_meta(spec_name) {
                                res = Some(found);
                                name = spec_name.clone();
                            }
                        }
                        if res.is_none() {
                            if let Some(found) = find_in_meta(&primary_type_name) {
                                res = Some(found);
                                name = primary_type_name.clone();
                            }
                        }
                        (name, res)
                    };

                    if let Some((deps, return_type)) = method_deps_and_ret {
                        for dep in deps {
                            self.record_dependency(dep);
                        }
                        for arg in args {
                            self.visit_expression(arg)?;
                        }
                        let ret_type = if let Some(start) = normalized_type.find('<') {
                            if let Some(end) = normalized_type.rfind('>') {
                                let inner = &normalized_type[start + 1..end];
                                let arg_types: Vec<BaseType> = inner
                                    .split(',')
                                    .map(|s| BaseType::from_str(s.trim()))
                                    .collect();
                                let mut gen_map = std::collections::HashMap::new();
                                let mut gen_names = Vec::new();
                                if let Some(bp) = self
                                    .current_env
                                    .borrow()
                                    .lookup_blueprint(&primary_type_name)
                                {
                                    if !bp.generics.is_empty() {
                                        gen_names = bp.generics.clone();
                                    }
                                }
                                if gen_names.is_empty() {
                                    if let Some(meta) = self.global_metadata.get(&primary_type_name)
                                    {
                                        gen_names = meta.ty.extract_generic_params();
                                    }
                                }
                                for (idx, g_name) in gen_names.iter().enumerate() {
                                    if idx < arg_types.len() {
                                        gen_map.insert(g_name.clone(), arg_types[idx].clone());
                                    }
                                }
                                return_type.substitute_generics(&gen_map)
                            } else {
                                return_type
                            }
                        } else if return_type == BaseType::Auto && property == "call" {
                            if let Some(start) = obj_type.find('<') {
                                if let Some(end) = obj_type.rfind('>') {
                                    let inner_ty_str = &obj_type[start + 1..end];
                                    let inner_bt = BaseType::from_str(inner_ty_str);
                                    match inner_bt {
                                        BaseType::Fn { return_type, .. }
                                        | BaseType::Lambda { return_type, .. }
                                        | BaseType::Method { return_type, .. }
                                        | BaseType::Function { return_type, .. } => *return_type,
                                        _ => return_type,
                                    }
                                } else {
                                    return_type
                                }
                            } else {
                                return_type
                            }
                        } else {
                            return_type
                        };
                        return Ok(ret_type.as_str());
                    }
                    if property == "as_str" && args.is_empty() {
                        return Ok("array<char>".to_string());
                    }
                    if property == "select" {
                        for arg in args {
                            self.visit_expression(arg)?;
                        }
                        return Ok("array<str>".to_string());
                    }
                    if property == "insert" {
                        for arg in args {
                            self.visit_expression(arg)?;
                        }
                        return Ok("str".to_string());
                    }
                    if property == "get_content" {
                        return Ok("str".to_string());
                    }
                    if property == "type" && args.is_empty() {
                        return Ok("str".to_string());
                    }

                    // Forward method call via `property_access` handle if defined on wrapper
                    if let Some(target_type) = self.resolve_property_access_target_type(&obj_type) {
                        let target_bp_opt = BaseType::from_str(&target_type)
                            .blueprint_name()
                            .map(|s| s.to_string())
                            .or_else(|| Some(target_type.clone()));
                        if let Some(t_bp_name) = target_bp_opt {
                            let mut found_ret: Option<(String, Vec<String>)> = None;
                            if let Some(t_bp) =
                                self.current_env.borrow().lookup_blueprint(&t_bp_name)
                            {
                                if let Some(sig) = t_bp.methods.get(property) {
                                    let mut deps = vec![
                                        format!("{}::{}", t_bp_name, property),
                                        property.clone(),
                                        t_bp_name.clone(),
                                    ];
                                    sig.return_type.collect_type_dependencies(&mut deps);
                                    for p in &sig.params {
                                        p.type_node.collect_type_dependencies(&mut deps);
                                    }
                                    found_ret = Some((sig.return_type.as_str(), deps));
                                }
                            }
                            if found_ret.is_none() {
                                if let Some(t_meta) = self.global_metadata.get(&t_bp_name) {
                                    if let Some(fn_type) = t_meta.methods.get(property) {
                                        let mut deps = vec![
                                            format!("{}::{}", t_bp_name, property),
                                            property.clone(),
                                            t_bp_name.clone(),
                                        ];
                                        fn_type.return_type.collect_type_dependencies(&mut deps);
                                        for p in &fn_type.params {
                                            p.type_node.collect_type_dependencies(&mut deps);
                                        }
                                        found_ret = Some((fn_type.return_type.as_str(), deps));
                                    }
                                }
                            }
                            if let Some((ret_str, deps)) = found_ret {
                                for dep in deps {
                                    self.record_dependency(dep);
                                }
                                for arg in args {
                                    self.visit_expression(arg)?;
                                }
                                return Ok(ret_str);
                            }
                        }
                    }

                    // --- Uniform Function Call Syntax (UFCS) Fallback ---
                    // If the method was not found on `object`'s type, check if `property` is a free function
                    // whose first parameter accepts `object`.
                    let mut ufcs_arg_types = vec![obj_type.clone()];
                    for arg in args {
                        ufcs_arg_types.push(self.visit_expression(arg)?);
                    }

                    if let Some(sigs) = self.fn_overloads.get(property).cloned() {
                        let mut best_match: Option<String> = None;
                        // Pass 1: Concrete matching
                        for sig in &sigs {
                            let is_variadic =
                                sig.params.last().map(|p| p.is_variadic).unwrap_or(false);
                            let min_args = sig
                                .params
                                .iter()
                                .take_while(|p| p.default_value.is_none() && !p.is_variadic)
                                .count();
                            let max_args = if is_variadic {
                                usize::MAX
                            } else {
                                sig.params.len()
                            };
                            if ufcs_arg_types.len() >= min_args && ufcs_arg_types.len() <= max_args
                            {
                                let get_param = |idx: usize| -> &Param {
                                    if idx < sig.params.len() {
                                        &sig.params[idx]
                                    } else {
                                        sig.params.last().unwrap()
                                    }
                                };
                                let has_generic = (0..ufcs_arg_types.len()).any(|i| {
                                    matches!(get_param(i).type_node, BaseType::GenericParam(_))
                                });
                                if !has_generic {
                                    let matches = (0..ufcs_arg_types.len()).all(|i| {
                                        let p = get_param(i);
                                        let a_ty = &ufcs_arg_types[i];
                                        self.types_are_compatible(&p.type_node.as_str(), a_ty)
                                    });
                                    if matches {
                                        let sig_key = crate::middle_end::semantic::analyzer::decl::make_sig_key(property, &sig.params);
                                        self.record_dependency(sig_key);
                                        self.record_dependency(property.clone());
                                        self.record_type_dependencies(&sig.return_type);
                                        for p in &sig.params {
                                            self.record_type_dependencies(&p.type_node);
                                        }
                                        best_match = Some(sig.return_type.as_str());
                                        break;
                                    }
                                }
                            }
                        }

                        // Pass 2: Generic matching
                        if best_match.is_none() {
                            for sig in &sigs {
                                let is_variadic =
                                    sig.params.last().map(|p| p.is_variadic).unwrap_or(false);
                                let min_args = sig
                                    .params
                                    .iter()
                                    .take_while(|p| p.default_value.is_none() && !p.is_variadic)
                                    .count();
                                let max_args = if is_variadic {
                                    usize::MAX
                                } else {
                                    sig.params.len()
                                };
                                if ufcs_arg_types.len() >= min_args
                                    && ufcs_arg_types.len() <= max_args
                                {
                                    let get_param = |idx: usize| -> &Param {
                                        if idx < sig.params.len() {
                                            &sig.params[idx]
                                        } else {
                                            sig.params.last().unwrap()
                                        }
                                    };
                                    let mut gen_bindings: std::collections::HashMap<
                                        String,
                                        String,
                                    > = std::collections::HashMap::new();
                                    let mut matches = true;
                                    for (i, a_ty) in ufcs_arg_types.iter().enumerate() {
                                        let p = get_param(i);
                                        if let BaseType::GenericParam(g_name) = &p.type_node {
                                            if !g_name.starts_with("...") {
                                                if let Some(existing) = gen_bindings.get(g_name) {
                                                    if !self.types_are_compatible(existing, a_ty) {
                                                        matches = false;
                                                        break;
                                                    }
                                                } else {
                                                    gen_bindings
                                                        .insert(g_name.clone(), a_ty.clone());
                                                }
                                            }
                                        } else if !self
                                            .types_are_compatible(&p.type_node.as_str(), a_ty)
                                        {
                                            matches = false;
                                            break;
                                        }
                                    }
                                    if matches {
                                        let sig_key = crate::middle_end::semantic::analyzer::decl::make_sig_key(property, &sig.params);
                                        self.record_dependency(sig_key);
                                        self.record_dependency(property.clone());
                                        self.record_type_dependencies(&sig.return_type);
                                        for p in &sig.params {
                                            self.record_type_dependencies(&p.type_node);
                                        }
                                        let generic_map = resolve_call_generics(
                                            &sig.generics,
                                            &sig.params,
                                            &call_generics,
                                            &ufcs_arg_types,
                                            &self
                                                .fn_generic_defaults
                                                .get(property)
                                                .cloned()
                                                .unwrap_or_default(),
                                        );
                                        let resolved_ret =
                                            sig.return_type.substitute_generics(&generic_map);
                                        best_match = Some(resolved_ret.as_str());
                                        break;
                                    }
                                }
                            }
                        }

                        if let Some(ret) = best_match {
                            return Ok(ret);
                        }
                    }

                    let env_fn_info = self.current_env.borrow().lookup(property).and_then(|info| {
                        if let SymbolKind::Variable { type_node, .. } = &info.kind {
                            match type_node {
                                BaseType::Fn {
                                    params,
                                    return_type,
                                    ..
                                }
                                | BaseType::Function {
                                    params,
                                    return_type,
                                    ..
                                } => Some((params.clone(), return_type.clone())),
                                _ => None,
                            }
                        } else {
                            None
                        }
                    });
                    if let Some((params, return_type)) = env_fn_info {
                        if params.len() == ufcs_arg_types.len() {
                            let matches = (0..ufcs_arg_types.len()).all(|i| {
                                self.types_are_compatible(&params[i].as_str(), &ufcs_arg_types[i])
                            });
                            if matches {
                                self.record_dependency(property.clone());
                                return Ok(return_type.as_str());
                            }
                        }
                    }
                }
                let mut arg_types = Vec::new();
                for arg in args {
                    arg_types.push(self.visit_expression(arg)?);
                }

                let mut ret_type_from_ns = None;
                let name_opt: Option<String> = match &**callee {
                    Expr::Identifier(name) => Some(name.clone()),
                    Expr::NamespaceAccess {
                        namespace,
                        property,
                    } => {
                        if let Expr::Identifier(prop_name) = &**property {
                            let qualified = format!("{}::{}", namespace, prop_name);
                            let segments: Vec<&str> = namespace.split("::").collect();
                            let dollar_prop = format!("${}", prop_name);
                            let dollar_qualified = format!("{}::${}", namespace, prop_name);
                            let (found_ret, should_rec) = {
                                let env = self.current_env.borrow();
                                if let Some(info) = env
                                    .lookup_qualified(&segments, prop_name)
                                    .or_else(|| env.lookup_qualified(&segments, &dollar_prop))
                                {
                                    (info.type_node().map(|ret| ret.as_str()), false)
                                } else if env.lookup(&qualified).is_some()
                                    || env.lookup(&dollar_qualified).is_some()
                                {
                                    (None, false)
                                } else if let Some(bp) = env.lookup_blueprint(namespace) {
                                    if let Some(sig) = bp
                                        .methods
                                        .get(prop_name)
                                        .or_else(|| bp.methods.get(&dollar_prop))
                                        .or_else(|| bp.handle_signatures.get(prop_name))
                                    {
                                        (Some(sig.return_type.as_str()), true)
                                    } else {
                                        (None, false)
                                    }
                                } else if let Some(sigs) = self.fn_overloads.get(prop_name).or_else(|| {
                                    self.fn_overloads.iter().find_map(|(key, sigs)| {
                                        (key.rsplit("::").next() == Some(prop_name))
                                            .then_some(sigs)
                                    })
                                }) {
                                    // A public import may re-export a
                                    // function from a deeper module without
                                    // preserving that module's namespace in
                                    // the importing environment.  Accept the
                                    // qualified spelling when the exported
                                    // local function is available; backend
                                    // lowering still resolves the actual
                                    // declaration later.
                                    (sigs.first().map(|sig| sig.return_type.as_str()), false)
                                } else {
                                    (None, false)
                                }
                            };
                            if let Some(ret) = found_ret {
                                if should_rec {
                                    let key = format!("{}::{}", namespace, prop_name);
                                    if self.instance_methods.contains(&key) {
                                        return Err(format!(
                                            "Semantic Error: '{}' is an instance method of '{}'; call it on an instance instead of '{}::{}()'",
                                            prop_name, namespace, namespace, prop_name
                                        ));
                                    }
                                    self.record_dependency(namespace.to_string());
                                    self.record_dependency(qualified.clone());
                                }
                                ret_type_from_ns = Some(ret);
                                Some(qualified)
                            } else {
                                let sig_ret =
                                    self.global_metadata.get(namespace).and_then(|meta| {
                                        meta.methods
                                            .get(prop_name)
                                            .or_else(|| meta.methods.get(&dollar_prop))
                                            .or_else(|| meta.handle_signatures.get(prop_name))
                                            .map(|sig| sig.return_type.as_str())
                                    });
                                if let Some(ret_str) = sig_ret {
                                    let key = format!("{}::{}", namespace, prop_name);
                                    if self.instance_methods.contains(&key) {
                                        return Err(format!(
                                            "Semantic Error: '{}' is an instance method of '{}'; call it on an instance instead of '{}::{}()'",
                                            prop_name, namespace, namespace, prop_name
                                        ));
                                    }
                                    self.record_dependency(namespace.to_string());
                                    self.record_dependency(qualified.clone());
                                    ret_type_from_ns = Some(ret_str);
                                    Some(prop_name.clone())
                                } else {
                                    Some(qualified)
                                }
                            }
                        } else {
                            None
                        }
                    }
                    _ => None,
                };

                if let Some(ret) = ret_type_from_ns {
                    return Ok(ret);
                }

                if let Some(ref name) = name_opt {
                    self.record_dependency(name.clone());
                    self.current_env.borrow_mut().mark_used(name);
                    if let Some(info) = self.current_env.borrow().lookup(name) {
                        if let SymbolKind::Variable { type_node, .. } = &info.kind {
                            let base_str = type_node.as_str();
                            if base_str == "type" || base_str.starts_with("type<") {
                                return Ok(name.clone());
                            }
                            match type_node {
                                BaseType::Fn { return_type, .. }
                                | BaseType::Lambda { return_type, .. }
                                | BaseType::Method { return_type, .. }
                                | BaseType::Function { return_type, .. } => {
                                    return Ok(return_type.as_str());
                                }
                                _ => {}
                            }
                            let base_clean = base_str
                                .trim()
                                .trim_end_matches('*')
                                .trim_end_matches('&')
                                .trim();
                            let bp_name = base_clean.split('<').next().unwrap_or(base_clean).trim();
                            let env = self.current_env.borrow();
                            if let Some(bp) = env.lookup_blueprint(bp_name) {
                                if let Some(sig) = bp.handle_signatures.get("call") {
                                    if sig.return_type == BaseType::Auto {
                                        if let Some(start) = base_clean.find('<') {
                                            if let Some(end) = base_clean.rfind('>') {
                                                let inner_ty_str = &base_clean[start + 1..end];
                                                let inner_bt = BaseType::from_str(inner_ty_str);
                                                match inner_bt {
                                                    BaseType::Fn { return_type, .. }
                                                    | BaseType::Lambda { return_type, .. }
                                                    | BaseType::Method { return_type, .. }
                                                    | BaseType::Function { return_type, .. } => {
                                                        return Ok(return_type.as_str());
                                                    }
                                                    _ => {}
                                                }
                                            }
                                        }
                                        return Ok("auto".to_string());
                                    } else {
                                        return Ok(sig.return_type.as_str());
                                    }
                                }
                            }
                        }
                    }
                    if name.starts_with("@sys::") {
                        let member = name.strip_prefix("@sys::").unwrap();
                        match member {
                            "alloc" => return Ok("auto".to_string()),
                            "free" | "exit" => return Ok("void".to_string()),
                            "open" | "close" => return Ok("int32".to_string()),
                            "read" | "write" => return Ok("usize".to_string()),
                            _ => return Ok("auto".to_string()),
                        }
                    }
                    if name.starts_with("@c::") || name.starts_with("@cpp::") {
                        return Ok("auto".to_string());
                    }
                    if name.starts_with("@compile::") {
                        let member = name
                            .strip_prefix("@compile::")
                            .unwrap_or(name)
                            .trim_start_matches('$');
                        if let Some(intrinsic) =
                            crate::middle_end::interpreter::intrinsics::CompilerIntrinsics::find_compile_member(member)
                        {
                            match intrinsic.name {
                                "typeof" => {
                                    let arg_t = if let Some(t) = arg_types.first() {
                                        t.clone()
                                    } else {
                                        "unknown".to_string()
                                    };
                                    return Ok(format!("type<{}>", arg_t));
                                }
                                "sizeof" => return Ok("uint32".to_string()),
                                "rand" => {
                                    let target_t = call_generics
                                        .first()
                                        .map(|t| t.as_str())
                                        .unwrap_or_else(|| {
                                            arg_types
                                                .first()
                                                .cloned()
                                                .unwrap_or_else(|| "int32".to_string())
                                        });
                                    return Ok(target_t);
                                }
                                "print" | "throw" | "write" => return Ok("void".to_string()),
                                "open" | "toml" | "get_toml" => return Ok("str".to_string()),
                                "create_ident" => return Ok("ident".to_string()),
                                "time" => return Ok("Time".to_string()),
                                "cast" => {
                                    let target_t = call_generics
                                        .first()
                                        .map(|t| t.as_str())
                                        .unwrap_or_else(|| "void".to_string());
                                    return Ok(target_t);
                                }
                                "access" => {
                                    if args.len() >= 2 {
                                        let target_type = &arg_types[0];
                                        let prop_name = match &args[1] {
                                            Expr::LiteralString(s) => s.clone(),
                                            Expr::Identifier(id) => id.clone(),
                                            Expr::PropertyAccess { property, .. } => property.clone(),
                                            _ => "".to_string(),
                                        };
                                        let mut clean_target = target_type.trim();
                                        for prefix in &["type<"] {
                                            if clean_target.starts_with(prefix) && clean_target.ends_with('>') {
                                                clean_target = &clean_target[prefix.len()..clean_target.len() - 1];
                                            }
                                        }
                                        let clean_bp = clean_target.trim_end_matches('*').trim_end_matches('&').trim();
                                        let env = self.current_env.borrow();
                                        if let Some(bp) = env.lookup_blueprint(clean_bp) {
                                            if !prop_name.is_empty() && prop_name != "prop" {
                                                if let Some(field_t) = bp.fields.get(&prop_name) {
                                                    return Ok(format!("{}*", field_t.as_str()));
                                                }
                                                if let Some(sig) = bp.methods.get(&prop_name).or_else(|| bp.handle_signatures.get(&prop_name)) {
                                                    return Ok(format!("{}*", sig.return_type.as_str()));
                                                }
                                                return Err(format!("Semantic Error: Member '{}' not found on type '{}'", prop_name, clean_bp));
                                            }
                                        }
                                    }
                                    return Ok("unknown*".to_string());
                                }
                                _ => {}
                            }
                        }

                        if let Some(info) = self.current_env.borrow().lookup(name) {
                            if let SymbolKind::Function {
                                params,
                                return_type,
                                generics: fn_generics,
                                body: _,
                            } = &info.kind
                            {
                                let generic_map = resolve_call_generics(
                                    fn_generics,
                                    params,
                                    &call_generics,
                                    &arg_types,
                                    &self
                                        .fn_generic_defaults
                                        .get(name)
                                        .cloned()
                                        .unwrap_or_default(),
                                );
                                let resolved_ret = return_type.substitute_generics(&generic_map);

                                return Ok(resolved_ret.as_str());
                            }
                        }
                    }
                    if let Some(intrinsic) =
                        crate::middle_end::interpreter::intrinsics::CompilerIntrinsics::find_compile_member(name)
                    {
                        match intrinsic.name {
                            "typeof" => {
                                let arg_t = if let Some(t) = arg_types.first() {
                                    t.clone()
                                } else {
                                    "unknown".to_string()
                                };
                                return Ok(format!("type<{}>", arg_t));
                            }
                            "sizeof" => return Ok("uint32".to_string()),
                            "rand" => {
                                let target_t = call_generics
                                    .first()
                                    .map(|t| t.as_str())
                                    .unwrap_or_else(|| {
                                        arg_types
                                            .first()
                                            .cloned()
                                            .unwrap_or_else(|| "int32".to_string())
                                    });
                                return Ok(target_t);
                            }
                            _ => {}
                        }
                    }

                    if self.is_struct_constructor_target(name) {
                        self.validate_constructor_call(name, &arg_types)?;
                        self.record_dependency(format!("{}::init", name));
                        return Ok(name.clone());
                    }

                    let bp_call = if let Some(bp) = self.current_env.borrow().lookup_blueprint(name)
                    {
                        bp.handle_signatures
                            .get("call")
                            .map(|s| s.return_type.as_str())
                    } else {
                        None
                    };
                    if let Some(ret) = bp_call {
                        return Ok(ret);
                    }

                    if let Some(meta) = self.global_metadata.get(name) {
                        if let Some(call_sig) = meta.handle_signatures.get("call") {
                            return Ok(call_sig.return_type.as_str());
                        }
                    }
                    let lookup_name = self
                        .fn_aliases
                        .get(name)
                        .map(|s| s.as_str())
                        .unwrap_or(name);
                    let sigs_opt = self
                        .fn_overloads
                        .get(name)
                        .cloned()
                        .or_else(|| self.fn_overloads.get(lookup_name).cloned())
                        .or_else(|| {
                            name.rsplit_once("::").and_then(|(_, local)| {
                                self.fn_overloads.get(local).cloned().or_else(|| {
                                    self.fn_overloads.iter().find_map(|(key, sigs)| {
                                        (key.rsplit("::").next() == Some(local))
                                            .then_some(sigs.clone())
                                    })
                                })
                            })
                        });
                    if let Some(sigs) = sigs_opt {
                        let mut best_match = None;
                        // Pass 1: Prioritize exact concrete overloads
                        for sig in &sigs {
                            let is_variadic =
                                sig.params.last().map(|p| p.is_variadic).unwrap_or(false);
                            let min_args = sig
                                .params
                                .iter()
                                .take_while(|p| p.default_value.is_none() && !p.is_variadic)
                                .count();
                            let max_args = if is_variadic {
                                usize::MAX
                            } else {
                                sig.params.len()
                            };
                            if arg_types.len() >= min_args && arg_types.len() <= max_args {
                                let get_param = |idx: usize| -> &Param {
                                    if idx < sig.params.len() {
                                        &sig.params[idx]
                                    } else {
                                        sig.params.last().unwrap()
                                    }
                                };
                                let has_generic = (0..arg_types.len()).any(|i| {
                                    matches!(get_param(i).type_node, BaseType::GenericParam(_))
                                });
                                if !has_generic {
                                    let matches = (0..arg_types.len()).all(|i| {
                                        let p = get_param(i);
                                        let a_ty = &arg_types[i];
                                        self.types_are_compatible(&p.type_node.as_str(), a_ty)
                                    });
                                    if matches {
                                        let sig_key = crate::middle_end::semantic::analyzer::decl::make_sig_key(name, &sig.params);
                                        self.record_dependency(sig_key);
                                        best_match = Some(sig.return_type.as_str());
                                        break;
                                    }
                                }
                            }
                        }

                        // Pass 2: Generic fallback/catch-all overloads
                        if best_match.is_none() {
                            for sig in &sigs {
                                let is_variadic =
                                    sig.params.last().map(|p| p.is_variadic).unwrap_or(false);
                                let min_args = sig
                                    .params
                                    .iter()
                                    .take_while(|p| p.default_value.is_none() && !p.is_variadic)
                                    .count();
                                let max_args = if is_variadic {
                                    usize::MAX
                                } else {
                                    sig.params.len()
                                };
                                if arg_types.len() >= min_args && arg_types.len() <= max_args {
                                    let get_param = |idx: usize| -> &Param {
                                        if idx < sig.params.len() {
                                            &sig.params[idx]
                                        } else {
                                            sig.params.last().unwrap()
                                        }
                                    };
                                    let mut gen_bindings: std::collections::HashMap<
                                        String,
                                        String,
                                    > = std::collections::HashMap::new();
                                    let mut matches = true;
                                    for (i, a_ty) in arg_types.iter().enumerate() {
                                        let p = get_param(i);
                                        if let BaseType::GenericParam(g_name) = &p.type_node {
                                            if g_name.starts_with("...") {
                                                // Heterogeneous variadic pack: accepts any type!
                                            } else {
                                                // Homogeneous single-type generic:
                                                if let Some(existing) = gen_bindings.get(g_name) {
                                                    if !self.types_are_compatible(existing, a_ty) {
                                                        matches = false;
                                                        break;
                                                    }
                                                } else {
                                                    gen_bindings
                                                        .insert(g_name.clone(), a_ty.clone());
                                                }
                                            }
                                        } else if !self
                                            .types_are_compatible(&p.type_node.as_str(), a_ty)
                                        {
                                            matches = false;
                                            break;
                                        }
                                    }
                                    if matches {
                                        let sig_key = crate::middle_end::semantic::analyzer::decl::make_sig_key(name, &sig.params);
                                        self.record_dependency(sig_key);
                                        let generic_map = resolve_call_generics(
                                            &sig.generics,
                                            &sig.params,
                                            &call_generics,
                                            &arg_types,
                                            &self
                                                .fn_generic_defaults
                                                .get(name)
                                                .cloned()
                                                .unwrap_or_default(),
                                        );
                                        let resolved_ret =
                                            sig.return_type.substitute_generics(&generic_map);
                                        if let BaseType::GenericParam(ret_g) = &resolved_ret {
                                            if let Some(inferred_ret) = gen_bindings.get(ret_g) {
                                                best_match = Some(inferred_ret.clone());
                                                break;
                                            }
                                        }
                                        best_match = Some(resolved_ret.as_str());
                                        break;
                                    }
                                }
                            }
                        }

                        if let Some(ret) = best_match {
                            return Ok(ret);
                        }
                        if let Some(last) = sigs.last() {
                            return Ok(last.return_type.as_str());
                        }
                    }

                    if let Some(info) = self.current_env.borrow().lookup(name) {
                        if let SymbolKind::Function {
                            return_type,
                            generics: fn_generics,
                            params,
                            ..
                        } = &info.kind
                        {
                            let generic_map = resolve_call_generics(
                                fn_generics,
                                params,
                                &call_generics,
                                &arg_types,
                                &self
                                    .fn_generic_defaults
                                    .get(name)
                                    .cloned()
                                    .unwrap_or_default(),
                            );
                            let resolved_ret = return_type.substitute_generics(&generic_map);
                            return Ok(resolved_ret.as_str());
                        }
                    }
                    if crate::middle_end::interpreter::intrinsics::CompilerIntrinsics::is_compile_member(name) {
                        return Ok("void".to_string());
                    }
                    if name != "Some" && self.current_env.borrow().lookup(name).is_none() {
                        let entity = if (name.starts_with('@') && !name.contains("::"))
                            || name.starts_with('$')
                        {
                            "Macro"
                        } else {
                            "Function"
                        };
                        return Err(format!(
                            "Semantic Error: {} '{}' is not defined in this scope.",
                            entity, name
                        ));
                    }
                } else if let Expr::Lambda { return_type, .. } = &**callee {
                    if let Some(rt) = return_type {
                        return Ok(rt.as_str());
                    } else {
                        return Ok("void".to_string());
                    }
                } else if let Expr::IndexAccess { object, indices } = &**callee {
                    if let Expr::Identifier(name) = &**object {
                        if let Some(meta) = self.global_metadata.get(name) {
                            if matches!(meta.ty, BaseType::Enum { .. }) {
                                for arg in args {
                                    self.visit_expression(arg)?;
                                }
                                for idx in indices {
                                    self.visit_expression(idx)?;
                                }
                                return Ok(name.clone());
                            }
                        }
                    }
                }
                Ok("unknown".to_string())
            }

            Expr::This => {
                if !self.scope.is_member_context() {
                    return Err(
                        "Semantic Error: Cannot use 'this' outside a struct or impl".to_string()
                    );
                }
                Ok(self
                    .scope
                    .current_type_name
                    .clone()
                    .unwrap_or_else(|| "object".to_string()))
            }

            Expr::Global => Ok("object".to_string()),

            Expr::Super => {
                if !self.scope.in_struct {
                    return Err("Semantic Error: Cannot use 'super' outside a struct".to_string());
                }
                Ok("object".to_string())
            }

            Expr::ArrayAllocate {
                type_node,
                size,
                length,
            } => {
                self.visit_expression(size)?;
                if let Some(l) = length {
                    self.visit_expression(l)?;
                }
                Ok(format!("array<{}>", type_node.as_str()))
            }

            Expr::BinaryOp {
                left,
                operator,
                right,
            } => {
                let left_type = self.visit_expression(left)?;
                if operator == "->" || operator == "=>" {
                    let handle_name = if operator == "->" {
                        "arrow"
                    } else {
                        "fat_arrow"
                    };
                    self.record_dependency(format!("{}::{}", left_type, handle_name));
                    let prop_name_opt = match &**right {
                        Expr::Identifier(prop_name) => Some(prop_name.as_str()),
                        Expr::Call { callee, .. } => {
                            if let Expr::Identifier(prop_name) = &**callee {
                                Some(prop_name.as_str())
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };
                    if let Some(prop_name) = prop_name_opt {
                        if let Some(target_type) =
                            self.resolve_property_access_target_type(&left_type)
                        {
                            let target_bp_opt = BaseType::from_str(&target_type)
                                .blueprint_name()
                                .map(|s| s.to_string())
                                .or_else(|| Some(target_type.clone()));
                            if let Some(t_bp_name) = target_bp_opt {
                                if let Some(t_bp) =
                                    self.current_env.borrow().lookup_blueprint(&t_bp_name)
                                {
                                    if let Some(field_type) = t_bp.fields.get(prop_name) {
                                        return Ok(field_type.as_str());
                                    }
                                    if let Some(sig) = t_bp.methods.get(prop_name) {
                                        return Ok(sig.return_type.as_str());
                                    }
                                }
                                if let Some(t_meta) = self.global_metadata.get(&t_bp_name) {
                                    if let Some(field_type) = t_meta.fields.get(prop_name) {
                                        return Ok(field_type.as_str());
                                    }
                                    if let Some(fn_type) = t_meta.methods.get(prop_name) {
                                        return Ok(fn_type.return_type.as_str());
                                    }
                                }
                            }
                        }
                    }
                    let clean_left = left_type.trim_end_matches('*').trim();
                    let bp_opt = self.current_env.borrow().lookup_blueprint(clean_left);
                    if let Some(bp) = bp_opt {
                        if let Some(h_sig) = bp.handle_signatures.get(handle_name) {
                            return Ok(h_sig.return_type.as_str().to_string());
                        }
                    }
                    if let Ok(rt) = self.visit_expression(right) {
                        return Ok(rt);
                    }
                    return Ok(left_type);
                }
                let right_type = self.visit_expression(right)?;
                if left_type == "undefined" || right_type == "undefined" {
                    return Err(
                        "Semantic Error: Cannot use undefined value in operation".to_string()
                    );
                }
                let op_handle = match operator.as_str() {
                    "+" => Some("add"),
                    "-" => Some("sub"),
                    "*" => Some("mul"),
                    "/" => Some("div"),
                    "%" => Some("mod"),
                    "<<" => Some("shift_left"),
                    ">>" => Some("shift_right"),
                    "^" => Some("caret"),
                    "==" => Some("equal"),
                    "!=" => Some("not_equal"),
                    "<" => Some("less_than"),
                    ">" => Some("greater_than"),
                    "<=" => Some("less_than_equal"),
                    ">=" => Some("greater_than_equal"),
                    _ => None,
                };
                if let Some(h) = op_handle {
                    self.record_dependency(format!("{}::{}", left_type, h));
                    let clean_left = left_type.trim_end_matches('*').trim();
                    if let Some(bp) = self.current_env.borrow().lookup_blueprint(clean_left) {
                        if let Some(sig) = bp.handle_signatures.get(h).or_else(|| bp.methods.get(h))
                        {
                            let param_match = sig.params.is_empty()
                                || (sig.params.len() == 1
                                    && self.types_are_compatible(
                                        &sig.params[0].type_node.as_str(),
                                        &right_type,
                                    ));
                            if param_match {
                                return Ok(sig.return_type.as_str());
                            }
                        }
                    }
                    if let Some(meta) = self.global_metadata.get(clean_left) {
                        if let Some(sig) = meta
                            .handle_signatures
                            .get(h)
                            .or_else(|| meta.methods.get(h))
                        {
                            let param_match = sig.params.is_empty()
                                || (sig.params.len() == 1
                                    && self.types_are_compatible(
                                        &sig.params[0].type_node.as_str(),
                                        &right_type,
                                    ));
                            if param_match {
                                return Ok(sig.return_type.as_str());
                            }
                        }
                    }
                }
                match operator.as_str() {
                    "==" | "!=" | ">" | "<" | ">=" | "<=" | "&&" | "||" => Ok("bool".to_string()),
                    _ => {
                        if left_type != "unknown" {
                            Ok(left_type)
                        } else {
                            Ok(right_type)
                        }
                    }
                }
            }

            Expr::UnaryOp { operand, operator } => {
                let op_type = self.visit_expression(operand)?;
                if op_type == "undefined" {
                    return Err(
                        "Semantic Error: Cannot use undefined value in operation".to_string()
                    );
                }
                if operator == "!" {
                    return Ok("bool".to_string());
                } else if operator == "*" {
                    if op_type.ends_with('*') {
                        return Ok(op_type[..op_type.len() - 1].trim().to_string());
                    }
                    if op_type.ends_with('&') {
                        return Ok(op_type[..op_type.len() - 1].trim().to_string());
                    }
                    if op_type.starts_with("array<") {
                        let inner = strip_wrapper(&op_type, "array<");
                        return Ok(inner.to_string());
                    }
                } else if operator == "&" {
                    return Ok(format!("{}&", op_type));
                }
                Ok(op_type)
            }

            Expr::PrefixUpdate { right, .. } => self.visit_expression(right),
            Expr::PostfixUpdate { left, .. } => self.visit_expression(left),
            Expr::QuestionMark(inner) => self.visit_expression(inner),
            // TODO: add check if the type of the object contains a index_access handle if it not a name or array or pointer
            Expr::IndexAccess { object, indices } => {
                for idx in indices {
                    self.visit_expression(idx)?; //todo: check if the index is the same type as the parameter of the index_access handle
                }

                let obj_type = self.visit_expression(object)?;
                if let Expr::Identifier(name) = &**object
                    && let Some(info) = self.current_env.borrow().lookup(name)
                    && let SymbolKind::Variable { type_node, .. } = info.kind
                    && let BaseType::Array { base_type, .. } = type_node
                {
                    return Ok(base_type.as_str());
                }

                if let Expr::Identifier(name) = &**object {
                    if let Some(meta) = self.global_metadata.get(name) {
                        if matches!(meta.ty, BaseType::Enum { .. }) {
                            if indices.len() != 1 {
                                return Err(format!(
                                    "Semantic Error: Enum '{}' indexing requires exactly 1 index, found {}.",
                                    name,
                                    indices.len()
                                ));
                            }
                            if let Expr::LiteralInt(val) = &indices[0] {
                                if let Some(ref vars) = meta.variants {
                                    let mut implicit_counter: i128 = 0;
                                    let mut matched = false;
                                    let has_default = vars.iter().any(|v| v.is_default);
                                    for v in vars {
                                        let expected_val =
                                            if let Some(Expr::LiteralInt(dv)) = &v.discriminant {
                                                implicit_counter = *dv + 1;
                                                *dv
                                            } else {
                                                let v_val = implicit_counter;
                                                implicit_counter += 1;
                                                v_val
                                            };
                                        if expected_val == *val {
                                            matched = true;
                                            break;
                                        }
                                    }
                                    if !matched && !has_default {
                                        return Err(format!(
                                            "Semantic Error: No variant in enum '{}' matches discriminant/index {}.",
                                            name, val
                                        ));
                                    }
                                }
                            } else if let Expr::LiteralString(s) = &indices[0] {
                                if let Some(ref vars) = meta.variants {
                                    let has_default = vars.iter().any(|v| v.is_default);
                                    let matched = vars.iter().any(|v| {
                                        if let Some(Expr::LiteralString(ds)) = &v.discriminant {
                                            ds == s
                                        } else {
                                            false
                                        }
                                    });
                                    if !matched && !has_default {
                                        return Err(format!(
                                            "Semantic Error: No variant in enum '{}' matches string discriminant \"{}\".",
                                            name, s
                                        ));
                                    }
                                }
                            }
                            return Ok(name.clone());
                        }
                    }
                }

                let mut current_type = obj_type.clone();
                let clean_name = BaseType::from_str(&current_type)
                    .blueprint_name()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| current_type.clone());
                if let Some(aliased) = self.current_env.borrow().resolve_type_alias(&clean_name) {
                    current_type = aliased.as_str();
                }

                while current_type.ends_with('*') {
                    current_type = current_type[..current_type.len() - 1].trim().to_string();
                }

                // Compile-time bounds checking for constant indices
                if indices.len() == 1 {
                    if let Expr::LiteralInt(val) = &indices[0] {
                        if *val < 0 {
                            return Err(format!(
                                "Semantic Error: Array index cannot be negative (found {}).",
                                val
                            ));
                        }
                        if let Some(start_bracket) = current_type.rfind('[') {
                            if let Some(end_bracket) = current_type.rfind(']') {
                                if start_bracket < end_bracket {
                                    let size_str = &current_type[start_bracket + 1..end_bracket];
                                    if let Ok(size) = size_str.parse::<i128>() {
                                        if *val >= size {
                                            return Err(format!(
                                                "Semantic Error: Array index {} is out of bounds for array of size {}.",
                                                val, size
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        if let Expr::ArrayLiteral(elems) = object.as_ref() {
                            if (*val as usize) >= elems.len() {
                                return Err(format!(
                                    "Semantic Error: Array index {} is out of bounds for array literal of size {}.",
                                    val,
                                    elems.len()
                                ));
                            }
                        }
                    }
                }
                if current_type == "str" {
                    if indices.len() > 1 {
                        return Err(
                            "Semantic Error: Multi-index access [a, b] is not supported for str."
                                .to_string(),
                        );
                    }
                    return Ok("char".to_string());
                }
                if current_type == "ustr" {
                    if indices.len() > 1 {
                        return Err(
                            "Semantic Error: Multi-index access [a, b] is not supported for ustr."
                                .to_string(),
                        );
                    }
                    return Ok("uchar".to_string());
                }
                if current_type.starts_with("array<")
                    || current_type == "array"
                    || obj_type.starts_with("array<")
                {
                    if indices.len() > 1 {
                        return Err(
                            "Semantic Error: Multi-index access [a, b] is only supported for custom types with an 'index_access' handle. Built-in arrays must use [a][b].".to_string()
                        );
                    }
                    if current_type == "array" {
                        return Ok("unknown".to_string());
                    }
                    let array_type = if current_type.starts_with("array<") {
                        &current_type
                    } else {
                        &obj_type
                    };
                    return Ok(strip_wrapper(array_type, "array<").to_string());
                }
                if obj_type.ends_with('*') {
                    return Ok(obj_type[..obj_type.len() - 1].trim().to_string());
                }
                if current_type != "unknown" {
                    let bp_name = BaseType::from_str(&obj_type)
                        .blueprint_name()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| obj_type.clone());
                    let bp_match = {
                        let env = self.current_env.borrow();
                        if let Some(bp) = env.lookup_blueprint(&bp_name) {
                            if bp.handles.contains(&HandleMethods::IndexAccess)
                                || bp.methods.contains_key("index_access")
                            {
                                let ret = bp
                                    .handle_signatures
                                    .get("index_access")
                                    .or_else(|| bp.methods.get("index_access"))
                                    .map(|s| s.return_type.as_str())
                                    .unwrap_or_else(|| "int32".to_string());
                                Some(ret)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    if let Some(ret_sig) = bp_match {
                        self.record_dependency(format!("{}::index_access", bp_name));
                        return Ok(ret_sig);
                    }

                    let meta_match = if let Some(meta) = self.global_metadata.get(&bp_name) {
                        if meta.handles.contains(&HandleMethods::IndexAccess)
                            || meta.methods.contains_key("index_access")
                        {
                            let ret = meta
                                .handle_signatures
                                .get("index_access")
                                .or_else(|| meta.methods.get("index_access"))
                                .map(|s| s.return_type.as_str())
                                .unwrap_or_else(|| "int32".to_string());
                            Some(ret)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(ret_ty) = meta_match {
                        self.record_dependency(format!("{}::index_access", bp_name));
                        return Ok(ret_ty);
                    }
                    Err(format!(
                        "Semantic Error: Type '{}' does not support index access (make a index_access handle for it).",
                        obj_type
                    ))
                } else {
                    Ok("unknown".to_string())
                }
            }

            Expr::PropertyAccess { object, property } => {
                let obj_type = self.visit_expression(object)?;

                if property == "default" && (obj_type.starts_with("type<") || obj_type == "type") {
                    if obj_type.starts_with("type<") {
                        let inner = strip_type_wrapper(&obj_type).to_string();
                        return Ok(inner);
                    } else {
                        return Ok("unknown".to_string());
                    }
                }

                if matches!(
                    property.as_str(),
                    "broken"
                        | "is_done"
                        | "yielded"
                        | "returned"
                        | "leaved"
                        | "continued"
                        | "has_break"
                        | "has_yield"
                        | "has_leave"
                        | "has_return"
                        | "has_call"
                        | "has_error"
                        | "compilable"
                ) {
                    return Ok("bool".to_string());
                }

                // If object is an address<T> (or T&), unwrap to T for direct property access (C++ reference style)
                let actual_obj_type = if obj_type.starts_with("address<") {
                    strip_wrapper(&obj_type, "address<").to_string()
                } else {
                    obj_type.clone()
                };

                if property == "len" && (actual_obj_type == "str" || actual_obj_type == "ustr") {
                    return Ok("usize".to_string());
                }

                // Tuple field access: `r.res` / `r._0` on tuple-typed values.
                if let BaseType::Tuple(fields) = BaseType::from_str(&actual_obj_type) {
                    let names = BaseType::Tuple(fields.clone()).tuple_field_names();
                    if let Some(idx) = names.iter().position(|n| n == property) {
                        return Ok(fields[idx].1.as_str());
                    }
                    return Err(format!(
                        "Semantic Error: Tuple has no field '{}'.",
                        property
                    ));
                }

                // Try to find in blueprint
                let bp_name_opt =
                    if actual_obj_type.starts_with("type<") || actual_obj_type == "type" {
                        Some("type".to_string())
                    } else {
                        BaseType::from_str(&actual_obj_type)
                            .blueprint_name()
                            .map(|s| s.to_string())
                            .or_else(|| Some(actual_obj_type.clone()))
                    };
                if let Some(bp_name) = bp_name_opt {
                    if let Some(bp) = self.current_env.borrow().lookup_blueprint(&bp_name) {
                        // Substitute the object's concrete generic arguments
                        // (plus declared defaults for omitted trailing params)
                        // into field/method types: `Boxed<int32>.val` is
                        // `int32`, not `T`.
                        let obj_base = BaseType::from_str(&actual_obj_type);
                        let obj_generics: Vec<BaseType> = match &obj_base {
                            BaseType::Enum { generics, .. }
                            | BaseType::Blueprint { generics, .. }
                            | BaseType::Struct { generics, .. } => generics.clone(),
                            _ => Vec::new(),
                        };
                        let mut generic_map = std::collections::HashMap::new();
                        for (pname, concrete) in bp.generics.iter().zip(obj_generics.iter()) {
                            generic_map.insert(pname.clone(), concrete.clone());
                        }
                        if let Some(defaults) = self.type_generic_defaults.get(&bp_name) {
                            for (pname, def) in defaults {
                                generic_map
                                    .entry(pname.clone())
                                    .or_insert_with(|| def.clone());
                            }
                        }
                        if let Some(field_type) = bp.fields.get(property) {
                            self.check_member_visibility(&bp, &bp_name, property)?;
                            return Ok(field_type.substitute_generics(&generic_map).as_str());
                        }
                        if let Some(sig) = bp.methods.get(property) {
                            self.check_member_visibility(&bp, &bp_name, property)?;
                            return Ok(sig.return_type.substitute_generics(&generic_map).as_str());
                        }
                    }
                    // fallback to global_metadata
                    if let Some(meta) = self.global_metadata.get(&bp_name) {
                        if let Some(field_type) = meta.fields.get(property) {
                            return Ok(field_type.as_str());
                        }
                        if let Some(fn_type) = meta.methods.get(property) {
                            return Ok(fn_type.return_type.as_str());
                        }
                    }

                    if actual_obj_type.starts_with("type<") && actual_obj_type.ends_with('>') {
                        let inner_ty = strip_wrapper(&actual_obj_type, "type<");
                        let inner_bp_name = BaseType::from_str(inner_ty)
                            .blueprint_name()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| inner_ty.to_string());
                        if let Some(inner_bp) =
                            self.current_env.borrow().lookup_blueprint(&inner_bp_name)
                        {
                            if let Some(field_type) = inner_bp.fields.get(property) {
                                return Ok(field_type.as_str());
                            }
                            if let Some(sig) = inner_bp.methods.get(property) {
                                return Ok(sig.return_type.as_str());
                            }
                        }
                        if let Some(inner_meta) = self.global_metadata.get(&inner_bp_name) {
                            if let Some(field_type) = inner_meta.fields.get(property) {
                                return Ok(field_type.as_str());
                            }
                            if let Some(fn_type) = inner_meta.methods.get(property) {
                                return Ok(fn_type.return_type.as_str());
                            }
                        }
                    }
                    // Forward access via `property_access` handle if defined on wrapper
                    if let Some(target_type) =
                        self.resolve_property_access_target_type(&actual_obj_type)
                    {
                        let target_bp_opt = BaseType::from_str(&target_type)
                            .blueprint_name()
                            .map(|s| s.to_string())
                            .or_else(|| Some(target_type.clone()));
                        if let Some(t_bp_name) = target_bp_opt {
                            if let Some(t_bp) =
                                self.current_env.borrow().lookup_blueprint(&t_bp_name)
                            {
                                if let Some(field_type) = t_bp.fields.get(property) {
                                    return Ok(field_type.as_str());
                                }
                                if let Some(sig) = t_bp.methods.get(property) {
                                    return Ok(sig.return_type.as_str());
                                }
                            }
                            if let Some(t_meta) = self.global_metadata.get(&t_bp_name) {
                                if let Some(field_type) = t_meta.fields.get(property) {
                                    return Ok(field_type.as_str());
                                }
                                if let Some(fn_type) = t_meta.methods.get(property) {
                                    return Ok(fn_type.return_type.as_str());
                                }
                            }
                        }
                    }
                }
                Ok("unknown".to_string())
            }

            Expr::Instantiate { target, args } => {
                // Positional struct spread validation: `Cat{...cat, age = 5}`.
                // Spreading a struct with private fields is only allowed
                // inside that struct's own impl block.
                if let Some(Expr::ObjectLiteral(stmts)) = args.first() {
                    for stmt in stmts {
                        let spread_src = match stmt {
                            Stmt::ExpressionStmt(Expr::Spread { operand: src, .. })
                            | Stmt::CallStmt(Expr::Spread { operand: src, .. }) => {
                                Some(src.as_ref())
                            }
                            _ => None,
                        };
                        if let Some(src) = spread_src {
                            let src_type = self.visit_expression(src)?;
                            let src_bp_name = BaseType::from_str(&src_type)
                                .blueprint_name()
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| src_type.clone());
                            if let Some(bp) =
                                self.current_env.borrow().lookup_blueprint(&src_bp_name)
                            {
                                let current = self.current_type_short();
                                let same_type = current.as_deref() == Some(src_bp_name.as_str());
                                if !bp.private_fields.is_empty() && !same_type {
                                    return Err(format!(
                                        "Semantic Error: Cannot spread struct '{}' with private fields outside its impl block.",
                                        src_bp_name
                                    ));
                                }
                                if !bp.protected_fields.is_empty()
                                    && !same_type
                                    && !self.is_derived_from(current.as_deref(), &src_bp_name)
                                {
                                    return Err(format!(
                                        "Semantic Error: Cannot spread struct '{}' with protected fields outside its type hierarchy.",
                                        src_bp_name
                                    ));
                                }
                            }
                        }
                    }
                }
                let arg_types = args
                    .iter()
                    .map(|arg| self.visit_expression(arg))
                    .collect::<Result<Vec<_>, _>>()?;
                if let Expr::Identifier(n) = &**target {
                    if !args.iter().any(|arg| matches!(arg, Expr::ObjectLiteral(_))) {
                        self.validate_constructor_call(n, &arg_types)?;
                    }
                    self.record_dependency(n.clone());
                    self.record_dependency(format!("{}::init", n));
                    return Ok(n.clone());
                }
                if let Expr::NamespaceAccess { namespace, .. } = &**target {
                    if !args.iter().any(|arg| matches!(arg, Expr::ObjectLiteral(_))) {
                        self.validate_constructor_call(namespace, &arg_types)?;
                    }
                    self.record_dependency(namespace.clone());
                    self.record_dependency(format!("{}::init", namespace));
                    if self.global_metadata.contains_key(namespace)
                        || self
                            .current_env
                            .borrow()
                            .lookup_blueprint(namespace)
                            .is_some()
                    {
                        return Ok(namespace.clone());
                    }
                }
                Ok("unknown".to_string())
            }

            Expr::New { type_node, target } => {
                self.visit_expression(target)?;
                let type_str = type_node.as_str();
                let mut deps = Vec::new();
                type_node.collect_type_dependencies(&mut deps);
                for dep in deps {
                    self.record_dependency(dep.clone());
                    self.record_dependency(format!("{}::init", dep));
                }
                if matches!(type_node, BaseType::Array { .. }) {
                    Ok(type_str)
                } else {
                    Ok(format!("{}*", type_str))
                }
            }

            Expr::Lambda { params, body, .. } => {
                self.enter_scope();
                for p in params {
                    let p_info = SymbolInfo {
                        name: p.name.clone(),
                        kind: SymbolKind::Variable {
                            type_node: p.type_node.clone(),
                            editability: Editability::Editable,
                            is_array: false,
                        },
                        visibility: Visibility::Private,
                        dependencies: vec![],
                        is_used: false,
                        is_param: true,
                        is_uninitialized: false,
                        is_compilable: false,
                    };
                    self.current_env
                        .borrow_mut()
                        .define(p.name.clone(), p_info)?;
                }
                let mut inferred_return: Option<String> = None;
                for s in body {
                    if let Stmt::ReturnStmt(Some(ret_expr)) = s {
                        inferred_return = Some(self.visit_expression(ret_expr)?);
                    } else {
                        self.visit_statement(s)?;
                    }
                }
                self.leave_scope();
                let ret_t = inferred_return.unwrap_or_else(|| "void".to_string());
                let p_types: Vec<String> = params.iter().map(|p| p.type_node.as_str()).collect();
                Ok(format!("lambda<({}), {}>", p_types.join(", "), ret_t))
            }

            Expr::Cast { expr, target_type } => {
                let source_type_str = self.visit_expression(expr)?;
                let target_type_str = target_type.as_str();

                let source_base = BaseType::from_str(&source_type_str)
                    .blueprint_name()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| source_type_str.clone());

                let source_ft = self.get_fast_type(&source_base);
                let target_ft = self.get_fast_type(&target_type_str);

                if source_ft.castable_to(&target_ft) {
                    return Ok(target_type_str);
                }

                // Check enum-to-primitive cast (e.g. `X::A as int32`)
                if let Some(meta) = self.global_metadata.get(&source_base) {
                    if meta.variants.is_some() || matches!(meta.ty, BaseType::Enum { .. }) {
                        if target_ft.is_primitive() && !target_ft.is_array() {
                            return Ok(target_type_str);
                        }
                    }
                }

                // Check handle cast on source type.
                let has_cast_handle =
                    if let Some(bp) = self.current_env.borrow().lookup_blueprint(&source_base) {
                        bp.has_handle(HandleMethods::Cast)
                            || bp.handles.iter().any(|h| h.as_str() == "cast")
                    } else if let Some(meta) = self.global_metadata.get(&source_base) {
                        meta.handles
                            .iter()
                            .any(|h| h.as_str() == "cast" || matches!(h, HandleMethods::Cast))
                    } else {
                        false
                    };

                if has_cast_handle {
                    return Ok(target_type_str);
                }

                // If source and target are the same type or generic/type parameter (e.g. T or ty in std.fast)
                if source_type_str == target_type_str
                    || self.is_generic_type(&source_type_str)
                    || self.is_generic_type(&target_type_str)
                    || source_type_str == "type"
                    || target_type_str == "type"
                    || target_type_str == "unknown"
                {
                    return Ok(target_type_str);
                }

                Err(format!(
                    "Semantic Error: Type '{}' cannot be casted to '{}' using 'as'.",
                    source_type_str, target_type_str
                ))
            }
            Expr::HandleCall {
                object,
                handle_name,
                args,
            } => {
                let obj_type = self.visit_expression(object)?;
                for arg in args {
                    self.visit_expression(arg)?;
                }
                if obj_type.starts_with("array<") || obj_type.ends_with("[]") {
                    let elem = if obj_type.starts_with("array<") {
                        strip_wrapper(&obj_type, "array<").to_string()
                    } else {
                        obj_type.trim_end_matches("[]").to_string()
                    };
                    match handle_name.as_str() {
                        "iter" => return Ok(format!("array_iterator<{}>", elem)),
                        "is_done_iter" => return Ok("bool".to_string()),
                        "next" | "index_access" => return Ok(elem),
                        "display" => return Ok("array<char>".to_string()),
                        "drop" => return Ok("void".to_string()),
                        _ => {}
                    }
                }
                let bp_name_opt = BaseType::from_str(&obj_type)
                    .blueprint_name()
                    .map(|s| s.to_string())
                    .or_else(|| Some(obj_type.clone()));
                if let Some(bp_name) = bp_name_opt {
                    if let Some(bp) = self.current_env.borrow().lookup_blueprint(&bp_name) {
                        if let Some(sig) = bp.handle_signatures.get(handle_name) {
                            return Ok(sig.return_type.as_str());
                        }
                    }
                    if let Some(meta) = self.global_metadata.get(&bp_name) {
                        if let Some(fn_type) = meta.handle_signatures.get(handle_name) {
                            return Ok(fn_type.return_type.as_str());
                        }
                    }
                    if args.is_empty() {
                        if let Some(target_type) =
                            self.resolve_property_access_target_type(&obj_type)
                        {
                            let target_bp_opt = BaseType::from_str(&target_type)
                                .blueprint_name()
                                .map(|s| s.to_string())
                                .or_else(|| Some(target_type.clone()));
                            if let Some(t_bp_name) = target_bp_opt {
                                if let Some(t_bp) =
                                    self.current_env.borrow().lookup_blueprint(&t_bp_name)
                                {
                                    if let Some(sig) = t_bp.handle_signatures.get(handle_name) {
                                        return Ok(sig.return_type.as_str());
                                    }
                                }
                                if let Some(t_meta) = self.global_metadata.get(&t_bp_name) {
                                    if let Some(fn_type) = t_meta.handle_signatures.get(handle_name)
                                    {
                                        return Ok(fn_type.return_type.as_str());
                                    }
                                }
                            }
                        }
                    }
                }
                Ok("unknown".to_string())
            }
            Expr::IfExpr {
                condition,
                then_branch,
                else_branch,
            } => {
                let _ = self.visit_expression(condition)?;
                let then_type = self.visit_expression(then_branch)?;
                let else_type = self.visit_expression(else_branch)?;

                if then_type != else_type && then_type != "unknown" && else_type != "unknown" {
                    let is_num_then = Self::is_primitive_numeric(&then_type);
                    let is_num_else = Self::is_primitive_numeric(&else_type);
                    if is_num_then && is_num_else {
                        return Ok(then_type);
                    }
                    if self.types_are_compatible(&then_type, &else_type) {
                        return Ok(then_type);
                    }
                    if self.types_are_compatible(&else_type, &then_type) {
                        return Ok(else_type);
                    }
                    return Err(format!(
                        "Semantic Error: Incompatible branch types in if expression: '{}' and '{}'",
                        then_type, else_type
                    ));
                }

                if then_type != "unknown" {
                    Ok(then_type)
                } else {
                    Ok(else_type)
                }
            }
            Expr::BlockExpr {
                statements,
                final_expr,
            } => {
                self.enter_scope();
                for stmt in statements {
                    self.visit_statement(stmt)?;
                }
                let res = if let Some(final_e) = final_expr {
                    self.visit_expression(final_e)
                } else {
                    Ok("void".to_string())
                };
                self.leave_scope();
                res
            }
            Expr::InPlaceBlock { body } => {
                self.enter_scope();
                for stmt in body {
                    self.visit_statement(stmt)?;
                }
                self.leave_scope();
                Ok("void".to_string())
            }
            Expr::LiteralUString(_) => Ok("ustr".to_string()),
            Expr::ForeignBlock { kind, chunks } => {
                for chunk in chunks {
                    match chunk {
                        ForeignChunk::Static(_) => {}
                        ForeignChunk::Interpolation(e) => {
                            self.visit_expression(e)?;
                        }
                        ForeignChunk::Statements(stmts) => {
                            for s in stmts {
                                self.visit_statement(s)?;
                            }
                        }
                    }
                }
                match kind {
                    ForeignKind::Html => Ok("HtmlDocument".to_string()),
                    ForeignKind::Json => Ok("JsonDocument".to_string()),
                    ForeignKind::Safe | ForeignKind::Raw => Ok("str".to_string()),
                }
            }
        }
    }

    pub(crate) fn resolve_property_access_target_type(&self, raw_obj_type: &str) -> Option<String> {
        let (base_name, type_args) = extract_type_args_from_str(raw_obj_type);
        let has_prop_access = {
            let env = self.current_env.borrow();
            if let Some(bp) = env.lookup_blueprint(&base_name) {
                bp.handles.iter().any(|h| {
                    let s = h.as_str();
                    s == "property_access"
                        || s == "handle_access"
                        || s == "namespace_access"
                        || s == "arrow"
                        || s == "fat_arrow"
                }) || bp.handle_signatures.contains_key("property_access")
                    || bp.handle_signatures.contains_key("handle_access")
                    || bp.handle_signatures.contains_key("namespace_access")
                    || bp.handle_signatures.contains_key("arrow")
                    || bp.handle_signatures.contains_key("fat_arrow")
            } else if let Some(meta) = self.global_metadata.get(&base_name) {
                meta.handles.iter().any(|h| {
                    let s = h.as_str();
                    s == "property_access"
                        || s == "handle_access"
                        || s == "namespace_access"
                        || s == "arrow"
                        || s == "fat_arrow"
                }) || meta.handle_signatures.contains_key("property_access")
                    || meta.handle_signatures.contains_key("handle_access")
                    || meta.handle_signatures.contains_key("namespace_access")
                    || meta.handle_signatures.contains_key("arrow")
                    || meta.handle_signatures.contains_key("fat_arrow")
            } else {
                false
            }
        };
        if !has_prop_access {
            return None;
        }

        // If the wrapper has type arguments (e.g. ref<Point>, mutRef<Point>, pointer<Point>),
        // the inner target type is the primary type argument.
        if let Some(first_arg) = type_args.first() {
            return Some(first_arg.as_str());
        }

        let inner_type = {
            let env = self.current_env.borrow();
            if let Some(bp) = env.lookup_blueprint(&base_name) {
                if bp.fields.len() == 1 {
                    bp.fields.values().next().cloned()
                } else {
                    None
                }
            } else if let Some(meta) = self.global_metadata.get(&base_name) {
                if meta.fields.len() == 1 {
                    meta.fields.values().next().cloned()
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(p) = inner_type {
            let p_str = p.as_str();
            if p_str.ends_with('*') {
                return Some(p_str[..p_str.len() - 1].trim().to_string());
            }
            if p_str.ends_with('&') {
                return Some(p_str[..p_str.len() - 1].trim().to_string());
            }
            return Some(p_str);
        }

        None
    }
}
