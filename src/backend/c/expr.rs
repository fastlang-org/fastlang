//! Expression emission for the C99 backend.

use crate::backend::c::generator::C99Generator;
use crate::backend::c::types;
use crate::frontend::parser::ast::*;
use crate::middle_end::semantic::handle_resolver::op_to_handle;

impl C99Generator {
    pub(crate) fn visit_expr_with_expected_type(
        &mut self,
        expr: &Expr,
        expected_type: Option<&BaseType>,
    ) -> Result<String, String> {
        let previous = std::mem::replace(&mut self.current_expected_type, expected_type.cloned());
        let result = self.visit_expr(expr);
        self.current_expected_type = previous;
        result
    }

    /// Emits an expression as a C expression string.
    pub(crate) fn visit_expr(&mut self, expr: &Expr) -> Result<String, String> {
        match expr {
            Expr::LiteralInt(i) => Ok(format!("{}", i)),
            Expr::LiteralUInt(u) => Ok(format!("{}", u)),
            Expr::LiteralFloat(f) => Ok(format_float(*f)),
            Expr::LiteralString(s) => Ok(format!("\"{}\"", escape_c_string(s))),
            Expr::LiteralUString(s) => Ok(format!("\"{}\"", escape_c_string(s))),
            Expr::LiteralBool(b) => Ok(if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }),
            Expr::LiteralChar(c) => Ok(format!("'{}'", escape_char(*c))),
            Expr::LiteralUChar(c) => Ok(format!("'{}'", *c as u8 as char)),
            Expr::LiteralVoid => Ok("((void)0)".to_string()),
            Expr::LiteralUndefined => Ok("((void*)0)".to_string()),
            Expr::Label(name) => {
                let label = name
                    .trim_start_matches('@')
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"");
                Ok(format!("\"{}\"", label))
            }
            Expr::Identifier(name) => {
                if let Some(enum_name) = self.expected_enum_source_name()
                    && let Some(constructor) =
                        self.enum_variant_constructor(&enum_name, name, Vec::new())?
                {
                    return Ok(constructor);
                }
                Ok(name.clone())
            }
            Expr::This => Ok("this".to_string()),
            Expr::Super => Err(self.unsupported_with_context("super")),
            Expr::Global => Err(self.unsupported_with_context("global")),

            Expr::UnaryOp { operator, operand } => {
                // Struct operator overloading: `!x` / `-x` on structs.
                if let Some(lowered) = self.try_struct_unary_op(operator, operand)? {
                    return Ok(lowered);
                }
                let inner = self.visit_expr(operand)?;
                Ok(match operator.as_str() {
                    "-" => format!("(-{})", inner),
                    "!" => format!("(!{})", inner),
                    "~" => format!("(~{})", inner),
                    "*" => format!("(*{})", inner),
                    "&" => format!("(&{})", inner),
                    _ => {
                        return Err(self
                            .unsupported_with_context(&format!("unary operator `{}`", operator)));
                    }
                })
            }

            Expr::BinaryOp {
                left,
                operator,
                right,
            } => {
                let string_equality = matches!(operator.as_str(), "==" | "!=")
                    && (matches!(&**left, Expr::Label(_))
                        || matches!(&**right, Expr::Label(_))
                        || self
                            .expr_type(left)
                            .is_some_and(|ty| matches!(ty, BaseType::Str))
                        || self
                            .expr_type(right)
                            .is_some_and(|ty| matches!(ty, BaseType::Str)));
                if string_equality {
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::StrEq);
                    let left_code = self.visit_expr(left)?;
                    let right_code = self.visit_expr(right)?;
                    let comparison = if operator == "==" { "!= 0" } else { "== 0" };
                    return Ok(format!(
                        "(__fl_str_eq({}, {}) {})",
                        left_code, right_code, comparison
                    ));
                }
                // Struct operator overloading: lower to a mangled handle call.
                if let Some(lowered) = self.try_struct_binary_op(left, operator, right)? {
                    return Ok(lowered);
                }
                let l = self.visit_expr(left)?;
                let r = self.visit_expr(right)?;
                let op = match operator.as_str() {
                    "+" => "+",
                    "-" => "-",
                    "*" => "*",
                    "/" => "/",
                    "%" => "%",
                    "==" => "==",
                    "!=" => "!=",
                    "<" => "<",
                    "<=" => "<=",
                    ">" => ">",
                    ">=" => ">=",
                    "&&" => "&&",
                    "||" => "||",
                    "&" => "&",
                    "|" => "|",
                    "^" => "^",
                    "<<" => "<<",
                    ">>" => ">>",
                    _ => {
                        return Err(self
                            .unsupported_with_context(&format!("binary operator `{}`", operator)));
                    }
                };
                Ok(format!("({} {} {})", l, op, r))
            }

            Expr::Cast {
                expr: inner,
                target_type,
            } => {
                let ct = types::c_type(target_type)?;
                let e = self.visit_expr(inner)?;
                Ok(format!("({})({})", ct, e))
            }

            Expr::Call { callee, args, .. } => self.visit_call(callee, args),

            Expr::PropertyAccess { object, property } => {
                if property == "len"
                    && let Expr::Identifier(name) = &**object
                    && let Some(length_name) = self.variadic_lengths.get(name)
                {
                    return Ok(length_name.clone());
                }
                if property == "len"
                    && let Some(BaseType::Array { size, .. }) = self.expr_type(object)
                    && let Some(size) = size.as_ref()
                {
                    return self.visit_expr(size);
                }
                // `this.field` -> `this->field`; `obj.field` -> `obj.field`.
                if matches!(**object, Expr::This) {
                    Ok(format!("this->{}", property))
                } else {
                    let obj = self.visit_expr(object)?;
                    if matches!(&**object, Expr::UnaryOp { operator, .. } if operator == "*") {
                        Ok(format!("({}).{}", obj, property))
                    } else {
                        Ok(format!("{}.{}", obj, property))
                    }
                }
            }

            Expr::NamespaceAccess {
                namespace,
                property,
            } => {
                if let Expr::Identifier(variant) = &**property
                    && let Some(constructor) =
                        self.enum_variant_constructor(namespace, variant, Vec::new())?
                {
                    return Ok(constructor);
                }
                let prop = self.visit_expr(property)?;
                Ok(format!("{}__{}", namespace, prop))
            }

            Expr::IndexAccess { object, indices } => {
                if indices.len() != 1 {
                    return Err(self.unsupported_with_context("multi-dimensional index access"));
                }
                let obj = self.visit_expr(object)?;
                let idx = self.visit_expr(&indices[0])?;
                Ok(format!("{}[{}]", obj, idx))
            }

            Expr::PrefixUpdate { operator, right } => {
                let e = self.visit_expr(right)?;
                match operator.as_str() {
                    "++" => Ok(format!("(++{})", e)),
                    "--" => Ok(format!("(--{})", e)),
                    _ => {
                        Err(self
                            .unsupported_with_context(&format!("prefix operator `{}`", operator)))
                    }
                }
            }

            Expr::PostfixUpdate { left, operator } => {
                let e = self.visit_expr(left)?;
                match operator.as_str() {
                    "++" => Ok(format!("({}++)", e)),
                    "--" => Ok(format!("({}--)", e)),
                    _ => {
                        Err(self
                            .unsupported_with_context(&format!("postfix operator `{}`", operator)))
                    }
                }
            }

            Expr::IfExpr {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond = self.visit_expr(condition)?;
                let then_c = self.visit_expr(then_branch)?;
                let else_c = self.visit_expr(else_branch)?;
                Ok(format!("({} ? {} : {})", cond, then_c, else_c))
            }

            Expr::ArrayLiteral(elems) => {
                // Tuple literal in tuple-return position: compound literal
                // of the synthetic tuple struct.
                if let Some(BaseType::Tuple(_)) = &self.current_return_type {
                    let tuple_name = self
                        .current_return_type
                        .as_ref()
                        .unwrap()
                        .tuple_struct_name()
                        .unwrap();
                    let mut codes = Vec::new();
                    for e in elems {
                        codes.push(self.visit_expr(e)?);
                    }
                    return Ok(format!("({}){{{}}}", tuple_name, codes.join(", ")));
                }
                Err(self.unsupported_with_context("array literals"))
            }

            Expr::Instantiate { target, args } => {
                // Enum struct-payload constructor: `Enum::Variant{field = value}`.
                if let Some((enum_name, variant_name)) = enum_variant_path(target)
                    && let Some(object) = args.first().and_then(|arg| match arg {
                        Expr::ObjectLiteral(stmts) => Some(stmts),
                        _ => None,
                    })
                {
                    let mut values = Vec::new();
                    for stmt in object {
                        match stmt {
                            Stmt::Declaration(Decl::VarDecl { name, value, .. })
                            | Stmt::ReassignStmt {
                                target: Expr::Identifier(name),
                                value,
                                ..
                            } => values.push((name.clone(), value.clone())),
                            Stmt::ExpressionStmt(Expr::Identifier(name)) => {
                                values.push((name.clone(), Expr::Identifier(name.clone())));
                            }
                            _ => {}
                        }
                    }
                    if let Some(constructor) =
                        self.enum_variant_constructor(enum_name, variant_name, values)?
                    {
                        return Ok(constructor);
                    }
                }

                // Struct/blueprint instantiation: `Name{...}` -> compound
                // literal with designated initializers (incl. `...src` spread).
                let name = expr_name(target);
                if args.len() == 1
                    && let Expr::ObjectLiteral(stmts) = &args[0]
                {
                    let target_def = self.structs.iter().find(|s| s.name == name).cloned();
                    let mut inits: Vec<(String, String)> = Vec::new();
                    for stmt in stmts {
                        match stmt {
                            Stmt::Declaration(Decl::VarDecl {
                                name: fname, value, ..
                            }) => {
                                let v = self.visit_expr(value)?;
                                inits.push((fname.clone(), format!(".{} = {}", fname, v)));
                            }
                            Stmt::ReassignStmt {
                                target: Expr::Identifier(fname),
                                value,
                                ..
                            } => {
                                let v = self.visit_expr(value)?;
                                inits.push((fname.clone(), format!(".{} = {}", fname, v)));
                            }
                            Stmt::ExpressionStmt(Expr::Spread { operand: src, .. })
                            | Stmt::CallStmt(Expr::Spread { operand: src, .. }) => {
                                // Positional spread: copy fields whose
                                // name and type match the target struct.
                                let src_code = self.visit_expr(src)?;
                                let src_def = self
                                    .expr_type(src)
                                    .and_then(|bt| {
                                        let src_name = bt.type_name().map(|s| s.to_string())?;
                                        self.structs.iter().find(|s| s.name == src_name).cloned()
                                    })
                                    .or_else(|| {
                                        if matches!(&**src, Expr::This) {
                                            target_def.clone()
                                        } else {
                                            None
                                        }
                                    });
                                if let (Some(tdef), Some(sdef)) = (&target_def, &src_def) {
                                    for (fname, fty) in &tdef.fields {
                                        if sdef
                                            .fields
                                            .iter()
                                            .any(|(sf, st)| sf == fname && st == fty)
                                        {
                                            let rhs = if matches!(&**src, Expr::This) {
                                                format!("this->{}", fname)
                                            } else {
                                                format!("{}.{}", src_code, fname)
                                            };
                                            inits.push((
                                                fname.clone(),
                                                format!(".{} = {}", fname, rhs),
                                            ));
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    if inits.is_empty() {
                        return Ok(format!("({} ){{0}}", name));
                    }
                    // Dedupe by field, keeping the last initializer
                    // (explicit overrides win over spread copies).
                    let mut deduped: Vec<String> = Vec::new();
                    for (fname, init) in inits.iter().rev() {
                        if !deduped
                            .iter()
                            .any(|existing| existing.starts_with(&format!(".{} =", fname)))
                        {
                            deduped.push(init.clone());
                        }
                    }
                    deduped.reverse();
                    return Ok(format!("({}){{{}}}", name, deduped.join(", ")));
                }
                if let Some(signature) = self.resolve_constructor_sig(&name, args.len()).cloned() {
                    let mut arg_codes = vec![format!("&(({}){{0}})", name)];
                    arg_codes.extend(self.visit_call_args(args, Some(&signature), 1)?);
                    return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
                }
                Ok(format!("({} ){{0}}", name))
            }

            Expr::New {
                target, type_node, ..
            } => {
                let constructor = match &**target {
                    Expr::Instantiate { target, args } => {
                        let name = expr_name(target);
                        Some((
                            name.strip_prefix("struct::").unwrap_or(&name).to_string(),
                            args,
                        ))
                    }
                    Expr::Call { callee, args, .. } => Some((expr_name(callee), args)),
                    _ => None,
                };
                if let Some((name, args)) = constructor
                    && let Some(signature) =
                        self.resolve_constructor_sig(&name, args.len()).cloned()
                {
                    let mut arg_codes = vec![format!("&(({}){{0}})", name)];
                    arg_codes.extend(self.visit_call_args(args, Some(&signature), 1)?);
                    return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
                }
                let ct = types::c_type(type_node)?;
                Ok(format!("({} ){{0}}", ct))
            }

            _ => Err(self.unsupported_with_context(&format!("expression {:?}", expr))),
        }
    }

    fn enum_variant_constructor(
        &mut self,
        enum_name: &str,
        variant_name: &str,
        values: Vec<(String, Expr)>,
    ) -> Result<Option<String>, String> {
        let expected_c_name = self.current_expected_type.as_ref().and_then(|ty| {
            ty.type_name()
                .map(|name| name.rsplit("::").next().unwrap_or(name))
                .filter(|name| *name == enum_name)
                .and_then(|_| types::c_type(ty).ok())
        });
        let def = expected_c_name
            .as_ref()
            .and_then(|name| self.enums.iter().find(|def| def.name == *name))
            .or_else(|| {
                let mut candidates = self.enums.iter().filter(|def| def.source_name == enum_name);
                let candidate = candidates.next()?;
                candidates.next().is_none().then_some(candidate)
            })
            .cloned();
        let Some(def) = def else {
            return Ok(None);
        };
        let Some(variant) = def
            .variants
            .iter()
            .find(|variant| variant.name == variant_name)
            .cloned()
        else {
            return Ok(None);
        };

        let initializers = match &variant.payload {
            EnumVariantPayload::None => {
                if !values.is_empty() {
                    return Err(format!(
                        "enum variant `{}::{}` does not accept payload values",
                        enum_name, variant_name
                    ));
                }
                Vec::new()
            }
            EnumVariantPayload::Tuple(field_types) => {
                if values.len() != field_types.len() {
                    return Err(format!(
                        "enum variant `{}::{}` expects {} payload values, got {}",
                        enum_name,
                        variant_name,
                        field_types.len(),
                        values.len()
                    ));
                }
                values
                    .into_iter()
                    .enumerate()
                    .map(|(index, (_, value))| Ok((index.to_string(), self.visit_expr(&value)?)))
                    .collect::<Result<Vec<_>, String>>()?
            }
            EnumVariantPayload::Struct(fields) => {
                let mut initializers = Vec::new();
                for (field_name, value) in values {
                    if !fields.iter().any(|field| field.name == field_name) {
                        return Err(format!(
                            "unknown payload field `{}::{}`",
                            variant_name, field_name
                        ));
                    }
                    initializers.push((field_name, self.visit_expr(&value)?));
                }
                initializers
            }
        };

        let mut initializer_list = vec![format!(".tag = {}_{}", def.name, variant_name)];
        initializer_list.extend(
            initializers
                .into_iter()
                .map(|(field, value)| format!(".{}_{} = {}", variant_name, field, value)),
        );
        Ok(Some(format!(
            "(({}){{{}}})",
            def.name,
            initializer_list.join(", ")
        )))
    }

    fn expected_enum_source_name(&self) -> Option<String> {
        self.current_expected_type
            .as_ref()
            .and_then(BaseType::type_name)
            .map(|name| name.rsplit("::").next().unwrap_or(name).to_string())
    }

    fn visit_generic_enum_method(
        &mut self,
        object: &Expr,
        method: &str,
        args: &[Expr],
    ) -> Result<Option<String>, String> {
        let Some(object_type) = self.expr_type(object) else {
            return Ok(None);
        };
        let enum_c_name = types::c_type(&object_type)?;
        let Some(enum_def) = self
            .enums
            .iter()
            .find(|def| def.name == enum_c_name)
            .cloned()
        else {
            return Ok(None);
        };
        let method_supported = match enum_def.source_name.as_str() {
            "Option" => matches!(
                method,
                "is_some" | "is_Some" | "is_none" | "is_None" | "get" | "get_or" | "unwrap_or"
            ),
            "Result" => matches!(
                method,
                "is_ok"
                    | "is_Ok"
                    | "is_err"
                    | "is_Err"
                    | "get"
                    | "get_err"
                    | "get_or"
                    | "unwrap_or"
            ),
            _ => false,
        };
        if !method_supported {
            return Ok(None);
        }
        let predicate_variant = match (enum_def.source_name.as_str(), method) {
            ("Option", "is_some" | "is_Some") | ("Result", "is_ok" | "is_Ok") => {
                enum_def.variants.first()
            }
            ("Option", "is_none" | "is_None") | ("Result", "is_err" | "is_Err") => {
                enum_def.variants.get(1)
            }
            _ => None,
        };
        if let Some(variant) = predicate_variant {
            let object_code = self.visit_expr(object)?;
            let receiver = if matches!(object, Expr::This) {
                object_code
            } else {
                format!("&({})", object_code)
            };
            let tag = self.enum_variant_tag(&enum_c_name, &variant.name)?;
            return Ok(Some(format!("(({})->tag == {})", receiver, tag)));
        }
        let expects_fallback = matches!(method, "get_or" | "unwrap_or");
        if args.len() > usize::from(expects_fallback) {
            return Err(format!(
                "C99 generic enum method `{}.{}` accepts at most {} argument(s)",
                enum_def.source_name,
                method,
                usize::from(expects_fallback)
            ));
        }
        if !expects_fallback && !args.is_empty() {
            return Err(format!(
                "C99 generic enum method `{}.{}` does not accept arguments",
                enum_def.source_name, method
            ));
        }

        let object_code = self.visit_expr(object)?;
        let receiver = if matches!(object, Expr::This) {
            object_code
        } else {
            format!("&({})", object_code)
        };
        let mut call_args = vec![receiver];
        if expects_fallback {
            if let Some(fallback) = args.first() {
                call_args.push(self.visit_expr(fallback)?);
            } else {
                let value_type = enum_def.generic_args.first().ok_or_else(|| {
                    format!(
                        "generic enum `{}` has no concrete value type",
                        enum_def.source_name
                    )
                })?;
                call_args.push(format!("(({}){{0}})", types::c_type(value_type)?));
            }
        }
        Ok(Some(format!(
            "{}__{}({})",
            enum_c_name,
            method,
            call_args.join(", ")
        )))
    }

    /// Handles function/method calls, including println/print lowering.
    fn visit_call(&mut self, callee: &Expr, args: &[Expr]) -> Result<String, String> {
        // Compile-time guard: @compile intrinsics must not reach the backend.
        if let Expr::NamespaceAccess { namespace, .. } = callee
            && namespace == "@compile"
        {
            return Err(format!(
                "compile-time function reached the C backend: @compile::{}",
                call_name(callee).unwrap_or_else(|| "unknown".to_string())
            ));
        }
        if let Expr::PropertyAccess { object, property } = callee
            && property == "printable"
            && args.is_empty()
            && let Expr::Call {
                callee: type_callee,
                args: type_args,
                ..
            } = &**object
            && matches!(&**type_callee, Expr::Identifier(name) if name == "typeof")
            && let Some(Expr::Identifier(name)) = type_args.first()
            && let Some(value_type) = self.var_types.get(name)
        {
            return Ok(crate::middle_end::interpreter::fast_type::FastType::new(
                value_type.clone(),
            )
            .printable()
            .to_string());
        }
        // println / print interception.
        if let Some(fname) = call_name(callee) {
            if fname == "println" || fname.ends_with("::println") || fname.ends_with("__println") {
                return self.emit_println(args, true);
            }
            if fname == "print" || fname.ends_with("::print") || fname.ends_with("__print") {
                return self.emit_println(args, false);
            }
        }

        if let Expr::Identifier(name) = callee
            && let Some(template) = self.resolve_generic_variadic_template(name)
        {
            return self.visit_generic_variadic_call(&template, args);
        }

        if let Expr::Identifier(variant) = callee
            && let Some(enum_name) = self.expected_enum_source_name()
            && self.enums.iter().any(|def| {
                def.source_name == enum_name
                    && def.variants.iter().any(|item| item.name == *variant)
            })
        {
            let values = args
                .iter()
                .enumerate()
                .map(|(index, value)| (index.to_string(), value.clone()))
                .collect();
            if let Some(constructor) = self.enum_variant_constructor(&enum_name, variant, values)? {
                return Ok(constructor);
            }
        }

        // Method call: `obj.method(args)`.
        if let Expr::PropertyAccess { object, property } = callee {
            if let Some(lowered) = self.visit_generic_enum_method(object, property, args)? {
                return Ok(lowered);
            }
            if property == "as_str" && args.is_empty() {
                let object_type = self.expr_type(object).ok_or_else(|| {
                    "C99 cannot determine the concrete type for `as_str()`".to_string()
                })?;
                let object_code = self.visit_expr(object)?;
                match &object_type {
                    BaseType::Str | BaseType::UStr => return Ok(object_code),
                    BaseType::Array { base_type, .. }
                        if matches!(base_type.as_ref(), BaseType::Char | BaseType::UChar) =>
                    {
                        return Ok(object_code);
                    }
                    BaseType::Bool => {
                        return Ok(format!("(({}) ? \"true\" : \"false\")", object_code));
                    }
                    BaseType::Int(_) | BaseType::ISize => {
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::AsStr);
                        return Ok(format!(
                            "__fl_as_str_primitive((__fl_as_str_value){{.signed_value = (long long)({})}}, 0)",
                            object_code
                        ));
                    }
                    BaseType::UInt(_) | BaseType::USize => {
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::AsStr);
                        return Ok(format!(
                            "__fl_as_str_primitive((__fl_as_str_value){{.unsigned_value = (unsigned long long)({})}}, 1)",
                            object_code
                        ));
                    }
                    BaseType::Float(_) => {
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::AsStr);
                        return Ok(format!(
                            "__fl_as_str_primitive((__fl_as_str_value){{.float_value = (double)({})}}, 2)",
                            object_code
                        ));
                    }
                    BaseType::Char | BaseType::UChar => {
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::AsStr);
                        return Ok(format!(
                            "__fl_as_str_primitive((__fl_as_str_value){{.char_value = (char)({})}}, 3)",
                            object_code
                        ));
                    }
                    _ => {}
                }

                let type_name = object_type
                    .blueprint_name()
                    .map(|name| name.to_string())
                    .unwrap_or_default();
                if let Some(signature) = self
                    .fns
                    .iter()
                    .find(|signature| {
                        signature.is_method
                            && signature.impl_target.as_deref() == Some(type_name.as_str())
                            && signature.base_name == "as_str"
                            && signature.params.len() == 1
                    })
                    .cloned()
                {
                    if !self.needed_fns.contains(&signature.c_name)
                        && !self.generic_variadic_packs.is_empty()
                    {
                        self.late_generic_methods.insert(signature.c_name.clone());
                    }
                    self.needed_fns.insert(signature.c_name.clone());
                    let prototype = format!(
                        "{} {}({});",
                        types::c_type(&signature.ret)?,
                        signature.c_name,
                        C99Generator::sig_param_str(&signature)
                    );
                    if !self.generic_variadic_prototypes.contains(&prototype) {
                        self.generic_variadic_prototypes.push(prototype);
                    }
                    let receiver = if matches!(&**object, Expr::This) {
                        object_code
                    } else {
                        format!("&({})", object_code)
                    };
                    return Ok(format!("{}({})", signature.c_name, receiver));
                }
                return Err(format!(
                    "C99 has no `as_str()` implementation for `{:?}`",
                    object_type
                ));
            }
            let obj_code = self.visit_expr(object)?;
            let obj_ty = self.expr_type(object);
            let type_name = obj_ty
                .as_ref()
                .and_then(|t| t.blueprint_name().map(|s| s.to_string()))
                .unwrap_or_default();
            let method_c = format!("{}__{}", type_name, property);
            // Instance method: pass the object as `this`. `this` is already
            // a pointer (`Type* this`), so don't take its address again.
            let this_arg = if matches!(**object, Expr::This) {
                obj_code.clone()
            } else {
                format!("&{}", obj_code)
            };
            let method_sig = self
                .fns
                .iter()
                .find(|signature| {
                    signature.is_method
                        && signature.impl_target.as_deref() == Some(type_name.as_str())
                        && signature.base_name == *property
                })
                .cloned();
            let mut arg_codes = vec![this_arg];
            arg_codes.extend(self.visit_call_args(args, method_sig.as_ref(), 1)?);
            return Ok(format!("{}({})", method_c, arg_codes.join(", ")));
        }

        // Namespace / associated call: `Type::method(args)` or `ns::fn(args)`.
        if let Expr::NamespaceAccess {
            namespace,
            property,
        } = callee
        {
            if let Expr::Identifier(name) = &**property
                && let Some(template) = self
                    .generic_variadic_templates
                    .values()
                    .find(|template| {
                        template.base_name == *name
                            && (template.ns == self.ns_prefix
                                || template.ns.trim_end_matches("__").ends_with(namespace))
                    })
                    .cloned()
            {
                return self.visit_generic_variadic_call(&template, args);
            }
            if let Expr::Identifier(variant) = &**property
                && self.enums.iter().any(|def| {
                    def.source_name == *namespace
                        && def.variants.iter().any(|item| item.name == *variant)
                })
            {
                let values = args
                    .iter()
                    .enumerate()
                    .map(|(index, value)| (index.to_string(), value.clone()))
                    .collect();
                if let Some(constructor) =
                    self.enum_variant_constructor(namespace, variant, values)?
                {
                    return Ok(constructor);
                }
            }
            let prop = self.visit_expr(property)?;
            // File-module functions are collected with bare C names (no
            // namespace prefix); resolve by property name + arity first so
            // qualified calls to imported modules link correctly.
            if let Expr::Identifier(prop_name) = &**property
                && let Some(signature) = self.resolve_fn_sig(prop_name, args.len()).cloned()
            {
                let arg_codes = self.visit_call_args(args, Some(&signature), 0)?;
                return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
            }
            let mut arg_codes = Vec::new();
            for a in args {
                arg_codes.push(self.visit_expr(a)?);
            }
            return Ok(format!("{}__{}({})", namespace, prop, arg_codes.join(", ")));
        }

        if let Expr::Identifier(type_name) = callee
            && let Some(signature) = self.resolve_constructor_sig(type_name, args.len()).cloned()
        {
            let mut arg_codes = vec![format!("&(({}){{0}})", type_name)];
            arg_codes.extend(self.visit_call_args(args, Some(&signature), 1)?);
            return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
        }

        // Regular function call (with overload resolution by arity).
        if let Expr::Identifier(name) = callee
            && let Some(signature) = self.resolve_fn_sig(name, args.len()).cloned()
        {
            let arg_codes = self.visit_call_args(args, Some(&signature), 0)?;
            return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
        }
        let callee_code = self.visit_expr(callee)?;
        let mut arg_codes = Vec::new();
        for a in args {
            arg_codes.push(self.visit_expr(a)?);
        }
        Ok(format!("{}({})", callee_code, arg_codes.join(", ")))
    }

    fn resolve_generic_variadic_template(
        &self,
        name: &str,
    ) -> Option<crate::backend::c::generator::GenericVariadicTemplate> {
        self.generic_variadic_templates
            .get(&format!("{}{}", self.ns_prefix, name))
            .or_else(|| {
                self.generic_variadic_templates
                    .values()
                    .find(|template| template.base_name == name)
            })
            .cloned()
    }

    fn visit_generic_variadic_call(
        &mut self,
        template: &crate::backend::c::generator::GenericVariadicTemplate,
        args: &[Expr],
    ) -> Result<String, String> {
        let values = self.expand_heterogeneous_arguments(args)?;
        let canonical_types = values
            .iter()
            .map(|(_, ty)| ty.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let canonical = format!("{}<{}>", template.c_name, canonical_types);
        let mangled = canonical
            .as_bytes()
            .iter()
            .map(|byte| format!("{:02x}", byte))
            .collect::<String>();
        let c_name = format!("__fl_varg_{}", mangled);

        if self.generic_variadic_instance_names.insert(c_name.clone()) {
            let mut params = Vec::with_capacity(values.len());
            let mut signature_params = Vec::with_capacity(values.len());
            let mut pack_values = Vec::with_capacity(values.len());
            for (index, (_, value_type)) in values.iter().enumerate() {
                let name = format!("__fl_arg_{}", index);
                types::c_type(value_type)?;
                params.push(Param {
                    name: name.clone(),
                    type_node: value_type.clone(),
                    default_value: None,
                    is_variadic: false,
                });
                signature_params.push((name.clone(), value_type.clone()));
                pack_values.push((name, value_type.clone()));
            }
            let signature = crate::backend::c::generator::FnSig {
                c_name: c_name.clone(),
                base_name: template.base_name.clone(),
                ns: template.ns.clone(),
                ret: template.return_type.clone(),
                params: signature_params,
                variadic_index: None,
                default_values: vec![None; values.len()],
                is_method: false,
                impl_target: None,
                is_inline: false,
                module: self.current_module.clone(),
                is_public: false,
            };
            let ret = types::c_type(&template.return_type)?;
            let linkage = if self.current_module.is_empty() {
                "static "
            } else {
                ""
            };
            let prototype = format!(
                "{}{} {}({});",
                linkage,
                ret,
                c_name,
                C99Generator::sig_param_str(&signature)
            );
            if !self.generic_variadic_prototypes.contains(&prototype) {
                self.generic_variadic_prototypes.push(prototype);
            }
            self.needed_fns.insert(c_name.clone());
            self.fns.push(signature);
            self.generic_variadic_instances.push(
                crate::backend::c::generator::GenericVariadicInstance {
                    c_name: c_name.clone(),
                    return_type: template.return_type.clone(),
                    params,
                    body: template.body.clone(),
                    labels: template.labels.clone(),
                    handle_block: template.handle_block.clone(),
                    pack_param_name: template.params[0].name.clone(),
                    pack_values,
                    template_ns: template.ns.clone(),
                },
            );
        }
        Ok(format!(
            "{}({})",
            c_name,
            values
                .iter()
                .map(|(value, _)| value.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    fn expand_heterogeneous_arguments(
        &mut self,
        args: &[Expr],
    ) -> Result<Vec<(String, BaseType)>, String> {
        let mut values = Vec::new();
        for arg in args {
            if let Expr::Spread { operand, .. } = arg {
                if let Expr::Identifier(name) = &**operand
                    && let Some(pack) = self.generic_variadic_packs.get(name)
                {
                    values.extend(pack.iter().cloned());
                    continue;
                }
                if let Expr::ArrayLiteral(elements) = &**operand {
                    for element in elements {
                        let value_type = self.expr_type(element).ok_or_else(|| {
                            "C99 heterogeneous variadic argument has no concrete type".to_string()
                        })?;
                        values.push((self.visit_expr(element)?, value_type));
                    }
                    continue;
                }
                if let Expr::LiteralString(value) | Expr::LiteralUString(value) = &**operand {
                    let source = self.visit_expr(operand)?;
                    for index in 0..value.len() {
                        values.push((format!("({})[{}]", source, index), BaseType::Char));
                    }
                    continue;
                }
                let Some(BaseType::Array { base_type, size }) = self.expr_type(operand) else {
                    return Err(
                        "C99 heterogeneous spread requires a fixed-size array or string literal"
                            .to_string(),
                    );
                };
                let length = match size.as_ref() {
                    Some(Expr::LiteralInt(length)) if *length >= 0 => *length as usize,
                    _ => {
                        return Err(
                            "C99 heterogeneous spread requires a fixed-size array or string literal"
                                .to_string(),
                        );
                    }
                };
                let source = self.visit_expr(operand)?;
                for index in 0..length {
                    values.push((
                        format!("({})[{}]", source, index),
                        base_type.as_ref().clone(),
                    ));
                }
                continue;
            }
            let value_type = self.expr_type(arg).ok_or_else(|| {
                format!(
                    "C99 heterogeneous variadic argument `{}` has no concrete type",
                    arg.as_str()
                )
            })?;
            values.push((self.visit_expr(arg)?, value_type));
        }
        Ok(values)
    }

    pub(crate) fn resolve_constructor_sig(
        &self,
        type_name: &str,
        arg_count: usize,
    ) -> Option<&crate::backend::c::generator::FnSig> {
        let mut candidates = self
            .fns
            .iter()
            .filter(|signature| {
                signature.is_method
                    && signature.impl_target.as_deref() == Some(type_name)
                    && signature.base_name == "init"
            })
            .filter(|signature| {
                let parameters = signature.params.len().saturating_sub(1);
                let defaults = signature.default_values.iter().skip(1);
                let required = defaults.take_while(|default| default.is_none()).count();
                arg_count >= required && arg_count <= parameters
            })
            .collect::<Vec<_>>();
        if let Some(exact) = candidates
            .iter()
            .find(|signature| signature.params.len().saturating_sub(1) == arg_count)
        {
            return Some(*exact);
        }
        if candidates.len() == 1 {
            return candidates.pop();
        }
        None
    }

    /// Finds the function signature matching a call by name and argument count.
    pub(crate) fn resolve_fn_sig(
        &self,
        name: &str,
        arg_count: usize,
    ) -> Option<&crate::backend::c::generator::FnSig> {
        let ns = self.ns_prefix.clone();
        let mut candidates: Vec<&crate::backend::c::generator::FnSig> = self
            .fns
            .iter()
            .filter(|f| {
                f.base_name == name && f.ns == ns && f.impl_target.is_none() && !f.is_method
            })
            .collect();
        if candidates.is_empty() {
            // Cross-module call (via `using`/glob): fall back to any module's
            // function with this name and arity.
            candidates = self
                .fns
                .iter()
                .filter(|f| f.base_name == name && f.impl_target.is_none() && !f.is_method)
                .collect();
        }
        candidates.retain(|signature| {
            let minimum = signature
                .default_values
                .iter()
                .take(signature.variadic_index.unwrap_or(signature.params.len()))
                .take_while(|default| default.is_none())
                .count();
            arg_count >= minimum
                && (signature.variadic_index.is_some() || arg_count <= signature.params.len())
        });
        if candidates.is_empty() {
            return None;
        }
        if let Some(exact) = candidates
            .iter()
            .find(|signature| signature.params.len() == arg_count)
        {
            return Some(exact);
        }
        if candidates.len() == 1 {
            return Some(candidates[0]);
        }
        None
    }

    pub(crate) fn visit_call_args(
        &mut self,
        args: &[Expr],
        signature: Option<&crate::backend::c::generator::FnSig>,
        parameter_offset: usize,
    ) -> Result<Vec<String>, String> {
        let mut codes = Vec::with_capacity(args.len());
        let Some(signature) = signature else {
            for arg in args {
                codes.push(self.visit_expr(arg)?);
            }
            return Ok(codes);
        };
        let variadic_index = signature
            .variadic_index
            .filter(|index| *index >= parameter_offset);
        let fixed_count = variadic_index
            .map(|index| index - parameter_offset)
            .unwrap_or_else(|| {
                args.len()
                    .min(signature.params.len().saturating_sub(parameter_offset))
            });
        for (arg_index, arg) in args.iter().take(fixed_count).enumerate() {
            let expected_type = signature
                .params
                .get(arg_index + parameter_offset)
                .map(|(_, ty)| ty.clone());
            codes.push(self.visit_expr_with_expected_type(arg, expected_type.as_ref())?);
        }
        let expected = variadic_index
            .unwrap_or(signature.params.len())
            .saturating_sub(parameter_offset);
        for arg_index in args.len().min(fixed_count)..expected {
            let param_index = arg_index + parameter_offset;
            let default = signature
                .default_values
                .get(param_index)
                .and_then(Option::as_ref)
                .ok_or_else(|| {
                    format!(
                        "C99 call to `{}` is missing required argument `{}`",
                        signature.base_name, signature.params[param_index].0
                    )
                })?;
            codes.push(self.visit_expr_with_expected_type(
                default,
                signature.params.get(param_index).map(|(_, ty)| ty),
            )?);
        }
        if let Some(variadic_index) = variadic_index {
            let (name, declared_type) = signature
                .params
                .get(variadic_index)
                .ok_or_else(|| "C99 variadic signature has no variadic parameter".to_string())?;
            let element_type = match declared_type {
                BaseType::Array { base_type, .. } => base_type.as_ref(),
                other => other,
            };
            let mut values = Vec::new();
            for arg in args.iter().skip(fixed_count) {
                match arg {
                    Expr::Spread { operand, .. } => {
                        values.extend(self.expand_fixed_spread(operand, element_type)?);
                    }
                    value => {
                        values.push(self.visit_expr_with_expected_type(value, Some(element_type))?)
                    }
                }
            }
            let element_c_type = types::c_type(element_type)?;
            if values.is_empty() {
                codes.push("NULL".to_string());
            } else {
                codes.push(format!("(({}[]){{{}}})", element_c_type, values.join(", ")));
            }
            codes.push(values.len().to_string());
            let _ = name;
        }
        Ok(codes)
    }

    fn expand_fixed_spread(
        &mut self,
        operand: &Expr,
        expected_type: &BaseType,
    ) -> Result<Vec<String>, String> {
        if let Expr::ArrayLiteral(elements) = operand {
            return elements
                .iter()
                .map(|element| self.visit_expr_with_expected_type(element, Some(expected_type)))
                .collect();
        }
        if let Expr::LiteralString(value) | Expr::LiteralUString(value) = operand {
            if *expected_type != BaseType::Char {
                return Err(format!(
                    "C99 variadic string spread requires `char` elements, found `{}`",
                    expected_type.as_str()
                ));
            }
            let source = self.visit_expr(operand)?;
            return Ok((0..value.len())
                .map(|index| format!("({})[{}]", source, index))
                .collect());
        }
        let length = match self.expr_type(operand) {
            Some(BaseType::Array { base_type, size }) if *base_type == *expected_type => {
                match size.as_ref() {
                    Some(Expr::LiteralInt(length)) if *length >= 0 => *length as usize,
                    _ => {
                        return Err(
                            "C99 variadic spread requires a fixed-size array or string literal"
                                .to_string(),
                        );
                    }
                }
            }
            Some(BaseType::Array { base_type, .. }) => {
                return Err(format!(
                    "C99 variadic spread has element type `{}`, expected `{}`",
                    base_type.as_str(),
                    expected_type.as_str()
                ));
            }
            Some(other) => {
                return Err(format!(
                    "C99 variadic spread requires a fixed-size array or string literal, found `{}`",
                    other.as_str()
                ));
            }
            None => {
                return Err(
                    "C99 variadic spread requires a fixed-size array or string literal".to_string(),
                );
            }
        };
        let source = self.visit_expr(operand)?;
        Ok((0..length)
            .map(|index| format!("({})[{}]", source, index))
            .collect())
    }

    /// Lowers println/print to a printf call with canonical argument casts so
    /// that `-Werror=format` is satisfied regardless of the underlying C type.
    fn emit_println(&mut self, args: &[Expr], newline: bool) -> Result<String, String> {
        let mut fmt = String::new();
        let mut arg_codes = Vec::new();
        for a in args {
            let (code, spec) = self.printf_arg(a)?;
            fmt.push_str(spec);
            arg_codes.push(code);
        }
        let mut c_fmt = escape_c_string(&fmt);
        if newline {
            // Single backslash-n in the C source: the C compiler turns it into
            // a real newline before printf sees it.
            c_fmt.push_str("\\n");
        }
        if args.is_empty() {
            return Ok(format!("printf(\"{}\")", c_fmt));
        }
        Ok(format!("printf(\"{}\", {})", c_fmt, arg_codes.join(", ")))
    }

    /// Renders an expression as a printf argument with a matching format
    /// specifier, inserting a cast to the canonical promoted type.
    fn printf_arg(&mut self, expr: &Expr) -> Result<(String, &'static str), String> {
        let code = self.visit_expr(expr)?;
        let cat = self.expr_printf_category(expr);
        Ok(match cat {
            PrintfCat::Str => (code, "%s"),
            PrintfCat::Float => (format!("(double)({})", code), "%g"),
            PrintfCat::Bool => (format!("(({}) ? \"true\" : \"false\")", code), "%s"),
            PrintfCat::Char => (format!("(int)({})", code), "%c"),
            PrintfCat::Unsigned => (format!("(unsigned long long)({})", code), "%llu"),
            PrintfCat::Signed => (format!("(long long)({})", code), "%lld"),
        })
    }

    /// Classifies an expression for printf formatting.
    fn expr_printf_category(&self, expr: &Expr) -> PrintfCat {
        match expr {
            Expr::LiteralString(_) | Expr::LiteralUString(_) => PrintfCat::Str,
            Expr::LiteralFloat(_) => PrintfCat::Float,
            Expr::LiteralBool(_) => PrintfCat::Bool,
            Expr::LiteralChar(_) | Expr::LiteralUChar(_) => PrintfCat::Char,
            Expr::LiteralUInt(_) => PrintfCat::Unsigned,
            Expr::LiteralInt(_) => PrintfCat::Signed,
            Expr::Identifier(name) => {
                if let Some(bt) = self.var_types.get(name) {
                    return base_type_printf_cat(bt);
                }
                PrintfCat::Signed
            }
            Expr::Cast { target_type, .. } => base_type_printf_cat(target_type),
            Expr::Call { callee, args, .. } => {
                if let Some(return_type) = self.expr_type(expr) {
                    return base_type_printf_cat(&return_type);
                }
                if let Some(name) = call_name(callee) {
                    let base = name.rsplit("::").next().unwrap_or(name.as_str());
                    if let Some(sig) = self.resolve_fn_sig(base, args.len()) {
                        return base_type_printf_cat(&sig.ret);
                    }
                }
                PrintfCat::Signed
            }
            Expr::BinaryOp {
                operator,
                left,
                right,
                ..
            } => match operator.as_str() {
                "==" | "!=" | "<" | "<=" | ">" | ">=" | "&&" | "||" => PrintfCat::Bool,
                _ => {
                    let lc = self.expr_printf_category(left);
                    let rc = self.expr_printf_category(right);
                    if lc == PrintfCat::Float || rc == PrintfCat::Float {
                        PrintfCat::Float
                    } else if lc == PrintfCat::Unsigned || rc == PrintfCat::Unsigned {
                        PrintfCat::Unsigned
                    } else {
                        PrintfCat::Signed
                    }
                }
            },
            Expr::UnaryOp { operator, operand } => {
                if operator == "!" {
                    PrintfCat::Bool
                } else {
                    self.expr_printf_category(operand)
                }
            }
            Expr::PropertyAccess { .. } => self
                .expr_type(expr)
                .map(|bt| base_type_printf_cat(&bt))
                .unwrap_or(PrintfCat::Signed),
            _ => PrintfCat::Signed,
        }
    }

    /// Best-effort type of an expression (for method call lowering).
    pub(crate) fn expr_type(&self, expr: &Expr) -> Option<BaseType> {
        match expr {
            Expr::LiteralInt(_) => Some(BaseType::Int(Size::S32)),
            Expr::LiteralUInt(_) => Some(BaseType::UInt(Size::S32)),
            Expr::LiteralFloat(_) => Some(BaseType::Float(Size::S64)),
            Expr::LiteralString(_) | Expr::LiteralUString(_) => Some(BaseType::Str),
            Expr::LiteralBool(_) => Some(BaseType::Bool),
            Expr::LiteralChar(_) => Some(BaseType::Char),
            Expr::LiteralUChar(_) => Some(BaseType::UChar),
            Expr::Identifier(name) => self.var_types.get(name).cloned(),
            Expr::This => self.impl_target.as_ref().map(|t| BaseType::Struct {
                name: t.clone(),
                fields: Box::default(),
                methods: Box::default(),
                generics: Vec::new(),
            }),
            Expr::UnaryOp { operator, operand } => {
                if operator == "!" {
                    Some(BaseType::Bool)
                } else {
                    self.expr_type(operand)
                }
            }
            Expr::Call { callee, args, .. } => {
                if let Expr::PropertyAccess { object, property } = &**callee
                    && let Some(object_type) = self.expr_type(object)
                {
                    if property == "as_str" {
                        if matches!(
                            object_type,
                            BaseType::Str
                                | BaseType::UStr
                                | BaseType::Int(_)
                                | BaseType::UInt(_)
                                | BaseType::ISize
                                | BaseType::USize
                                | BaseType::Float(_)
                                | BaseType::Char
                                | BaseType::UChar
                                | BaseType::Bool
                        ) || matches!(
                            &object_type,
                            BaseType::Array { base_type, .. }
                                if matches!(base_type.as_ref(), BaseType::Char | BaseType::UChar)
                        ) {
                            return Some(BaseType::Str);
                        }
                        let type_name = object_type
                            .blueprint_name()
                            .map(|name| name.to_string())
                            .unwrap_or_default();
                        if let Some(signature) = self.fns.iter().find(|signature| {
                            signature.is_method
                                && signature.impl_target.as_deref() == Some(type_name.as_str())
                                && signature.base_name == "as_str"
                        }) {
                            return Some(signature.ret.clone());
                        }
                    }
                    let (source_name, generic_args): (&str, &[BaseType]) = match &object_type {
                        BaseType::Blueprint { name, generics, .. }
                        | BaseType::Enum { name, generics, .. } => (
                            name.rsplit("::").next().unwrap_or(name),
                            generics.as_slice(),
                        ),
                        _ => ("", &[]),
                    };
                    let generics = types::generic_enum_args(source_name, generic_args);
                    let value_type = generics.first().cloned();
                    match (source_name, property.as_str()) {
                        ("Option", "is_some" | "is_Some" | "is_none" | "is_None")
                        | ("Result", "is_ok" | "is_Ok" | "is_err" | "is_Err") => {
                            return Some(BaseType::Bool);
                        }
                        ("Option" | "Result", "get") => {
                            if let Some(value_type) = value_type {
                                return Some(BaseType::Tuple(vec![
                                    (Some("val".to_string()), value_type),
                                    (Some("ok".to_string()), BaseType::Bool),
                                ]));
                            }
                        }
                        ("Result", "get_err") => {
                            if let Some(error_type) = generics.get(1) {
                                return Some(BaseType::Tuple(vec![
                                    (Some("err".to_string()), error_type.clone()),
                                    (Some("ok".to_string()), BaseType::Bool),
                                ]));
                            }
                        }
                        ("Option" | "Result", "get_or" | "unwrap_or") => {
                            return value_type;
                        }
                        _ => {}
                    }
                }
                if let Some(name) = call_name(callee) {
                    let base = name.rsplit("::").next().unwrap_or(name.as_str());
                    if let Some(sig) = self.resolve_fn_sig(base, args.len()) {
                        return Some(sig.ret.clone());
                    }
                }
                None
            }
            Expr::Instantiate { target, .. } => match &**target {
                Expr::Identifier(name) => Some(BaseType::Struct {
                    name: name.clone(),
                    fields: Box::default(),
                    methods: Box::default(),
                    generics: Vec::new(),
                }),
                _ => None,
            },
            Expr::PropertyAccess { object, property } => {
                let obj_ty = self.expr_type(object)?;
                match &obj_ty {
                    BaseType::Tuple(fields) => {
                        let names = obj_ty.tuple_field_names();
                        let idx = names.iter().position(|n| n == property)?;
                        Some(fields[idx].1.clone())
                    }
                    BaseType::Struct { name, fields, .. } => {
                        fields.get(property).cloned().or_else(|| {
                            self.structs.iter().find(|s| &s.name == name).and_then(|s| {
                                s.fields
                                    .iter()
                                    .find(|(field_name, _)| field_name == property)
                                    .map(|(_, field_type)| field_type.clone())
                            })
                        })
                    }
                    BaseType::Blueprint { name, .. } => {
                        self.structs.iter().find(|s| &s.name == name).and_then(|s| {
                            s.fields
                                .iter()
                                .find(|(field_name, _)| field_name == property)
                                .map(|(_, field_type)| field_type.clone())
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Lowers a binary operator on a struct operand to a mangled handle call
    /// `Struct__handle(&left, right)`. Returns `None` when the left operand is
    /// not a struct with a matching handle method.
    fn try_struct_binary_op(
        &mut self,
        left: &Expr,
        operator: &str,
        right: &Expr,
    ) -> Result<Option<String>, String> {
        let handle = op_to_handle(operator);
        if matches!(handle, HandleMethods::NotFound) {
            return Ok(None);
        }
        let handle_name = handle.as_str();
        let Some(struct_name) = self.struct_name_of(left) else {
            return Ok(None);
        };
        let Some(c_name) = self.find_handle_c_name(&struct_name, handle_name) else {
            return Ok(None);
        };
        let l = self.visit_expr(left)?;
        let r = self.visit_expr(right)?;
        Ok(Some(format!("{}(&{}, {})", c_name, l, r)))
    }

    /// Lowers a unary operator on a struct operand to a mangled handle call
    /// `Struct__handle(&operand)`. Returns `None` when not applicable.
    fn try_struct_unary_op(
        &mut self,
        operator: &str,
        operand: &Expr,
    ) -> Result<Option<String>, String> {
        let handle_name = match operator {
            "!" => "not",
            "-" => "negate",
            _ => return Ok(None),
        };
        let Some(struct_name) = self.struct_name_of(operand) else {
            return Ok(None);
        };
        let Some(c_name) = self.find_handle_c_name(&struct_name, handle_name) else {
            return Ok(None);
        };
        let o = self.visit_expr(operand)?;
        Ok(Some(format!("{}(&{})", c_name, o)))
    }

    /// Returns the struct/blueprint name of an expression's type, if any.
    pub(crate) fn struct_name_of(&self, expr: &Expr) -> Option<String> {
        self.expr_type(expr)
            .and_then(|t| t.blueprint_name().map(|s| s.to_string()))
    }

    /// Finds the mangled C name of an instance handle method on a struct.
    pub(crate) fn find_handle_c_name(
        &self,
        struct_name: &str,
        handle_name: &str,
    ) -> Option<String> {
        self.fns
            .iter()
            .find(|f| {
                f.impl_target.as_deref() == Some(struct_name)
                    && f.base_name == handle_name
                    && f.params.first().map(|p| p.0.as_str()) == Some("this")
            })
            .map(|f| f.c_name.clone())
    }
}

/// printf argument category for canonical casting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrintfCat {
    Str,
    Float,
    Bool,
    Char,
    Signed,
    Unsigned,
}

/// Maps a FastLang type to a printf category.
fn base_type_printf_cat(bt: &BaseType) -> PrintfCat {
    if types::is_string(bt)
        || matches!(bt, BaseType::Array { base_type, .. } if **base_type == BaseType::Char)
    {
        PrintfCat::Str
    } else if types::is_float(bt) {
        PrintfCat::Float
    } else if types::is_bool(bt) {
        PrintfCat::Bool
    } else if matches!(bt, BaseType::Char | BaseType::UChar) {
        PrintfCat::Char
    } else if types::is_unsigned_int(bt) {
        PrintfCat::Unsigned
    } else {
        PrintfCat::Signed
    }
}

/// Extracts a simple function name from a call callee expression.
fn call_name(callee: &Expr) -> Option<String> {
    match callee {
        Expr::Identifier(n) => Some(n.clone()),
        Expr::NamespaceAccess {
            namespace,
            property,
        } => {
            if let Expr::Identifier(p) = property.as_ref() {
                Some(format!("{}::{}", namespace, p))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn enum_variant_path(expr: &Expr) -> Option<(&str, &str)> {
    match expr {
        Expr::NamespaceAccess {
            namespace,
            property,
        } => match property.as_ref() {
            Expr::Identifier(variant) => Some((namespace.as_str(), variant.as_str())),
            _ => None,
        },
        _ => None,
    }
}

/// Extracts a name from an expression (for instantiation).
pub(crate) fn expr_name(expr: &Expr) -> String {
    match expr {
        Expr::Identifier(n) => n.clone(),
        Expr::NamespaceAccess {
            namespace,
            property,
        } => {
            if let Expr::Identifier(p) = property.as_ref() {
                format!("{}__{}", namespace, p)
            } else {
                namespace.clone()
            }
        }
        _ => "unknown".to_string(),
    }
}

fn format_float(f: f64) -> String {
    if f.fract() == 0.0 && f.is_finite() {
        format!("{:.1}", f)
    } else {
        format!("{}", f)
    }
}

fn escape_c_string(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

fn escape_char(c: char) -> String {
    match c {
        '\\' => "\\\\".to_string(),
        '\'' => "\\'".to_string(),
        '\n' => "\\n".to_string(),
        '\t' => "\\t".to_string(),
        '\r' => "\\r".to_string(),
        _ => c.to_string(),
    }
}
