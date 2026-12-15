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
        let code = result?;
        // `str`/`ustr`/char-buffer values passed to `char[]`/`uchar[]`/`ustr`
        // parameters need runtime conversion to the length-headered layout
        // the callee's `.len`/indexing expects.
        let expr_ty = self.expr_type(expr);
        if let Some(expected) = expected_type
            && let Some(converted) = self.str_buffer_conversion(&code, &expr_ty, expected)
        {
            return Ok(converted);
        }
        // `str` values are `const char*`; assigning/passing them to a mutable
        // pointer target (`char*`, `void*`) discards the qualifier, which
        // -Werror rejects. Cast explicitly — string literals are `char[]`
        // in C anyway, so this is semantics-preserving for FastLang `str`.
        if let Some(expected) = expected_type
            && matches!(
                self.expr_type(expr),
                Some(BaseType::Str) | Some(BaseType::UStr)
            )
            && let Ok(ct) = types::c_type(expected)
            && ct.ends_with('*')
            && !ct.contains("const")
        {
            return Ok(format!("({})({})", ct, code));
        }
        // `void*` boundaries (`unknown`/meta returns and params) coerce
        // scalars through `intptr_t` so -Wint-conversion stays quiet.
        if let Some(expected) = expected_type
            && let Some(ety) = expr_ty.as_ref()
        {
            let is_scalar = |t: &BaseType| {
                matches!(
                    t,
                    BaseType::Int(_)
                        | BaseType::UInt(_)
                        | BaseType::ISize
                        | BaseType::USize
                        | BaseType::Float(_)
                        | BaseType::Char
                        | BaseType::UChar
                        | BaseType::Bool
                        | BaseType::Number
                )
            };
            // `Auto` is an inference placeholder, not a `void*` boundary —
            // the declaration's C type comes from the expression itself.
            if matches!(expected, BaseType::Auto) {
                return Ok(code);
            }
            let expr_ct = types::c_type(ety).ok();
            match (types::c_type(expected).ok().as_deref(), expr_ct.as_deref()) {
                // `void*` value -> scalar target.
                (Some(e), Some("void*")) if is_scalar(expected) => {
                    return Ok(format!("({})(intptr_t)({})", e, code));
                }
                // Scalar value -> `void*` target.
                (Some("void*"), _) if is_scalar(ety) => {
                    return Ok(format!("(void*)(intptr_t)({})", code));
                }
                _ => {}
            }
        }
        Ok(code)
    }

    /// Emits an expression as a C expression string.
    pub(crate) fn visit_expr(&mut self, expr: &Expr) -> Result<String, String> {
        self.visit_expr_inner(expr)
    }

    fn visit_expr_inner(&mut self, expr: &Expr) -> Result<String, String> {
        match expr {
            Expr::LiteralInt(i) => Ok(format!("{}", i)),
            Expr::LiteralUInt(u) => Ok(format!("{}", u)),
            Expr::LiteralFloat(f) => Ok(format_float(*f)),
            Expr::LiteralString(s) => Ok(format!("\"{}\"", escape_c_string(s))),
            // `u"..."` lowers to a length-headered `uint32_t` code-point
            // array (UTF-32), decoded from the UTF-8 source text.
            Expr::LiteralUString(s) => {
                self.runtime_helpers
                    .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                Ok(format!("__fl_ustr_create(\"{}\")", escape_c_string(s)))
            }
            Expr::LiteralBool(b) => Ok(if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }),
            Expr::LiteralChar(c) => Ok(format!("'{}'", escape_char(*c))),
            Expr::LiteralUChar(c) => Ok(format!("(uint32_t)0x{:X}u", c)),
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
            Expr::Default(_) => Err(self.unsupported_with_context("type default")),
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
                // Unicode concatenation: `ustr`/`array<uchar>` operands are
                // length-headered `uint32_t` code-point arrays. `str` and
                // `array<char>` operands are converted to code points so
                // mixed `+` chains produce a `ustr`.
                if operator == "+" {
                    let l_uni = self.expr_is_ustr_like(left);
                    let r_uni = self.expr_is_ustr_like(right);
                    if l_uni || r_uni {
                        let l_ty = self.expr_type(left);
                        let r_ty = self.expr_type(right);
                        let l_ok = Self::ustr_concat_operand_kind(&l_ty).is_some();
                        let r_ok = Self::ustr_concat_operand_kind(&r_ty).is_some();
                        if l_ok && r_ok {
                            let l = self.visit_expr(left)?;
                            let r = self.visit_expr(right)?;
                            let l = self.ustr_concat_operand_code(&l_ty, &l);
                            let r = self.ustr_concat_operand_code(&r_ty, &r);
                            self.runtime_helpers
                                .insert(crate::backend::c::runtime::C99RuntimeHelper::Array);
                            return Ok(format!(
                                "(uint32_t*)__fl_array_concat({}, {}, sizeof(uint32_t))",
                                l, r
                            ));
                        }
                    }
                }
                // Dynamic array concatenation: `arr + [elems]` or
                // `arr + other_arr` produces a new length-headered array.
                if operator == "+" {
                    let left_is_dyn = matches!(
                        self.expr_type(left),
                        Some(BaseType::Array { size, .. }) if size.iter().next().is_none()
                    );
                    let right_is_dyn = matches!(
                        self.expr_type(right),
                        Some(BaseType::Array { size, .. }) if size.iter().next().is_none()
                    ) || matches!(&**right, Expr::ArrayLiteral(_));
                    if left_is_dyn
                        && right_is_dyn
                        && let Some(BaseType::Array { base_type, .. }) = self.expr_type(left)
                        && let Ok(elem_ct) = types::c_type(&base_type)
                    {
                        let l = self.visit_expr(left)?;
                        let r = self.visit_expr(right)?;
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::Array);
                        return Ok(format!(
                            "({}*)__fl_array_concat({}, {}, sizeof({}))",
                            elem_ct, l, r, elem_ct
                        ));
                    }
                }
                // String concatenation: `str + str`, `str + char`, and
                // `char[]` string buffers on either side.
                if operator == "+" {
                    let l_str = self.expr_str_like(left);
                    let r_str = self.expr_str_like(right);
                    let r_char = matches!(
                        self.expr_type(right),
                        Some(BaseType::Char | BaseType::UChar)
                    );
                    if l_str && (r_str || r_char) {
                        let l = self.visit_expr(left)?;
                        let r = self.visit_expr(right)?;
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::StrConcat);
                        if r_str {
                            return Ok(format!(
                                "__fl_str_cat((const char*)({}), (const char*)({}))",
                                l, r
                            ));
                        }
                        // `str + uchar` appends the UTF-8 encoding of the
                        // code point; `str + char` appends the raw byte.
                        if matches!(self.expr_type(right), Some(BaseType::UChar)) {
                            self.runtime_helpers
                                .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                            return Ok(format!(
                                "__fl_str_cat((const char*)({}), __fl_codepoint_str((uint32_t)({})))",
                                l, r
                            ));
                        }
                        return Ok(format!(
                            "__fl_str_cat_char((const char*)({}), (int)({}))",
                            l, r
                        ));
                    }
                    // `str + <non-string>`: FastLang's generic
                    // `array<char>.add<Other>` impl appends `other.as_str()`;
                    // lower to `__fl_str_cat` with the rhs converted to a
                    // C string (primitives via `__fl_as_str_primitive`,
                    // user types via their `as_str`/`display` handle).
                    if l_str
                        && !self.expr_is_ustr_like(left)
                        && !self.expr_str_like(right)
                        && !matches!(
                            self.expr_type(right),
                            Some(BaseType::Char | BaseType::UChar)
                        )
                        && let Some(rhs) = self.expr_to_cstr(right)?
                    {
                        let l = self.visit_expr(left)?;
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::StrConcat);
                        return Ok(format!(
                            "__fl_str_cat((const char*)({}), (const char*)({}))",
                            l, rhs
                        ));
                    }
                }
                // Enum equality: C99 enums lower to `struct { tag; payload… }`
                // so `==` must compare the tag plus every payload field.
                // Propagating the enum type as the expected type also lets
                // variant constructors (`Some(10)`, `None`) resolve.
                if matches!(operator.as_str(), "==" | "!=") {
                    let enum_ty = self
                        .expr_enum_type(left)
                        .or_else(|| self.expr_enum_type(right));
                    if let Some(enum_ty) = enum_ty {
                        let l = self.visit_expr_with_expected_type(left, Some(&enum_ty))?;
                        let r = self.visit_expr_with_expected_type(right, Some(&enum_ty))?;
                        return self.enum_equality_code(&enum_ty, &l, &r, operator == "!=");
                    }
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
                // `-Wsign-compare` rejects mixed signed/unsigned integer
                // comparisons; harmonize both sides to `int64_t` (covers
                // every FastLang integer width in practice).
                if matches!(op, "==" | "!=" | "<" | "<=" | ">" | ">=")
                    && let (Some(l_unsigned), Some(r_unsigned)) = (
                        self.cmp_int_signedness(left),
                        self.cmp_int_signedness(right),
                    )
                    && l_unsigned != r_unsigned
                {
                    return Ok(format!("((int64_t)({}) {} (int64_t)({}))", l, op, r));
                }
                Ok(format!("({} {} {})", l, op, r))
            }

            Expr::Cast {
                expr: inner,
                target_type,
            } => {
                let ct = types::c_type(target_type)?;
                let e = self.visit_expr(inner)?;
                // `ustr`/`array<uchar>` <-> UTF-8 `str` casts go through the
                // runtime converters rather than a C cast.
                let inner_ty = self.expr_type(inner);
                let inner_is_ustr = matches!(inner_ty, Some(BaseType::UStr))
                    || matches!(&inner_ty, Some(BaseType::Array { base_type, .. })
                        if matches!(base_type.as_ref(), BaseType::UChar));
                let inner_is_utf8 = matches!(inner_ty, Some(BaseType::Str))
                    || matches!(&inner_ty, Some(BaseType::Array { base_type, .. })
                        if matches!(base_type.as_ref(), BaseType::Char));
                if inner_is_ustr && matches!(target_type, BaseType::Str) {
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                    return Ok(format!("__fl_ustr_to_utf8((const uint32_t*)({}))", e));
                }
                if inner_is_utf8 && matches!(target_type, BaseType::UStr) {
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                    let conv = if matches!(inner_ty, Some(BaseType::Str)) {
                        format!("__fl_ustr_create((const char*)({}))", e)
                    } else {
                        format!("__fl_charbuf_to_ustr((const char*)({}))", e)
                    };
                    return Ok(conv);
                }
                // Enums lower to tagged structs; `enum_val as int` reads
                // the `.tag` discriminant rather than casting the struct.
                let int_target = matches!(
                    target_type,
                    BaseType::Int(_)
                        | BaseType::UInt(_)
                        | BaseType::USize
                        | BaseType::ISize
                        | BaseType::Char
                        | BaseType::UChar
                        | BaseType::Bool
                );
                let is_enum = int_target
                    && (self.enum_def_for_expr(inner).is_some()
                        || self
                            .expr_type(inner)
                            .and_then(|t| types::c_type(&t).ok())
                            .is_some_and(|n| {
                                self.enums.iter().any(|d| d.name == n || d.source_name == n)
                            }));
                if is_enum {
                    Ok(format!("({})((({})).tag)", ct, e))
                } else if let Some(code) =
                    self.try_handle_cast(inner, inner_ty.as_ref(), target_type, &e)?
                {
                    Ok(code)
                } else {
                    Ok(format!("({})({})", ct, e))
                }
            }

            Expr::BlockExpr {
                statements,
                final_expr,
            } => {
                // `{ stmts; final }` lowers to a GNU statement expression
                // whose last statement yields the value.
                let saved_out = std::mem::take(&mut self.output);
                let saved_indent = self.indent;
                self.indent_level_inc();
                for s in statements {
                    self.visit_stmt(s)?;
                }
                if let Some(fe) = final_expr {
                    let code = self.visit_expr(fe)?;
                    self.emit_line(&format!("{};", code));
                }
                let body_code = std::mem::take(&mut self.output);
                self.output = saved_out;
                self.indent = saved_indent;
                Ok(format!("({{\n{}}})", body_code))
            }

            Expr::InPlaceBlock { body } => {
                // `{{ stmts }}` executes for side effects only; lower to a
                // GNU statement expression `({ ... })` which gcc/clang
                // accept under `-std=c99` without `-pedantic`.
                let saved_out = std::mem::take(&mut self.output);
                let saved_indent = self.indent;
                self.indent_level_inc();
                for s in body {
                    self.visit_stmt(s)?;
                }
                let body_code = std::mem::take(&mut self.output);
                self.output = saved_out;
                self.indent = saved_indent;
                Ok(format!("({{\n{}}})", body_code))
            }

            Expr::Call {
                callee,
                generics,
                args,
            } => self.visit_call(callee, args, generics),

            Expr::PropertyAccess { object, property } => {
                // Collapsed smart-pointer wrappers (`mutRef<T>` etc.) lower
                // to `T*`, so `.ptr` is the pointer itself and `.counter`
                // (the C++-only `shared*` refcount) has no runtime presence.
                if self
                    .expr_type(object)
                    .is_some_and(|t| types::is_pointer_wrapper(&t))
                {
                    if property == "ptr" {
                        return self.visit_expr(object);
                    }
                    if property == "counter" {
                        return Ok("((void*)0)".to_string());
                    }
                }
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
                if property == "len"
                    && let Some(BaseType::Str) = self.expr_type(object)
                {
                    let obj = self.visit_expr(object)?;
                    return Ok(format!("(int64_t)strlen((const char*)({}))", obj));
                }
                if property == "len"
                    && (matches!(self.expr_type(object), Some(BaseType::UStr))
                        || matches!(
                            self.expr_type(object),
                            Some(BaseType::Array { size, .. }) if size.is_none()
                        ))
                {
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::Array);
                    let obj = self.visit_expr(object)?;
                    return Ok(format!("(int64_t)__fl_array_len((const void*)({}))", obj));
                }
                // `this.field` -> `this->field`; `obj.field` -> `obj.field`.
                if matches!(**object, Expr::This) {
                    Ok(format!("this->{}", property))
                } else {
                    let obj = self.visit_expr(object)?;
                    // Pointer-typed receivers (`T*`, dynamic arrays, collapsed
                    // smart pointers) need `->` for field access.
                    let is_ptr = matches!(
                        self.expr_type(object)
                            .map(|t| types::normalize_wrapper_type(&t)),
                        Some(
                            BaseType::RawPointer(_) | BaseType::Address(_) | BaseType::Array { .. }
                        )
                    ) || self
                        .expr_type(object)
                        .and_then(|t| types::c_type(&t).ok())
                        .is_some_and(|ct| ct.ends_with('*'));
                    if is_ptr {
                        Ok(format!("({})->{}", obj, property))
                    } else if matches!(&**object, Expr::UnaryOp { operator, .. } if operator == "*")
                    {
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
                if indices.len() == 1 {
                    self.visit_index_access(object, &indices[0])
                } else {
                    self.visit_multi_index_access(object, indices)
                }
            }

            Expr::HandleCall {
                object,
                handle_name,
                args,
            } => self.visit_handle_call(object, handle_name, args),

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
                // `()` in enum position (e.g. `Option<T> x = ()`) is the
                // `None` variant, not an empty array literal.
                if elems.is_empty()
                    && let Some(et) = self.current_expected_type.clone()
                    && let Ok(ct) = types::c_type(&et)
                    && let Some(def) = self.enums.iter().find(|d| d.name == ct).cloned()
                    && def.variants.iter().any(|v| v.name == "None")
                    && let Some(code) =
                        self.enum_variant_constructor(&def.source_name, "None", Vec::new())?
                {
                    return Ok(code);
                }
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
                // Dynamic array literal: `__fl_array_create(n, sizeof(T),
                // &((T){e0}), ...)` produces a length-headered `T*`.
                // `...spread` operands are already length-headered `T*`;
                // consecutive literal runs become `__fl_array_create` calls
                // and the parts fold through `__fl_array_concat`.
                let has_spread = elems.iter().any(|e| matches!(e, Expr::Spread { .. }));
                let elem_ty = match self.current_expected_type.as_ref() {
                    Some(BaseType::Array { base_type, .. }) => (**base_type).clone(),
                    _ => elems
                        .iter()
                        .find_map(|e| match e {
                            Expr::Spread { operand, .. } => self.expr_type(operand).and_then(|t| {
                                match types::normalize_wrapper_type(&t) {
                                    BaseType::Array { base_type, .. } => Some(*base_type),
                                    _ => None,
                                }
                            }),
                            _ => self.expr_type(e),
                        })
                        .ok_or_else(|| {
                            self.unsupported_with_context(
                                "array literal without a known element type",
                            )
                        })?,
                };
                let elem_ct = types::c_type(&elem_ty)?;
                self.runtime_helpers
                    .insert(crate::backend::c::runtime::C99RuntimeHelper::Array);
                if !has_spread {
                    let mut call = format!(
                        "__fl_array_create((size_t){}, sizeof({})",
                        elems.len(),
                        elem_ct
                    );
                    for e in elems {
                        let code = self.visit_expr(e)?;
                        // `&(T[1]){e}` yields a pointer to a fully-initialized T
                        // for any element type (scalar, pointer, or struct).
                        call.push_str(&format!(", (const void*)&(({}[1]){{{}}})", elem_ct, code));
                    }
                    call.push(')');
                    return Ok(format!("({}*)({})", elem_ct, call));
                }
                // Spread lowering: group literal runs, concat with spreads.
                let mut parts: Vec<String> = Vec::new();
                let mut pending: Vec<&Expr> = Vec::new();
                let flush_pending = |pending: &mut Vec<&Expr>,
                                     parts: &mut Vec<String>,
                                     this: &mut Self|
                 -> Result<(), String> {
                    if pending.is_empty() {
                        return Ok(());
                    }
                    let mut call = format!(
                        "__fl_array_create((size_t){}, sizeof({})",
                        pending.len(),
                        elem_ct
                    );
                    for e in pending.drain(..) {
                        let code = this.visit_expr(e)?;
                        call.push_str(&format!(", (const void*)&(({}[1]){{{}}})", elem_ct, code));
                    }
                    call.push(')');
                    parts.push(format!("({}*)({})", elem_ct, call));
                    Ok(())
                };
                for e in elems {
                    match e {
                        Expr::Spread { operand, .. } => {
                            flush_pending(&mut pending, &mut parts, self)?;
                            parts.push(self.visit_expr(operand)?);
                        }
                        _ => pending.push(e),
                    }
                }
                flush_pending(&mut pending, &mut parts, self)?;
                if parts.is_empty() {
                    return Ok(format!(
                        "({}*)__fl_array_create((size_t)0, sizeof({}))",
                        elem_ct, elem_ct
                    ));
                }
                let mut acc = parts.remove(0);
                for part in parts {
                    acc = format!(
                        "({}*)__fl_array_concat({}, {}, sizeof({}))",
                        elem_ct, acc, part, elem_ct
                    );
                }
                Ok(acc)
            }

            Expr::ArrayAllocate {
                type_node,
                size,
                length,
            } => {
                if length.is_some() {
                    return Err(self.unsupported_with_context(
                        "C99 array allocation from an initializer list",
                    ));
                }
                let elem_ct = types::c_type(type_node)?;
                let count = self.visit_expr(size)?;
                self.runtime_helpers
                    .insert(crate::backend::c::runtime::C99RuntimeHelper::Array);
                Ok(format!(
                    "({}*)__fl_array_alloc(sizeof({}), (size_t)({}))",
                    elem_ct, elem_ct, count
                ))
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
                    // Fields left unspecified take their declared defaults
                    // (`x := 100`), mirroring C++ default member
                    // initializers in aggregate literals.
                    if let Some(defaults) = self.field_defaults.get(&name).cloned() {
                        for (fname, _, def_expr) in defaults {
                            if !inits.iter().any(|(n, _)| n == &fname) {
                                let dv = self.visit_expr(&def_expr)?;
                                inits.push((fname.clone(), format!(".{} = {}", fname, dv)));
                            }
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
                if let Some(signature) = self.resolve_constructor_sig_args(&name, args).cloned() {
                    self.note_called_speculative(&signature.c_name);
                    let mut arg_codes = vec![format!("&(({}){{0}})", name)];
                    arg_codes.extend(self.visit_call_args(args, Some(&signature), 1)?);
                    return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
                }
                Ok(format!("({} ){{0}}", name))
            }

            Expr::New {
                target, type_node, ..
            } => {
                if let BaseType::Array { base_type, size } = type_node {
                    let elem_ct = types::c_type(base_type)?;
                    let count = if let Some(sz) = size.iter().next() {
                        self.visit_expr(sz)?
                    } else if let Expr::ArrayAllocate { size: sz, .. } = &**target {
                        self.visit_expr(sz)?
                    } else {
                        "0".to_string()
                    };
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::Array);
                    return Ok(format!(
                        "({}*)__fl_array_alloc(sizeof({}), (size_t)({}))",
                        elem_ct, elem_ct, count
                    ));
                }
                // `new T[a, b, ...]` heap-allocates a dynamic array
                // initialized with the literal elements (mirrors
                // `new T[]{...}` in the C++ backend).
                if let Expr::ArrayLiteral(elems) = &**target {
                    let elem_ct = types::c_type(type_node)?;
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::Array);
                    let mut parts = Vec::with_capacity(elems.len());
                    for elem in elems {
                        let val =
                            self.visit_expr_with_expected_type(elem, Some(type_node))?;
                        parts.push(format!("&(({}){{{}}})", elem_ct, val));
                    }
                    return Ok(format!(
                        "({}*)__fl_array_create((size_t){}, sizeof({}){})",
                        elem_ct,
                        elems.len(),
                        elem_ct,
                        if parts.is_empty() {
                            String::new()
                        } else {
                            format!(", {}", parts.join(", "))
                        }
                    ));
                }
                // Constructor lookup prefers the lowered C type name of
                // `type_node` (resolves `new node<T>(x)` / `new Box<int32>(5)`
                // to `__fl_struct_*` impl targets) and falls back to the
                // written callee spelling for non-generic types.
                let type_ct = types::c_type(type_node).ok();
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
                if let Some((name, args)) = constructor.as_ref() {
                    let mut lookup_names: Vec<String> = Vec::new();
                    if let Some(ct) = &type_ct {
                        lookup_names.push(ct.clone());
                    }
                    lookup_names.push(name.clone());
                    for lookup in &lookup_names {
                        if let Some(signature) =
                            self.resolve_constructor_sig_args(lookup, args).cloned()
                        {
                            self.note_called_speculative(&signature.c_name);
                            let struct_ct = type_ct.clone().unwrap_or_else(|| lookup.clone());
                            let mut arg_codes = vec![format!("&(({}){{0}})", struct_ct)];
                            arg_codes.extend(self.visit_call_args(args, Some(&signature), 1)?);
                            return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
                        }
                    }
                }
                let ct =
                    type_ct.ok_or_else(|| self.unsupported_with_context("new expression type"))?;
                // No `init` constructor: blueprint/block/label values lower to
                // positional aggregate init, matching the C++ backend's
                // parenthesized `T(a, b)` construction. Structs and enums
                // without a constructor keep `new`'s heap-pointer semantics
                // (`T*`) so assigning them to a `T` declaration is a type
                // error in C as it is in C++.
                match type_node {
                    BaseType::Blueprint { .. } | BaseType::Block { .. } | BaseType::Label { .. } => {
                        if let Some((_, args)) = constructor.as_ref()
                            && let Some((init_code, _)) = self.aggregate_new_code(&ct, args)?
                        {
                            return Ok(init_code);
                        }
                        Ok(format!("({} ){{0}}", ct))
                    }
                    _ => {
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::Heap);
                        Ok(format!(
                            "({}*)__fl_malloc(sizeof({}))",
                            ct, ct
                        ))
                    }
                }
            }

            Expr::Lambda {
                params,
                return_type,
                body,
            } => self.visit_lambda(params, return_type.as_ref(), body),

            Expr::ForeignBlock { kind, chunks } => {
                match kind {
                    // String interpolation (`f"..."` safe/raw blocks) folds
                    // into a `__fl_str_cat` chain; interpolated expressions
                    // are already string-like (`display`/`as_str` results).
                    ForeignKind::Safe | ForeignKind::Raw => {
                        let mut parts: Vec<String> = Vec::new();
                        for chunk in chunks {
                            match chunk {
                                ForeignChunk::Static(s) => {
                                    parts.push(format!(
                                        "\"{}\"",
                                        s.replace('\\', "\\\\")
                                            .replace('"', "\\\"")
                                            .replace('\n', "\\n")
                                            .replace('\r', "\\r")
                                            .replace('\t', "\\t")
                                    ));
                                }
                                ForeignChunk::Interpolation(inner) => {
                                    let code = self.visit_expr(inner)?;
                                    parts.push(format!("(const char*)({})", code));
                                }
                                ForeignChunk::Statements(stmts) => {
                                    for stmt in stmts {
                                        self.visit_stmt(stmt)?;
                                    }
                                }
                            }
                        }
                        if parts.is_empty() {
                            return Ok("\"\"".to_string());
                        }
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::StrConcat);
                        let mut acc = format!("(const char*)({})", parts.remove(0));
                        for part in parts {
                            acc = format!(
                                "__fl_str_cat((const char*)({}), (const char*)({}))",
                                acc, part
                            );
                        }
                        Ok(acc)
                    }
                    ForeignKind::Html | ForeignKind::Json => {
                        Err(self
                            .unsupported_with_context(&format!("foreign block kind `{kind:?}`")))
                    }
                }
            }

            Expr::TokenStream(stream) => {
                Ok(format!("\"{}\"", escape_c_string(&stream.as_str())))
            }

            _ => Err(self.unsupported_with_context(&format!("expression {:?}", expr))),
        }
    }

    /// Lowers a lambda expression to a `static` C function returning a
    /// function pointer. Only non-capturing lambdas are supported (C99 has
    /// no closures); `this` capture is rejected up front.
    fn visit_lambda(
        &mut self,
        params: &[Param],
        return_type: Option<&BaseType>,
        body: &[Stmt],
    ) -> Result<String, String> {
        if body.iter().any(Stmt::uses_this) {
            return Err("C99 backend does not support lambdas capturing `this`".to_string());
        }
        let (sig_params, ret_ty) = self.resolve_lambda_signature(params, return_type, body)?;
        self.lambda_counter += 1;
        let c_name = format!("__fl_lambda_{}", self.lambda_counter);
        self.pending_lambda_defs
            .push(crate::backend::c::generator::LambdaDef {
                c_name: c_name.clone(),
                ret: ret_ty,
                params: sig_params,
                body: body.to_vec(),
            });
        // Prototype goes into the TU's prototype region (recorded before
        // body emission); the definition is flushed at TU end.
        let ret_ct = types::c_type(self.pending_lambda_defs.last().map(|d| &d.ret).unwrap())
            .map_err(|e| format!("{} (in lambda `{}`)", e, c_name))?;
        let param_str = if self
            .pending_lambda_defs
            .last()
            .is_some_and(|d| d.params.is_empty())
        {
            "void".to_string()
        } else {
            self.pending_lambda_defs
                .last()
                .unwrap()
                .params
                .iter()
                .map(|(name, ty)| {
                    types::c_type(ty)
                        .map(|ct| format!("{} {}", ct, name))
                        .map_err(|e| format!("{} (in lambda `{}`)", e, c_name))
                })
                .collect::<Result<Vec<_>, _>>()?
                .join(", ")
        };
        let proto = format!("static {} {}({});\n", ret_ct, c_name, param_str);
        match self.lambda_proto_pos {
            Some(pos) if pos <= self.output.len() => {
                self.output.insert_str(pos, &proto);
            }
            _ => {
                return Err(format!(
                    "C99 lambda `{}` has no prototype insertion point",
                    c_name
                ));
            }
        }
        Ok(c_name)
    }

    /// Resolves a lambda's C signature: explicit param annotations win,
    /// untyped params fall back to the expected `lambda`/`Fn` type at the
    /// use site, then `int64_t`. The return type follows the same order
    /// (annotation → expected → inferred from the body's tail return).
    pub(crate) fn resolve_lambda_signature(
        &mut self,
        params: &[Param],
        return_type: Option<&BaseType>,
        body: &[Stmt],
    ) -> Result<(Vec<(String, BaseType)>, BaseType), String> {
        let expected = self
            .current_expected_type
            .as_ref()
            .map(types::normalize_wrapper_type);
        let (exp_params, exp_ret): (Vec<BaseType>, Option<BaseType>) = match &expected {
            Some(
                BaseType::Lambda {
                    params,
                    return_type,
                    ..
                }
                | BaseType::Fn {
                    params,
                    return_type,
                    ..
                }
                | BaseType::Method {
                    params,
                    return_type,
                    ..
                },
            ) => (
                params.clone(),
                // Generic slots (`T`, `U`) can't lower to C types; body
                // inference produces the concrete type instead.
                Some(return_type.as_ref().clone())
                    .filter(|t| !matches!(t, BaseType::GenericParam(_))),
            ),
            _ => (Vec::new(), None),
        };
        let saved_var_types = self.var_types.clone();
        let mut sig_params: Vec<(String, BaseType)> = Vec::with_capacity(params.len());
        for (index, p) in params.iter().enumerate() {
            let mut pt = p.type_node.clone();
            if matches!(
                pt,
                BaseType::Unknown | BaseType::Auto | BaseType::GenericParam(_)
            ) {
                pt = exp_params
                    .get(index)
                    .filter(|t| !matches!(t, BaseType::GenericParam(_)))
                    .cloned()
                    .unwrap_or(BaseType::Int(Size::S64));
            }
            sig_params.push((p.name.clone(), pt.clone()));
            self.var_types.insert(p.name.clone(), pt);
        }
        let ret_ty = return_type
            .cloned()
            .or(exp_ret)
            .or_else(|| self.infer_lambda_return_type(body))
            .unwrap_or(BaseType::Void);
        self.var_types = saved_var_types;
        Ok((sig_params, ret_ty))
    }

    /// Best-effort return-type inference for a lambda body: the type of the
    /// last `return expr`, or `void` for a bare `return`.
    fn infer_lambda_return_type(&self, body: &[Stmt]) -> Option<BaseType> {
        for stmt in body.iter().rev() {
            match stmt {
                Stmt::ReturnStmt(Some(expr)) => return self.expr_type(expr),
                Stmt::ReturnStmt(None) => return Some(BaseType::Void),
                Stmt::Splice(inner) | Stmt::Block(inner) | Stmt::ThisBlock(inner) => {
                    if let Some(found) = self.infer_lambda_return_type(inner) {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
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
                    .map(|(index, (_, value))| {
                        // Propagate the payload field type so nested
                        // constructors (`Some(Some(9))`) resolve against
                        // the inner enum instantiation, not the outer one.
                        Ok((
                            index.to_string(),
                            self.visit_expr_with_expected_type(&value, field_types.get(index))?,
                        ))
                    })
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
                    let field_ty = fields
                        .iter()
                        .find(|field| field.name == field_name)
                        .map(|field| &field.type_node);
                    let code = self.visit_expr_with_expected_type(&value, field_ty)?;
                    initializers.push((field_name, code));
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

    /// Returns the expression's type when it lowers to a known C99 enum
    /// (matched by the lowered C name, so `Option<int>`-style generics and
    /// `__fl_enum_*` mono names both qualify). The original `BaseType` is
    /// preserved so variant-constructor resolution still sees the source
    /// name (`Option`) and generic arguments.
    fn expr_enum_type(&self, expr: &Expr) -> Option<BaseType> {
        let ty = self.expr_type(expr)?;
        let ct = types::c_type(&ty).ok()?;
        self.enums.iter().any(|def| def.name == ct).then_some(ty)
    }

    /// Resolves an expression that denotes an enum *type* (variant path
    /// `Enum::Variant`, instantiation target, or a type-position identifier
    /// like the `X` in `X[0]`) to its collected `EnumDef`.
    fn enum_def_for_expr(&self, expr: &Expr) -> Option<crate::backend::c::generator::EnumDef> {
        let mut candidates: Vec<String> = Vec::new();
        match expr {
            Expr::NamespaceAccess { namespace, .. } => candidates.push(namespace.clone()),
            Expr::Call { callee, .. } => {
                if let Expr::NamespaceAccess { namespace, .. } = callee.as_ref() {
                    candidates.push(namespace.clone());
                }
            }
            Expr::Instantiate { target, .. } => candidates.push(expr_name(target)),
            Expr::Identifier(name) if !self.var_types.contains_key(name) => {
                // A local variable shadows a same-named enum type.
                candidates.push(name.clone());
            }
            _ => {}
        }
        candidates.iter().find_map(|n| {
            let leaf = n.rsplit("::").next().unwrap_or(n);
            self.enums
                .iter()
                .find(|d| {
                    d.name == *n
                        || d.source_name == *n
                        || d.name == leaf
                        || d.source_name.rsplit("::").next() == Some(leaf)
                })
                .cloned()
        })
    }

    /// Emits a boolean expression comparing two enum values field-by-field:
    /// the `tag` plus every variant payload field. Inactive payload fields
    /// are zero-initialized by the compound-literal constructors, so
    /// comparing all of them is sound. Scalar/pointer payloads use `==`;
    /// aggregate payloads use `memcmp`; nested enums recurse.
    fn enum_equality_code(
        &self,
        enum_ty: &BaseType,
        left: &str,
        right: &str,
        negate: bool,
    ) -> Result<String, String> {
        let c_name = types::c_type(enum_ty)?;
        let def = self
            .enums
            .iter()
            .find(|def| def.name == c_name)
            .or_else(|| {
                self.enums.iter().find(|def| {
                    def.name == enum_ty.type_name().unwrap_or("")
                        || def.source_name == enum_ty.type_name().unwrap_or("")
                })
            })
            .cloned()
            .ok_or_else(|| {
                self.unsupported_with_context(&format!("enum equality for `{}`", c_name))
            })?;
        let mut comparisons = vec![format!("(({}).tag == ({}).tag)", left, right)];
        for variant in &def.variants {
            let payload_fields: Vec<(String, BaseType)> = match &variant.payload {
                EnumVariantPayload::None => Vec::new(),
                EnumVariantPayload::Tuple(types_) => types_
                    .iter()
                    .enumerate()
                    .map(|(i, ty)| (format!("{}_{}", variant.name, i), ty.clone()))
                    .collect(),
                EnumVariantPayload::Struct(fields) => fields
                    .iter()
                    .map(|f| (format!("{}_{}", variant.name, f.name), f.type_node.clone()))
                    .collect(),
            };
            for (field, field_ty) in payload_fields {
                let l_field = format!("({}).{}", left, field);
                let r_field = format!("({}).{}", right, field);
                if matches!(field_ty, BaseType::Enum { .. }) {
                    comparisons
                        .push(self.enum_equality_code(&field_ty, &l_field, &r_field, false)?);
                    continue;
                }
                let field_ct = types::c_type(&field_ty)?;
                let scalar = field_ct.ends_with('*')
                    || matches!(
                        field_ct.as_str(),
                        "bool"
                            | "char"
                            | "int8_t"
                            | "int16_t"
                            | "int32_t"
                            | "int64_t"
                            | "uint8_t"
                            | "uint16_t"
                            | "uint32_t"
                            | "uint64_t"
                            | "size_t"
                            | "float"
                            | "double"
                    );
                if scalar {
                    comparisons.push(format!("({} == {})", l_field, r_field));
                } else {
                    comparisons.push(format!(
                        "(memcmp(&({}), &({}), sizeof(({}))) == 0)",
                        l_field, r_field, l_field
                    ));
                }
            }
        }
        let joined = comparisons.join(" && ");
        if negate {
            Ok(format!("(!({}))", joined))
        } else {
            Ok(format!("({})", joined))
        }
    }

    /// Lowers dynamic enum variant dispatch `Enum[disc](args)` to a nested
    /// ternary over the declared discriminants. Returns `Ok(None)` when
    /// `object` does not name a known enum or no variant has a usable
    /// discriminant, letting the caller fall back to generic call lowering.
    fn visit_enum_dynamic_dispatch(
        &mut self,
        object: &Expr,
        disc: &Expr,
        args: &[Expr],
    ) -> Result<Option<String>, String> {
        let name = match object {
            Expr::Identifier(name) => name.clone(),
            _ => return Ok(None),
        };
        let candidates: Vec<&crate::backend::c::generator::EnumDef> = self
            .enums
            .iter()
            .filter(|def| def.name == name || def.source_name == name)
            .collect();
        if candidates.is_empty() {
            return Ok(None);
        }
        let expected_c = self
            .current_expected_type
            .as_ref()
            .and_then(|ty| types::c_type(ty).ok());
        let def = if candidates.len() == 1 {
            candidates[0].clone()
        } else if let Some(expected) = expected_c.as_deref()
            && let Some(found) = candidates.iter().find(|def| def.name == expected)
        {
            (*found).clone()
        } else {
            candidates[0].clone()
        };
        if !def
            .variants
            .iter()
            .any(|v| !v.is_default && v.discriminant.is_some())
        {
            return Ok(None);
        }

        let disc_code = self.visit_expr(disc)?;
        let disc_len = match self.expr_type(disc) {
            Some(BaseType::Array { .. }) => {
                format!("(size_t)__fl_array_len((const void*)({}))", disc_code)
            }
            _ => format!("(size_t)strlen((const char*)({}))", disc_code),
        };

        let positional_values = || {
            args.iter()
                .enumerate()
                .map(|(index, value)| (index.to_string(), value.clone()))
                .collect::<Vec<_>>()
        };
        let build_ctor = |this: &mut Self, variant_name: &str| -> Result<String, String> {
            this.enum_variant_constructor(&def.source_name, variant_name, positional_values())?
                .ok_or_else(|| format!("no C99 constructor for enum variant `{variant_name}`"))
        };

        let mut branches: Vec<(String, String)> = Vec::new();
        for variant in &def.variants {
            if variant.is_default {
                continue;
            }
            let condition = match variant.discriminant.as_ref() {
                Some(Expr::LiteralString(s)) => {
                    let n = s.len();
                    format!(
                        "(({}) == ({}) && memcmp((const void*)({}), \"{}\", {}) == 0)",
                        disc_len,
                        n,
                        disc_code,
                        escape_c_string(s),
                        n
                    )
                }
                Some(Expr::LiteralInt(v)) => {
                    format!("((int64_t)({}) == (int64_t)({}))", disc_code, v)
                }
                Some(Expr::LiteralUInt(v)) => {
                    format!("((int64_t)({}) == (int64_t)({}))", disc_code, v)
                }
                _ => continue,
            };
            let ctor = build_ctor(self, &variant.name)?;
            branches.push((condition, ctor));
        }
        if branches.is_empty() {
            return Ok(None);
        }

        let fallback = def
            .variants
            .iter()
            .find(|v| v.is_default)
            .or_else(|| def.variants.last())
            .ok_or_else(|| "enum has no variants".to_string())?;
        let mut expr = build_ctor(self, &fallback.name)?;
        for (condition, ctor) in branches.into_iter().rev() {
            expr = format!("(({}) ? ({}) : ({}))", condition, ctor, expr);
        }
        Ok(Some(expr))
    }

    fn expected_enum_source_name(&self) -> Option<String> {
        self.current_expected_type
            .as_ref()
            .and_then(BaseType::type_name)
            .map(|name| name.rsplit("::").next().unwrap_or(name).to_string())
    }

    /// Handles function/method calls, including println/print lowering.
    fn visit_call(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        generics: &[BaseType],
    ) -> Result<String, String> {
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
        // `@c::fast_print*` — explicit clib print entry points declared by
        // `std::fmt`. The C99 backend expands the heterogeneous argument
        // pack into one typed `fast_*print_*` clib call per value (the C
        // functions live in `clib/fmt.c`); the C++ backend emits the
        // variadic templates from `clib/fmt.h` instead.
        if let Expr::NamespaceAccess {
            namespace,
            property,
        } = callee
            && namespace == "@c"
            && let Expr::Identifier(name) = &**property
        {
            return match name.as_str() {
                "fast_print" | "fast_println" | "fast_eprint" | "fast_eprintln" => {
                    self.visit_clib_print(name, args)
                }
                _ => {
                    let mut arg_codes = Vec::with_capacity(args.len());
                    for arg in args {
                        arg_codes.push(self.visit_expr(arg)?);
                    }
                    Ok(format!("{}({})", name, arg_codes.join(", ")))
                }
            };
        }

        // Named executable block call: `counter_block()` resolves to the
        // registered zero-arg thunk (`name -> T { ... }` declarations).
        if let Expr::Identifier(name) = callee
            && let Some((c_name, _)) = self.block_fn_names.get(name)
        {
            if !args.is_empty() {
                return Err(format!(
                    "executable block `{name}` takes no arguments"
                ));
            }
            return Ok(format!("{}()", c_name));
        }

        // `Type(args)` aggregate construction (C++ `T(a, b)`): value-init
        // with positional args plus declared field defaults. Only used
        // when no `init` constructor signature matches.
        if let Expr::Identifier(name) = callee
            && self.structs.iter().any(|s| s.name == name.as_str())
            && self.resolve_constructor_sig_args(name, args).is_none()
            && let Some(code) = self.aggregate_literal_code(name, args)?
        {
            return Ok(code);
        }

        // Function-pointer call: `fp(args)` where `fp` is a variable/param
        // of `lambda`/`Fn` type (lowered to a C function pointer).
        if let Expr::Identifier(name) = callee
            && let Some(ty) = self.var_types.get(name)
            && matches!(
                types::normalize_wrapper_type(ty),
                BaseType::Fn { .. } | BaseType::Lambda { .. } | BaseType::Method { .. }
            )
        {
            let mut codes = Vec::with_capacity(args.len());
            for arg in args {
                codes.push(self.visit_expr(arg)?);
            }
            return Ok(format!("{}({})", name, codes.join(", ")));
        }

        // Meta-type call: `f(args)` where `f: function` erases to `void*`;
        // re-cast to a concrete signature built from the argument types.
        if let Expr::Identifier(name) = callee
            && self
                .var_types
                .get(name)
                .is_some_and(|ty| Self::is_meta_type(&types::normalize_wrapper_type(ty)))
        {
            let mut codes = Vec::with_capacity(args.len());
            let mut param_cts = Vec::with_capacity(args.len());
            for arg in args {
                codes.push(self.visit_expr(arg)?);
                let ct = self
                    .expr_type(arg)
                    .or_else(|| self.print_expr_type(arg))
                    .and_then(|t| types::c_type(&types::normalize_wrapper_type(&t)).ok())
                    .unwrap_or_else(|| "int64_t".to_string());
                param_cts.push(ct);
            }
            let params = if param_cts.is_empty() {
                "void".to_string()
            } else {
                param_cts.join(", ")
            };
            return Ok(format!(
                "((int64_t (*)( {} ))({}))({})",
                params,
                name,
                codes.join(", ")
            ));
        }

        if let Expr::Identifier(name) = callee
            && let Some(template) = self.resolve_generic_variadic_template(name)
        {
            return self.visit_generic_variadic_call(&template, args);
        }

        // Monomorphized generic type constructor: `Box<int32>(args)`.
        if !generics.is_empty()
            && let Expr::Identifier(name) = callee
        {
            for kind in [
                BaseType::Struct {
                    name: name.clone(),
                    fields: Box::new(std::collections::HashMap::new()),
                    methods: Box::new(std::collections::HashMap::new()),
                    generics: generics.to_vec(),
                },
                BaseType::Enum {
                    name: name.clone(),
                    underlying_type: None,
                    variants: Vec::new(),
                    methods: Box::new(std::collections::HashMap::new()),
                    generics: generics.to_vec(),
                },
            ] {
                if let Ok(c_name) = types::c_type(&kind)
                    && let Some(signature) =
                        self.resolve_constructor_sig_args(&c_name, args).cloned()
                {
                    let mut arg_codes = vec![format!("&(({}){{0}})", c_name)];
                    arg_codes.extend(self.visit_call_args(args, Some(&signature), 1)?);
                    return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
                }
            }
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

        // Dynamic enum variant dispatch: `Enum[disc](args)` lowers to a
        // nested ternary over the declared discriminants (pure C99).
        if let Expr::IndexAccess { object, indices } = callee
            && indices.len() == 1
            && let Some(code) = self.visit_enum_dynamic_dispatch(object, &indices[0], args)?
        {
            return Ok(code);
        }

        // Method call: `obj.method(args)`.
        if let Expr::PropertyAccess { object, property } = callee {
            // Non-char dynamic arrays have no primitive `as_str`; they
            // resolve through `impl array<T>` like any other method call.
            let as_str_array_fallback = property == "as_str"
                && args.is_empty()
                && matches!(
                    self.expr_type(object),
                    Some(BaseType::Array { base_type, .. })
                        if !matches!(base_type.as_ref(), BaseType::Char | BaseType::UChar)
                );
            if property == "as_str" && args.is_empty() && !as_str_array_fallback {
                let object_type = self.expr_type(object).ok_or_else(|| {
                    format!(
                        "C99 cannot determine the concrete type for `as_str()` on `{}` (impl_target={:?})",
                        object.as_str(),
                        self.impl_target
                    )
                })?;
                let object_code = self.visit_expr(object)?;
                match &object_type {
                    BaseType::Str => return Ok(object_code),
                    BaseType::UStr => {
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                        return Ok(format!(
                            "__fl_ustr_to_utf8((const uint32_t*)({}))",
                            object_code
                        ));
                    }
                    BaseType::Array { base_type, .. }
                        if matches!(base_type.as_ref(), BaseType::Char) =>
                    {
                        return Ok(object_code);
                    }
                    BaseType::Array { base_type, .. }
                        if matches!(base_type.as_ref(), BaseType::UChar) =>
                    {
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                        return Ok(format!(
                            "__fl_ustr_to_utf8((const uint32_t*)({}))",
                            object_code
                        ));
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
                    BaseType::Char => {
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::AsStr);
                        return Ok(format!(
                            "__fl_as_str_primitive((__fl_as_str_value){{.char_value = (char)({})}}, 3)",
                            object_code
                        ));
                    }
                    BaseType::UChar => {
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                        return Ok(format!(
                            "__fl_codepoint_str((uint32_t)({}))",
                            object_code
                        ));
                    }
                    // `ident` erases to `void*` but its runtime payload is
                    // the identifier's C string name.
                    BaseType::Identifier => {
                        return Ok(format!("(const char*)({})", object_code));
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
                    let receiver = self.receiver_this_code(object, &object_code)?;
                    self.note_called_speculative(&signature.c_name);
                    return Ok(format!("{}({})", signature.c_name, receiver));
                }
                return Err(format!(
                    "C99 has no `as_str()` implementation for `{:?}`",
                    object_type
                ));
            }
            let obj_code = self.visit_expr(object)?;
            let obj_ty = self.expr_type(object);
            let method_sig = obj_ty
                .as_ref()
                .and_then(|t| self.find_method_sig(property, t))
                .cloned();
            // UFCS fallback: `obj.prop(args)` where `prop` is a free
            // function whose first parameter accepts `obj` — mirrors the
            // semantic analyzer's UFCS pass and the C++ backend.
            if method_sig.is_none()
                && let Some(obj_ty_ref) = obj_ty.as_ref()
                && let Some(ufcs) = self.resolve_ufcs_sig(property, obj_ty_ref, args)
            {
                self.note_called_speculative(&ufcs.c_name);
                let receiver = match ufcs.params.first() {
                    Some((_, ty))
                        if matches!(
                            types::normalize_wrapper_type(ty),
                            BaseType::RawPointer(_) | BaseType::Address(_)
                        ) =>
                    {
                        self.receiver_this_code(object, &obj_code)?
                    }
                    _ => obj_code.clone(),
                };
                let mut arg_codes = vec![receiver];
                arg_codes.extend(self.visit_call_args(args, Some(&ufcs), 1)?);
                return Ok(format!("{}({})", ufcs.c_name, arg_codes.join(", ")));
            }
            let method_c = method_sig
                .as_ref()
                .map(|signature| signature.c_name.clone())
                .unwrap_or_else(|| {
                    let c_name = obj_ty
                        .as_ref()
                        .and_then(|t| types::c_type(t).ok())
                        .unwrap_or_default();
                    let type_name = obj_ty
                        .as_ref()
                        .and_then(|t| t.blueprint_name().map(|s| s.to_string()))
                        .unwrap_or_default();
                    let target = if c_name.is_empty() {
                        &type_name
                    } else {
                        &c_name
                    };
                    format!("{}__{}", target, property)
                });
            // Instance method: pass the object as `this`. `this` is already
            // a pointer (`Type* this`); pointer receivers (`mutRef<T>.ptr`)
            // are already the pointee pointer; rvalue receivers (call
            // results like `opt.get_next()`) are materialized through a
            // compound literal since C99 has no statement expressions.
            // Primitive impls (`impl char`, `impl str`) take `this` by
            // value; everything else goes through `receiver_this_code`.
            // Wrapper-typed receivers (`mutRef<T>` etc.) collapse to `T*`,
            // but methods registered on the wrapper blueprint expect
            // `__fl_struct_Wrapper<T>* this` — materialize a temporary
            // wrapper whose `ptr` field carries the collapsed receiver.
            let wrapper_target = obj_ty
                .as_ref()
                .and_then(Self::wrapper_impl_target);
            let mut this_arg = if wrapper_target.as_deref().is_some_and(|target| {
                method_sig
                    .as_ref()
                    .and_then(|sig| sig.impl_target.as_deref())
                    == Some(target)
            }) {
                format!(
                    "&(({}){{ .ptr = ({}) }})",
                    wrapper_target.as_deref().unwrap_or_default(),
                    obj_code
                )
            } else if method_sig.as_ref().is_some_and(|sig| {
                sig.impl_target
                    .as_deref()
                    .is_some_and(crate::backend::c::decl::is_primitive_type_name)
            }) {
                obj_code.clone()
            } else {
                self.receiver_this_code(object, &obj_code)?
            };
            // `str`/`ustr` receivers are `const char*`/`const uchar*` but the
            // `impl array<T>` `this` parameter is a mutable `T*`; an explicit
            // cast keeps `-Wdiscarded-qualifiers` quiet under `-Werror`.
            if let (Some(signature), Some(BaseType::Str | BaseType::UStr)) =
                (&method_sig, &obj_ty)
                && let Some((_, this_ty)) = signature.params.first()
            {
                let this_ct = types::c_type(&types::normalize_wrapper_type(this_ty))
                    .unwrap_or_default();
                if this_ct.trim_end().ends_with('*') && !this_ct.contains("const") {
                    this_arg = format!("(({})({}))", this_ct, this_arg);
                }
            }
            if let Some(signature) = &method_sig {
                self.note_called_speculative(&signature.c_name);
            }
            // When the resolved signature has no leading `this` parameter
            // (e.g. an impl method whose body never uses `this`, lowered as
            // a plain function), the receiver is not passed at all — C++
            // permits `obj.static_method()` syntax for such methods.
            let sig_has_this = method_sig
                .as_ref()
                .is_some_and(|sig| sig.params.first().map(|p| p.0.as_str()) == Some("this"));
            let mut arg_codes = if method_sig.is_some() && !sig_has_this {
                Vec::new()
            } else {
                vec![this_arg]
            };
            arg_codes.extend(self.visit_call_args(
                args,
                method_sig.as_ref(),
                usize::from(sig_has_this),
            )?);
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
                            && crate::backend::c::generator::template_ns_matches(
                                &template.ns,
                                namespace,
                                &self.ns_prefix,
                            )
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
            // Associated constructor: `Type::init(args)` resolves through the
            // same overload machinery as `Type(args)` — the synthetic `this`
            // receiver is materialized as a compound literal.
            let ns_type_name = Some(namespace.as_str());
            let prop_ident = match property.as_ref() {
                Expr::Identifier(name) => Some(name.as_str()),
                _ => None,
            };
            if let (Some(ns_name), Some(prop_name)) = (ns_type_name, prop_ident)
                && prop_name == "init"
                && let Some(signature) = self.resolve_constructor_sig_args(ns_name, args).cloned()
            {
                let mut arg_codes = vec![format!("&(({}){{0}})", ns_name)];
                arg_codes.extend(self.visit_call_args(args, Some(&signature), 1)?);
                self.note_called_speculative(&signature.c_name);
                return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
            }
            // Static/associated method: `Type::name(args)` where the callee
            // signature has no leading `this` parameter. `$name` methods are
            // invoked through their dollar-less spelling (`Type::new`).
            if let (Some(ns_name), Some(prop_name)) = (ns_type_name, prop_ident) {
                let dollar_name = format!("${prop_name}");
                let candidates: Vec<&crate::backend::c::generator::FnSig> = self
                    .fns
                    .iter()
                    .filter(|f| {
                        f.is_method
                            && (f.base_name == prop_name || f.base_name == dollar_name)
                            && f.impl_target.as_deref() == Some(ns_name)
                            && f.params.first().map(|p| p.0.as_str()) != Some("this")
                            && f.params.len() == args.len()
                    })
                    .collect();
                if candidates.len() == 1 {
                    let signature = candidates[0].clone();
                    let arg_codes = self.visit_call_args(args, Some(&signature), 0)?;
                    self.note_called_speculative(&signature.c_name);
                    return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
                }
                // Instance-style associated call: `Type::method(args)` or a
                // monomorphize-rewritten `Type.default()` where the method
                // takes a leading `this` — materialize a zeroed receiver,
                // mirroring the `init` path above.
                let dollar_name = format!("${prop_name}");
                let this_candidates: Vec<&crate::backend::c::generator::FnSig> = self
                    .fns
                    .iter()
                    .filter(|f| {
                        f.is_method
                            && (f.base_name == prop_name || f.base_name == dollar_name)
                            && f.impl_target.as_deref() == Some(ns_name)
                            && f.params.first().map(|p| p.0.as_str()) == Some("this")
                    })
                    .collect();
                let signature = this_candidates
                    .iter()
                    .find(|f| f.params.len() == args.len() + 1)
                    .or_else(|| this_candidates.first());
                if let Some(signature) = signature {
                    let signature = (*signature).clone();
                    let mut arg_codes = vec![format!("&(({}){{0}})", ns_name)];
                    arg_codes.extend(self.visit_call_args(args, Some(&signature), 1)?);
                    self.note_called_speculative(&signature.c_name);
                    return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
                }
            }
            let prop = self.visit_expr(property)?;
            // Qualified module/namespace function: `mod::fn(args)`. Prefer
            // the namespace whose last `__` segment matches (inner
            // `io::open` over module-level `std_io::open`), then fall back
            // to the any-namespace arity resolution.
            if let Expr::Identifier(prop_name) = &**property
                && let Some(signature) = self
                    .resolve_qualified_fn_sig_typed(namespace, prop_name, args)
                    .or_else(|| self.resolve_fn_sig_typed(prop_name, args))
            {
                let arg_codes = self.visit_call_args(args, Some(&signature), 0)?;
                return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
            }
            let mut arg_codes = Vec::new();
            for a in args {
                arg_codes.push(self.visit_expr(a)?);
            }
            let guessed = format!("{}__{}", namespace, prop);
            self.note_called_speculative(&guessed);
            return Ok(format!("{}({})", guessed, arg_codes.join(", ")));
        }

        if let Expr::Identifier(type_name) = callee {
            // `Box(5)` with omitted generic arguments resolves against the
            // monomorphized constructor when the expected type pins the
            // concrete instantiation (`Box<int32> b = Box(5)`); the bare
            // spelling only matches the unsubstituted generic template.
            let mut lookups: Vec<String> = Vec::new();
            if let Some(expected) = self.current_expected_type.as_ref() {
                let expected_base = expected
                    .blueprint_name()
                    .map(|n| n.rsplit("::").next().unwrap_or(n).to_string());
                if expected_base.as_deref() == Some(type_name.as_str())
                    && let Ok(ct) = types::c_type(expected)
                {
                    lookups.push(ct);
                }
            }
            lookups.push(type_name.clone());
            for lookup in &lookups {
                if let Some(signature) = self.resolve_constructor_sig_args(lookup, args).cloned() {
                    self.note_called_speculative(&signature.c_name);
                    let storage = signature
                        .impl_target
                        .clone()
                        .unwrap_or_else(|| lookup.clone());
                    let mut arg_codes = vec![format!("&(({}){{0}})", storage)];
                    arg_codes.extend(self.visit_call_args(args, Some(&signature), 1)?);
                    return Ok(format!("{}({})", signature.c_name, arg_codes.join(", ")));
                }
            }
        }

        // Regular function call (with type-aware overload resolution).
        if let Expr::Identifier(name) = callee
            && let Some(signature) = self.resolve_fn_sig_typed(name, args)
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

    /// Lowers `@c::fast_print*`/`fast_eprint*` calls from `std::fmt` into a
    /// comma-separated sequence of typed `clib/fmt.c` calls — one per
    /// argument — mirroring what the C++ variadic templates do. `*_ln`
    /// variants append the matching `*_nl()` newline call.
    fn visit_clib_print(&mut self, name: &str, args: &[Expr]) -> Result<String, String> {
        let (prefix, newline) = match name {
            "fast_print" => ("fast_print", false),
            "fast_println" => ("fast_print", true),
            "fast_eprint" => ("fast_eprint", false),
            "fast_eprintln" => ("fast_eprint", true),
            _ => unreachable!("visit_clib_print called for {}", name),
        };
        // Spread arguments expand through the heterogeneous pack machinery;
        // plain arguments use their inferred type, falling back to a signed
        // integer print (the historical printf behavior) when the type
        // cannot be recovered — e.g. calls to other variadic templates.
        let mut values: Vec<(String, BaseType)> = Vec::new();
        for arg in args {
            if matches!(arg, Expr::Spread { .. }) {
                let expanded =
                    self.expand_heterogeneous_arguments(std::slice::from_ref(arg), false)?;
                // Spread-expanded values (e.g. `...args` forwarded through
                // `println`) bypass the per-arg display dispatch below, so
                // apply it here to the already-emitted code strings.
                for (code, ty) in expanded {
                    match self.display_print_value(&code, &ty) {
                        Some(pair) => values.push(pair),
                        None => values.push((code, ty)),
                    }
                }
                continue;
            }
            let value_type = self
                .print_expr_type(arg)
                .unwrap_or(BaseType::Int(Size::S32));
            // Struct/enum/blueprint values print through their `display`
            // handle (returns `char[]` -> `char*`), mirroring the C++
            // backend's `operator<<`/`display` path.
            let printable_ty = {
                let mut t = types::normalize_wrapper_type(&value_type);
                while let BaseType::Type(inner) = &t {
                    t = types::normalize_wrapper_type(inner);
                }
                t
            };
            let is_displayable = matches!(
                printable_ty,
                BaseType::Struct { .. } | BaseType::Enum { .. } | BaseType::Blueprint { .. }
            ) || matches!(
                printable_ty,
                BaseType::Array { ref base_type, .. }
                    if !matches!(base_type.as_ref(), BaseType::Char)
            );
            if is_displayable
                && let Some(sig) = self.find_handle_sig(&printable_ty, "display").cloned()
            {
                self.note_called_speculative(&sig.c_name);
                let receiver = self.handle_receiver_code(arg)?;
                values.push((format!("{}({})", sig.c_name, receiver), BaseType::Str));
                continue;
            }
            let code = self.visit_expr(arg)?;
            values.push((code, value_type));
        }
        let mut parts: Vec<String> = Vec::with_capacity(values.len() + 1);
        for (code, ty) in &values {
            parts.push(self.clib_print_value_expr(code, ty, prefix)?);
        }
        if newline {
            parts.push(format!("{}_nl()", prefix));
        }
        if parts.is_empty() {
            return Ok("(void)0".to_string());
        }
        Ok(format!("({})", parts.join(", ")))
    }

    /// Signedness of an expression's C integer type for `-Wsign-compare`
    /// harmonization: `Some(true)` = unsigned, `Some(false)` = signed,
    /// `None` = not a plain integer (floats, pointers, aggregates, unknown).
    /// `(is_unsigned, rank)` of the C type an expression lowers to, used to
    /// predict the signedness of arithmetic results under C's usual
    /// arithmetic conversions: when operands differ in signedness, the
    /// unsigned side wins iff its rank is >= the signed side's.
    fn cmp_int_class(&self, expr: &Expr) -> Option<(bool, u8)> {
        // `.len` lowers to `(int64_t)` / `strlen` — signed, 64-bit rank.
        if let Expr::PropertyAccess { property, .. } = expr
            && property == "len"
        {
            return Some((false, 4));
        }
        match expr {
            Expr::LiteralInt(_) => Some((false, 3)),
            Expr::LiteralChar(_) => Some((false, 1)),
            Expr::LiteralUInt(_) => Some((true, 3)),
            Expr::LiteralUChar(_) => Some((true, 4)),
            Expr::LiteralFloat(_) | Expr::LiteralString(_) | Expr::LiteralUString(_) => None,
            // Arithmetic/bitwise results follow C's usual arithmetic
            // conversions across the operand classes.
            Expr::BinaryOp {
                operator,
                left,
                right,
                ..
            } if matches!(
                operator.as_str(),
                "+" | "-" | "*" | "/" | "%" | "<<" | ">>" | "&" | "|" | "^"
            ) =>
            {
                match (
                    self.cmp_int_class(left),
                    self.cmp_int_class(right),
                ) {
                    (Some((lu, lr)), Some((ru, rr))) => {
                        if lu == ru {
                            Some((lu, lr.max(rr)))
                        } else if lu {
                            // unsigned left vs signed right
                            Some(if lr >= rr { (true, lr) } else { (false, rr) })
                        } else {
                            Some(if rr >= lr { (true, rr) } else { (false, lr) })
                        }
                    }
                    (Some(l), None) | (None, Some(l)) => Some(l),
                    (None, None) => None,
                }
            }
            _ => {
                let rank = |size: &Size| -> u8 {
                    match size {
                        Size::S8 => 1,
                        Size::S16 => 2,
                        Size::S32 => 3,
                        _ => 4,
                    }
                };
                match self.expr_type(expr)? {
                    BaseType::Int(size) => Some((false, rank(&size))),
                    BaseType::ISize => Some((false, 4)),
                    BaseType::UInt(size) => Some((true, rank(&size))),
                    BaseType::USize => Some((true, 4)),
                    BaseType::Bool => Some((false, 0)),
                    BaseType::Char => Some((false, 1)),
                    BaseType::UChar => Some((true, 4)),
                    _ => None,
                }
            }
        }
    }

    fn cmp_int_signedness(&self, expr: &Expr) -> Option<bool> {
        self.cmp_int_class(expr).map(|(unsigned, _)| unsigned)
    }

    /// Infers the type used to pick a `fast_*print_*` clib helper. Falls back to
    /// `expr_type`, then mirrors the historical printf category rules for
    /// operators: comparisons yield `bool`, arithmetic propagates the
    /// widest operand kind (float > unsigned > signed).
    fn print_expr_type(&self, expr: &Expr) -> Option<BaseType> {
        if let Some(ty) = self.expr_type(expr) {
            return Some(ty);
        }
        match expr {
            Expr::BinaryOp {
                operator,
                left,
                right,
                ..
            } => match operator.as_str() {
                "==" | "!=" | "<" | "<=" | ">" | ">=" | "&&" | "||" => Some(BaseType::Bool),
                _ => {
                    let l = self.print_expr_type(left);
                    let r = self.print_expr_type(right);
                    let is_float = |t: &Option<BaseType>| matches!(t, Some(BaseType::Float(_)));
                    let is_unsigned = |t: &Option<BaseType>| {
                        matches!(
                            t,
                            Some(BaseType::UInt(_)) | Some(BaseType::USize) | Some(BaseType::UChar)
                        )
                    };
                    if is_float(&l) || is_float(&r) {
                        Some(BaseType::Float(Size::S64))
                    } else if is_unsigned(&l) || is_unsigned(&r) {
                        Some(BaseType::UInt(Size::S64))
                    } else {
                        match (l, r) {
                            (Some(a), Some(_)) | (Some(a), None) | (None, Some(a)) => Some(a),
                            _ => Some(BaseType::Int(Size::S32)),
                        }
                    }
                }
            },
            Expr::UnaryOp { operator, operand } => {
                if operator == "!" {
                    Some(BaseType::Bool)
                } else {
                    self.print_expr_type(operand)
                }
            }
            _ => None,
        }
    }

    /// Emits a typed `clib/fmt.c` print call (`fast_print_*` or
    /// `fast_eprint_*`, selected by `prefix`) for one print value.
    fn clib_print_value_expr(
        &mut self,
        code: &str,
        ty: &BaseType,
        prefix: &str,
    ) -> Result<String, String> {
        // `ref<T>` borrows print as the pointee value, not the pointer.
        if let BaseType::Blueprint { name, generics, .. }
        | BaseType::Struct { name, generics, .. } = ty
            && name.rsplit("::").next() == Some("ref")
            && let [inner] = generics.as_slice()
        {
            let inner_ct = types::c_type(inner)?;
            return self.clib_print_value_expr(
                &format!("(*({}*)({}))", inner_ct, code),
                inner,
                prefix,
            );
        }
        // Enums lower to tagged structs; printing yields the active
        // variant's source name (`X[0]` prints `A`), matching C++.
        if let Ok(ct) = types::c_type(ty)
            && let Some(def) = self.enums.iter().find(|d| d.name == ct).cloned()
        {
            self.label_counter += 1;
            let tmp = format!("__fl_etmp_{}", self.label_counter);
            let mut arms = String::new();
            for v in &def.variants {
                arms.push_str(&format!(
                    "            case {}_{}: __r = \"{}\"; break;\n",
                    def.name, v.name, v.name
                ));
            }
            let lookup = format!(
                "({{\n                {} {} = ({});\n                const char* __r = \"?\";\n                switch ({}.tag) {{\n{}            }}\n                __r;\n            }})",
                ct, tmp, code, tmp, arms
            );
            return Ok(format!("{}_str((const char*){})", prefix, lookup));
        }
        Ok(match ty {
            BaseType::Str => {
                format!("{}_str((const char*)({}))", prefix, code)
            }
            BaseType::UStr => {
                self.runtime_helpers
                    .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                format!(
                    "{}_str((const char*)__fl_ustr_to_utf8((const uint32_t*)({})))",
                    prefix, code
                )
            }
            BaseType::Bool => format!("{}_bool((int)({}))", prefix, code),
            BaseType::Char => format!("{}_char((int)({}))", prefix, code),
            BaseType::UChar => {
                self.runtime_helpers
                    .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                format!(
                    "{}_str((const char*)__fl_codepoint_str((uint32_t)({})))",
                    prefix, code
                )
            }
            BaseType::Int(_) | BaseType::ISize => {
                format!("{}_i64((long long)({}))", prefix, code)
            }
            BaseType::UInt(_) | BaseType::USize => {
                format!("{}_u64((unsigned long long)({}))", prefix, code)
            }
            BaseType::Float(_) => format!("{}_f64((double)({}))", prefix, code),
            BaseType::Void => format!("{}_str(\"()\")", prefix),
            BaseType::RawPointer(_) | BaseType::Address(_) | BaseType::Type(_) => {
                format!("{}_ptr((const void*)({}))", prefix, code)
            }
            BaseType::Array { base_type, .. }
                if matches!(base_type.as_ref(), BaseType::Char) =>
            {
                format!("{}_str((const char*)({}))", prefix, code)
            }
            BaseType::Array { base_type, .. }
                if matches!(base_type.as_ref(), BaseType::UChar) =>
            {
                self.runtime_helpers
                    .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                format!(
                    "{}_str((const char*)__fl_ustr_to_utf8((const uint32_t*)({})))",
                    prefix, code
                )
            }
            other => {
                return Err(format!(
                    "type `{}` is not printable by the C99 backend",
                    other.as_str()
                ));
            }
        })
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
        let values = self.expand_heterogeneous_arguments(args, true)?;
        let canonical_types = values
            .iter()
            .map(|(_, ty)| ty.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let canonical = format!("{}<{}>", template.c_name, canonical_types);
        let c_name = crate::middle_end::monomorphize::unique_mono_name("__fl_varg_", &canonical);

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
                // Module-owned instances are exported through the module
                // header; main-file instances stay local to the main TU.
                module: if template.module.is_empty() {
                    self.current_module.clone()
                } else {
                    template.module.clone()
                },
                is_public: !template.module.is_empty(),
            };
            let ret = types::c_type(&template.return_type)?;
            let linkage = if self.current_module.is_empty() {
                "static "
            } else {
                ""
            };
            // Main-file instances get a `static` prototype inserted into the
            // main TU; module-owned instances receive an extern prototype in
            // their module header after emission.
            if template.module.is_empty() {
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
            }
            self.needed_fns.insert(c_name.clone());
            self.fns.push(signature);
            self.generic_variadic_instances.push(
                crate::backend::c::generator::GenericVariadicInstance {
                    c_name: c_name.clone(),
                    return_type: template.return_type.clone(),
                    params,
                    body: crate::backend::c::generator::fold_backend_conditionals(&template.body),
                    labels: crate::backend::c::generator::fold_backend_conditionals_in_decls(
                        &template.labels,
                    ),
                    handle_block: crate::backend::c::generator::fold_backend_conditionals_in_decls(
                        &template.handle_block,
                    ),
                    pack_param_name: template.params[0].name.clone(),
                    pack_values,
                    template_ns: template.ns.clone(),
                    template_module: template.module.clone(),
                },
            );
        }
        // `array<char>` parameters lower to `char*`, but arguments may be
        // `const char*` (string literals, const struct fields); an explicit
        // cast keeps `-Wdiscarded-qualifiers` quiet under `-Werror`.
        Ok(format!(
            "{}({})",
            c_name,
            values
                .iter()
                .map(|(value, ty)| match ty {
                    BaseType::Array { base_type, .. }
                        if matches!(base_type.as_ref(), BaseType::Char | BaseType::UChar) =>
                    {
                        let elem_ct = types::c_type(base_type).unwrap_or_else(|_| "char".into());
                        format!("(({}*)({}))", elem_ct, value)
                    }
                    _ => value.clone(),
                })
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    /// Expands call arguments into `(emitted_code, concrete_type)` pairs.
    /// When `default_untyped` is set, arguments whose type cannot be
    /// recovered (e.g. calls to other variadic templates) default to
    /// `int32`, matching the historical printf fallback.
    fn expand_heterogeneous_arguments(
        &mut self,
        args: &[Expr],
        default_untyped: bool,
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
                    _ => match &**operand {
                        // `T x[] = [a, b]` lowers to a dynamic array type but
                        // the declaration recorded its element count.
                        Expr::Identifier(name) => self
                            .array_lengths
                            .get(name)
                            .copied()
                            .ok_or_else(|| {
                                "C99 heterogeneous spread requires a fixed-size array or string literal"
                                    .to_string()
                            })?,
                        _ => {
                            return Err(
                                "C99 heterogeneous spread requires a fixed-size array or string literal"
                                    .to_string(),
                            );
                        }
                    },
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
            let value_type = match self.print_expr_type(arg) {
                Some(ty) => ty,
                None if default_untyped => BaseType::Int(Size::S32),
                None => {
                    return Err(format!(
                        "C99 heterogeneous variadic argument `{}` has no concrete type",
                        arg.as_str()
                    ));
                }
            };
            values.push((self.visit_expr(arg)?, value_type));
        }
        Ok(values)
    }

    /// All `init` overloads compatible with `arg_count` (arity + defaults).
    /// Used by reachability scanning, which lacks argument types and must
    /// mark every plausible overload needed.
    pub(crate) fn constructor_sig_candidates(
        &self,
        type_name: &str,
        arg_count: usize,
    ) -> Vec<&crate::backend::c::generator::FnSig> {
        self.fns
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
            .collect()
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

    /// Monomorphized `__fl_struct_*` impl-target name for smart-pointer
    /// wrapper types (`mutRef<T>`, `pointer<T>`, `unique<T>`, `ref<T>`).
    /// These collapse to `T*` in C99, but their impl methods register
    /// under the wrapper blueprint's monomorphized struct name.
    fn wrapper_impl_target(ty: &BaseType) -> Option<String> {
        if !types::is_pointer_wrapper(ty) {
            return None;
        }
        match ty {
            BaseType::Blueprint { name, generics, .. }
            | BaseType::Struct { name, generics, .. } => Some(
                crate::middle_end::monomorphize::mono_struct_name(name, generics),
            ),
            _ => None,
        }
    }

    /// Finds the method signature for `property` on a receiver of type
    /// `obj_ty`. Candidate impl targets are the lowered C type name (which
    /// resolves monomorphized generics to their `__fl_*` name), the written
    /// blueprint/struct name, and — for pointer/reference receivers such as
    /// `mutRef<T>.ptr` — the same two names of the pointee type.
    pub(crate) fn find_method_sig<'a>(
        &'a self,
        property: &str,
        obj_ty: &BaseType,
    ) -> Option<&'a crate::backend::c::generator::FnSig> {
        let wrapper_impl_target = Self::wrapper_impl_target(obj_ty);
        // Smart-pointer wrappers (`mutRef<T>` etc.) lower to `T*`; method
        // lookup then resolves on the pointee through the RawPointer arm.
        let normalized = types::normalize_wrapper_type(obj_ty);
        let obj_ty = &normalized;
        let mut targets: Vec<String> = Vec::new();
        let push_candidates = |ty: &BaseType, targets: &mut Vec<String>| {
            if let Ok(c_name) = types::c_type(ty) {
                targets.push(c_name);
            }
            if let Some(name) = ty.blueprint_name() {
                targets.push(name.to_string());
            }
        };
        push_candidates(obj_ty, &mut targets);
        if let Some(target) = &wrapper_impl_target {
            targets.push(target.clone());
        }
        // `array<T>` impls monomorphize to `__fl_array_impl_*` targets.
        if let BaseType::Array { base_type, .. } = obj_ty {
            targets.push(crate::middle_end::monomorphize::array_impl_target_name(
                base_type,
            ));
        }
        // `str`/`ustr` are `char*`/`uchar*` at runtime and share the
        // `impl array<T>` method set (`is_empty`, `slice`, `display`, ...).
        match obj_ty {
            BaseType::Str => targets.push(
                crate::middle_end::monomorphize::array_impl_target_name(&BaseType::Char),
            ),
            BaseType::UStr => {
                targets.push(
                    crate::middle_end::monomorphize::array_impl_target_name(&BaseType::UChar),
                );
                targets.push(
                    crate::middle_end::monomorphize::array_impl_target_name(&BaseType::Char),
                );
            }
            _ => {}
        }
        if let BaseType::RawPointer(inner) | BaseType::Address(inner) = obj_ty {
            push_candidates(inner, &mut targets);
        }
        self.fns.iter().find(|signature| {
            signature.is_method
                && signature.base_name == property
                && signature
                    .impl_target
                    .as_deref()
                    .is_some_and(|target| targets.iter().any(|c| c == target))
        })
    }

    /// Lowers `x as T` on a user-defined type through its `cast` handle —
    /// the C++ backend synthesizes an `explicit operator T()` that calls
    /// `cast<T>()`. Returns `Ok(Some(code))` when a `cast` method exists;
    /// generic `cast<T>` declarations are instantiated on demand and queued
    /// for the synthesized-definition drain.
    fn try_handle_cast(
        &mut self,
        inner: &Expr,
        inner_ty: Option<&BaseType>,
        target_type: &BaseType,
        code: &str,
    ) -> Result<Option<String>, String> {
        let Some(ty) = inner_ty else {
            return Ok(None);
        };
        if !matches!(
            ty,
            BaseType::Struct { .. }
                | BaseType::Blueprint { .. }
                | BaseType::Enum { .. }
                | BaseType::Block { .. }
                | BaseType::Label { .. }
        ) {
            return Ok(None);
        }
        // Concrete `cast` method (non-generic).
        if let Some(sig) = self.find_method_sig("cast", ty).cloned() {
            let this_arg = self.receiver_this_code(inner, code)?;
            self.note_called_speculative(&sig.c_name);
            return Ok(Some(format!("{}({})", sig.c_name, this_arg)));
        }
        // Generic `cast<T>`: the middle-end does not instantiate methods on
        // concrete types, so build the instance here.
        let mut keys: Vec<String> = Vec::new();
        if let Some(name) = ty.blueprint_name() {
            keys.push(name.rsplit("::").next().unwrap_or(name).to_string());
        }
        if let Ok(ct) = types::c_type(ty) {
            keys.push(ct.trim_end_matches('*').to_string());
        }
        let decls = keys.iter().find_map(|key| {
            self.generic_method_decls
                .get(&(key.clone(), "cast".to_string()))
                .map(|d| (key.clone(), d.clone()))
        });
        let Some((impl_key, decls)) = decls else {
            return Ok(None);
        };
        let decl = decls.iter().find_map(|decl| {
            if let Decl::FnDecl { generics, .. } = decl
                && generics.len() == 1
                && let BaseType::GenericParam(param) = &generics[0]
            {
                let mut substituted = decl.clone();
                let mut map = std::collections::HashMap::new();
                map.insert(param.clone(), target_type.clone());
                crate::middle_end::monomorphize::subst_decl(&mut substituted, &map);
                Some(substituted)
            } else {
                None
            }
        });
        let Some(decl) = decl else {
            return Ok(None);
        };
        let Decl::FnDecl {
            params,
            return_type,
            ..
        } = &decl
        else {
            return Ok(None);
        };
        let struct_bt = BaseType::Struct {
            name: impl_key.clone(),
            fields: Box::default(),
            methods: Box::default(),
            generics: Vec::new(),
        };
        let mut sig_params: Vec<(String, BaseType)> = Vec::new();
        if decl.is_instance_method() {
            sig_params.push((
                "this".to_string(),
                BaseType::RawPointer(Box::new(struct_bt.clone())),
            ));
        }
        for p in params {
            sig_params.push((p.name.clone(), p.type_node.clone()));
        }
        let target_spelling = sanitize_mono_spelling(&target_type.as_str());
        let dedup_key = format!("{}::cast::{}", impl_key, target_type.as_str());
        let c_name = if let Some(existing) =
            self.generic_method_instance_names.get(&dedup_key)
        {
            existing.clone()
        } else {
            let name = format!(
                "{}__cast_{}",
                sanitize_mono_spelling(&impl_key),
                target_spelling
            );
            self.generic_method_instance_names
                .insert(dedup_key, name.clone());
            self.needed_fns.insert(name.clone());
            self.fns.push(crate::backend::c::generator::FnSig {
                c_name: name.clone(),
                base_name: "cast".to_string(),
                ns: String::new(),
                ret: return_type.clone(),
                params: sig_params,
                variadic_index: None,
                default_values: Vec::new(),
                is_method: true,
                impl_target: Some(impl_key.clone()),
                is_inline: false,
                module: self.current_module.clone(),
                is_public: true,
            });
            self.pending_generic_method_instances
                .push(crate::backend::c::generator::PendingGenericMethodInstance {
                    c_name: name.clone(),
                    decl,
                    impl_target: impl_key.clone(),
                    module: self.current_module.clone(),
                });
            name
        };
        let this_arg = self.receiver_this_code(inner, code)?;
        Ok(Some(format!("{}({})", c_name, this_arg)))
    }

    /// C type name of the *handle owner* for a receiver type: wrapper types
    /// collapse to their pointee's struct name, and pointer receivers unwrap
    /// one level (`T*` -> `T`). This is what `impl_target` strings look like
    /// for `find_handle_c_name`.
    fn handle_owner_name(&self, ty: &BaseType) -> Option<String> {
        let norm = types::normalize_wrapper_type(ty);
        if let BaseType::Array { base_type, .. } = &norm {
            return Some(crate::middle_end::monomorphize::array_impl_target_name(
                base_type,
            ));
        }
        let owner = match &norm {
            BaseType::RawPointer(inner) | BaseType::Address(inner) => types::c_type(inner).ok()?,
            _ => types::c_type(&norm).ok()?,
        };
        let owner = owner.trim_end_matches('*').to_string();
        if owner.is_empty() { None } else { Some(owner) }
    }

    /// Finds a `handle`-block method signature (`drop`, `index_access`, ...)
    /// for receiver type `ty`. `find_handle_c_name` resolves the C function
    /// name; this returns the signature for argument/return inspection.
    pub(crate) fn find_handle_sig<'a>(
        &'a self,
        ty: &BaseType,
        handle_name: &str,
    ) -> Option<&'a crate::backend::c::generator::FnSig> {
        let owner = self.handle_owner_name(ty)?;
        let c_name = self.find_handle_c_name(&owner, handle_name)?;
        self.fns.iter().find(|f| f.c_name == c_name)
    }

    /// Emits `obj->handle_name(args)` / `Type__handle(&obj, args)` for an
    /// explicit `obj-.handle(...)` call. Returns `Err` when no handle
    /// method exists so callers can surface a diagnostic.
    pub(crate) fn visit_handle_call(
        &mut self,
        object: &Expr,
        handle_name: &str,
        args: &[Expr],
    ) -> Result<String, String> {
        let obj_ty = self
            .expr_type(object)
            .or_else(|| self.print_expr_type(object))
            .ok_or_else(|| {
                format!(
                    "cannot resolve receiver type for -.{handle_name}() (on `{}`)",
                    object.as_str()
                )
            })?;
        // `ref.call(args)` on a function reference invokes the referenced
        // function pointer — `mutRef`/`ref`/`pointer` wrappers around `Fn`
        // types collapse to the bare function-pointer type.
        if handle_name == "call"
            && matches!(
                types::normalize_wrapper_type(&obj_ty),
                BaseType::Fn { .. } | BaseType::Lambda { .. } | BaseType::Method { .. }
            )
        {
            let code = self.visit_expr(object)?;
            let mut codes = Vec::with_capacity(args.len());
            for arg in args {
                codes.push(self.visit_expr(arg)?);
            }
            return Ok(format!("{}({})", code, codes.join(", ")));
        }
        // `x-.copy()` on value types is a no-op copy in C99 — primitives,
        // `str`, and pointer-like values are already copied by assignment
        // (mirrors C++ `fastlang_copy`'s fallback branch).
        if handle_name == "copy"
            && args.is_empty()
            && matches!(
                obj_ty,
                BaseType::Int(_)
                    | BaseType::UInt(_)
                    | BaseType::ISize
                    | BaseType::USize
                    | BaseType::Float(_)
                    | BaseType::Char
                    | BaseType::UChar
                    | BaseType::Bool
                    | BaseType::Str
                    | BaseType::UStr
                    | BaseType::RawPointer(_)
                    | BaseType::Address(_)
            )
        {
            return self.visit_expr(object);
        }
        // `{{ expr }}` interpolation lowers to `expr -.display()`; primitives
        // have no `display` handle but render through the same
        // `__fl_as_str_primitive` conversions as `.as_str()` (identity for
        // `str`/`char[]`). Uses `obj_ty` directly since `expr_type` may not
        // resolve every receiver shape (e.g. `count + 8`).
        if handle_name == "display" && args.is_empty() {
            let primitive_display = matches!(
                obj_ty,
                BaseType::Str
                    | BaseType::UStr
                    | BaseType::Bool
                    | BaseType::Int(_)
                    | BaseType::ISize
                    | BaseType::UInt(_)
                    | BaseType::USize
                    | BaseType::Float(_)
                    | BaseType::Char
                    | BaseType::UChar
            ) || matches!(
                &obj_ty,
                BaseType::Array { base_type, .. }
                    if matches!(base_type.as_ref(), BaseType::Char | BaseType::UChar)
            );
            if primitive_display {
                let code = self.visit_expr(object)?;
                match &obj_ty {
                BaseType::Str => return Ok(code),
                BaseType::UStr => {
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                    return Ok(format!(
                        "__fl_ustr_to_utf8((const uint32_t*)({}))",
                        code
                    ));
                }
                BaseType::Array { base_type, .. }
                    if matches!(base_type.as_ref(), BaseType::Char) =>
                {
                    return Ok(code);
                }
                BaseType::Array { base_type, .. }
                    if matches!(base_type.as_ref(), BaseType::UChar) =>
                {
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                    return Ok(format!(
                        "__fl_ustr_to_utf8((const uint32_t*)({}))",
                        code
                    ));
                }
                BaseType::Bool => {
                    return Ok(format!("(({}) ? \"true\" : \"false\")", code));
                }
                BaseType::Int(_) | BaseType::ISize => {
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::AsStr);
                    return Ok(format!(
                        "__fl_as_str_primitive((__fl_as_str_value){{.signed_value = (long long)({})}}, 0)",
                        code
                    ));
                }
                BaseType::UInt(_) | BaseType::USize => {
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::AsStr);
                    return Ok(format!(
                        "__fl_as_str_primitive((__fl_as_str_value){{.unsigned_value = (unsigned long long)({})}}, 1)",
                        code
                    ));
                }
                BaseType::Float(_) => {
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::AsStr);
                    return Ok(format!(
                        "__fl_as_str_primitive((__fl_as_str_value){{.float_value = (double)({})}}, 2)",
                        code
                    ));
                }
                BaseType::Char => {
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::AsStr);
                    return Ok(format!(
                        "__fl_as_str_primitive((__fl_as_str_value){{.char_value = (char)({})}}, 3)",
                        code
                    ));
                }
                BaseType::UChar => {
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                    return Ok(format!(
                        "__fl_codepoint_str((uint32_t)({}))",
                        code
                    ));
                }
                _ => {}
                }
            }
        }
        let sig = self
            .find_handle_sig(&obj_ty, handle_name)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "type has no `{handle_name}` handle method (on `{}`, ty={:?})",
                    object.as_str(),
                    obj_ty
                )
            })?;
        self.note_called_speculative(&sig.c_name);
        let receiver = self.handle_receiver_code(object)?;
        let mut codes = vec![receiver];
        // Handle `this` param occupies arg slot 0; call args map to the
        // remaining signature params (offset 1), with defaults/variadic
        // handled by `visit_call_args`.
        codes.extend(self.visit_call_args(args, Some(&sig), 1)?);
        Ok(format!("{}({})", sig.c_name, codes.join(", ")))
    }

    /// Emits `obj[index]` — plain C indexing for pointer/array receivers,
    /// otherwise the type's `index_access` handle lowered to
    /// `Type__index_access(&obj, idx)` with Option-payload unwrapping driven
    /// by the expected result type.
    pub(crate) fn visit_index_access(
        &mut self,
        object: &Expr,
        index: &Expr,
    ) -> Result<String, String> {
        // `EnumType[N]` selects the variant whose discriminant equals N
        // (`X[0]` -> `((X){.tag = X_A})`), mirroring C++ `static_cast<X>(N)`.
        // Payload fields zero-initialize, matching aggregate semantics.
        if let Expr::LiteralInt(n) = index
            && let Some(def) = self.enum_def_for_expr(object)
            && let Some(variant) = def.variants.iter().find(|v| v.tag == *n).cloned()
        {
            return Ok(format!(
                "(({}){{.tag = {}_{}}})",
                def.name, def.name, variant.name
            ));
        }
        let obj_code = self.visit_expr(object)?;
        let idx_code = self.visit_expr(index)?;
        let obj_ty = self.expr_type(object);
        // Plain C indexing for dynamic arrays, raw pointers, and `str`.
        let is_plain = matches!(
            obj_ty.as_ref().map(types::normalize_wrapper_type),
            Some(
                BaseType::Array { .. }
                    | BaseType::RawPointer(_)
                    | BaseType::Address(_)
                    | BaseType::Str
                    | BaseType::UStr
            )
        );
        if is_plain || obj_ty.is_none() {
            return Ok(format!("{}[{}]", obj_code, idx_code));
        }
        let ty = obj_ty.unwrap();
        let sig = match self.find_handle_sig(&ty, "index_access").cloned() {
            Some(sig) => sig,
            None => return Ok(format!("{}[{}]", obj_code, idx_code)),
        };
        self.note_called_speculative(&sig.c_name);
        let receiver = self.handle_receiver_code(object)?;
        let call = format!("{}({}, {})", sig.c_name, receiver, idx_code);
        let expected = self.current_expected_type.clone();
        Ok(self.unwrap_index_result(&call, &sig.ret, expected.as_ref()))
    }

    /// `obj[i, j, ...]` on handle types lowers to the `index_access`
    /// handle method with one argument per index (`mat[3, 7]` →
    /// `Matrix__index_access(&mat, 3, 7)`).
    pub(crate) fn visit_multi_index_access(
        &mut self,
        object: &Expr,
        indices: &[Expr],
    ) -> Result<String, String> {
        let obj_ty = self
            .expr_type(object)
            .ok_or_else(|| self.unsupported_with_context("multi-dimensional index access"))?;
        let sig = self
            .find_handle_sig(&obj_ty, "index_access")
            .cloned()
            .ok_or_else(|| self.unsupported_with_context("multi-dimensional index access"))?;
        self.note_called_speculative(&sig.c_name);
        let receiver = self.handle_receiver_code(object)?;
        let mut args = vec![receiver];
        for idx in indices {
            args.push(self.visit_expr(idx)?);
        }
        let call = format!("{}({})", sig.c_name, args.join(", "));
        let expected = self.current_expected_type.clone();
        Ok(self.unwrap_index_result(&call, &sig.ret, expected.as_ref()))
    }

    /// Unwraps `Option<T>` payloads / pointer wrappers produced by
    /// `index_access` when the surrounding context expects the element type.
    /// `expected` is `None` when unknown (leave the raw handle result).
    fn unwrap_index_result(
        &self,
        code: &str,
        from: &BaseType,
        expected: Option<&BaseType>,
    ) -> String {
        let mut out = code.to_string();
        let mut ty = types::normalize_wrapper_type(from);
        let expected_ct =
            expected.and_then(|e| types::c_type(&types::normalize_wrapper_type(e)).ok());
        let current_ct = types::c_type(&ty).ok();
        if expected_ct.is_some() && expected_ct == current_ct {
            return out;
        }
        // Option<T> -> T payload (`.Some_0`)
        if let BaseType::Enum { name, generics, .. } = &ty
            && name.rsplit("::").next() == Some("Option")
            && let Some(payload) = generics.first()
        {
            out = format!("(({}).Some_0)", out);
            ty = payload.clone();
        }
        // mutRef<T>/pointer<T> collapsed to `T*` -> deref to `T`
        if let BaseType::RawPointer(inner) = types::normalize_wrapper_type(&ty)
            && expected_ct.is_some()
            && types::c_type(&inner).ok().as_deref() == expected_ct.as_deref()
        {
            out = format!("(*({}))", out);
        }
        out
    }

    /// Finds the function signature matching a call by name and argument count.
    pub(crate) fn resolve_fn_sig(
        &self,
        name: &str,
        arg_count: usize,
    ) -> Option<&crate::backend::c::generator::FnSig> {
        let ns = self.ns_prefix.clone();
        self.resolve_fn_sig_ns(name, arg_count, &ns)
    }

    /// `resolve_fn_sig` variant that takes the namespace explicitly so
    /// declaration-body collection can track nested namespaces without
    /// mutating `ns_prefix`.
    /// Collects arity-compatible free-function candidates for `name` in
    /// namespace `ns`; falls back to every module's functions when the
    /// current namespace has none (cross-module `using`/glob calls).
    pub(crate) fn fn_sig_candidates<'a>(
        &'a self,
        name: &str,
        arg_count: usize,
        ns: &str,
    ) -> Vec<&'a crate::backend::c::generator::FnSig> {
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
        candidates
    }

    pub(crate) fn resolve_fn_sig_ns(
        &self,
        name: &str,
        arg_count: usize,
        ns: &str,
    ) -> Option<&crate::backend::c::generator::FnSig> {
        let candidates = self.fn_sig_candidates(name, arg_count, ns);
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

    /// All arity-compatible free-function candidates for `name` (owned), for
    /// reachability scanning which cannot recover argument types and must
    /// conservatively keep every same-arity overload alive.
    pub(crate) fn fn_sig_candidates_owned(
        &self,
        name: &str,
        arg_count: usize,
    ) -> Vec<crate::backend::c::generator::FnSig> {
        let ns = self.ns_prefix.clone();
        self.fn_sig_candidates(name, arg_count, &ns)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Type-aware overload resolution: among arity-compatible candidates,
    /// picks the signature whose parameter types best match the argument
    /// expression types (exact > same numeric family > loosely compatible).
    /// Declaration order breaks ties, preserving the historical behavior
    /// when types cannot be recovered.
    pub(crate) fn resolve_fn_sig_typed(
        &self,
        name: &str,
        args: &[Expr],
    ) -> Option<crate::backend::c::generator::FnSig> {
        let ns = self.ns_prefix.clone();
        let candidates = self.fn_sig_candidates(name, args.len(), &ns);
        if candidates.is_empty() {
            return None;
        }
        if candidates.len() == 1 {
            return Some(candidates[0].clone());
        }
        let arg_types: Vec<Option<BaseType>> = args.iter().map(|a| self.expr_type(a)).collect();
        Self::pick_by_arg_types(candidates, &arg_types)
    }

    /// UFCS resolution for `obj.prop(args)`: `prop` is a *free* function
    /// whose first parameter accepts `obj`. Among arity-compatible
    /// candidates (`args.len() + 1` slots including the receiver) only those
    /// whose first parameter scores compatible with the object type are
    /// kept; the best overload is picked by argument types.
    pub(crate) fn resolve_ufcs_sig(
        &self,
        property: &str,
        object_ty: &BaseType,
        args: &[Expr],
    ) -> Option<crate::backend::c::generator::FnSig> {
        let ns = self.ns_prefix.clone();
        let candidates = self.fn_sig_candidates(property, args.len() + 1, &ns);
        if candidates.is_empty() {
            return None;
        }
        let norm_obj = types::normalize_wrapper_type(object_ty);
        let compatible: Vec<&crate::backend::c::generator::FnSig> = candidates
            .into_iter()
            .filter(|f| {
                f.params
                    .first()
                    .is_some_and(|(_, p)| Self::param_arg_match_score(p, &norm_obj) > 0)
            })
            .collect();
        if compatible.is_empty() {
            return None;
        }
        let mut arg_types: Vec<Option<BaseType>> = vec![Some(norm_obj.clone())];
        arg_types.extend(args.iter().map(|a| self.expr_type(a)));
        Self::pick_by_arg_types(compatible, &arg_types)
    }

    /// Scores arity-compatible candidates by parameter/argument type
    /// agreement and returns the best (first on ties).
    fn pick_by_arg_types(
        candidates: Vec<&crate::backend::c::generator::FnSig>,
        arg_types: &[Option<BaseType>],
    ) -> Option<crate::backend::c::generator::FnSig> {
        let mut best: Option<(&crate::backend::c::generator::FnSig, i32)> = None;
        for signature in candidates {
            let mut score = 0i32;
            for (i, (_, param_ty)) in signature.params.iter().enumerate() {
                let Some(arg_ty) = arg_types.get(i).and_then(|t| t.as_ref()) else {
                    break;
                };
                score += Self::param_arg_match_score(param_ty, arg_ty);
            }
            if best.is_none_or(|(_, s)| score > s) {
                best = Some((signature, score));
            }
        }
        best.map(|(signature, _)| signature.clone())
    }

    /// Scores how well a parameter type matches an argument type for
    /// overload disambiguation. Never rejects — implicit conversions keep
    /// every pairing viable, scoring only reorders candidates.
    pub(crate) fn param_arg_match_score(param: &BaseType, arg: &BaseType) -> i32 {
        let param = types::normalize_wrapper_type(param);
        let arg = types::normalize_wrapper_type(arg);
        if param == arg {
            return 4;
        }
        let kind = |t: &BaseType| match t {
            BaseType::Int(_) | BaseType::ISize => 0,
            BaseType::UInt(_) | BaseType::USize => 1,
            BaseType::Float(_) => 2,
            BaseType::Bool => 3,
            BaseType::Char | BaseType::UChar => 4,
            BaseType::Str | BaseType::UStr => 5,
            _ => 6,
        };
        if kind(&param) == kind(&arg) {
            3
        } else if ctor_type_compatible(&param, &arg) {
            1
        } else {
            0
        }
    }

    /// Resolves `namespace::name(args)` to a free function by matching the
    /// written namespace against the collected `f.ns` prefix. Inner
    /// namespaces (last `__` segment equal to `namespace`) outrank whole-
    /// module matches (`std_<namespace>`), so `io::open` prefers
    /// `std_io__io__open` over module-level `std_io__open`.
    pub(crate) fn resolve_qualified_fn_sig(
        &self,
        namespace: &str,
        name: &str,
        arg_count: usize,
    ) -> Option<&crate::backend::c::generator::FnSig> {
        let mut best: Option<(&crate::backend::c::generator::FnSig, u8, bool)> = None;
        for f in self.fns.iter().filter(|f| {
            !f.is_method
                && f.impl_target.is_none()
                && (f.base_name == name || f.base_name == format!("${name}"))
        }) {
            let ns = f.ns.trim_end_matches("__");
            let score = if ns.rsplit("__").next() == Some(namespace) {
                3
            } else if ns == namespace || ns == format!("std_{namespace}") {
                2
            } else {
                continue;
            };
            let minimum = f
                .default_values
                .iter()
                .take(f.variadic_index.unwrap_or(f.params.len()))
                .take_while(|default| default.is_none())
                .count();
            if arg_count < minimum || (f.variadic_index.is_none() && arg_count > f.params.len()) {
                continue;
            }
            let exact = f.params.len() == arg_count;
            let better = match best {
                None => true,
                Some((_, best_score, best_exact)) => (score, exact) > (best_score, best_exact),
            };
            if better {
                best = Some((f, score, exact));
            }
        }
        best.map(|(f, _, _)| f)
    }

    /// `resolve_qualified_fn_sig` variant that keeps every candidate tied at
    /// the best namespace/exact-arity tier and disambiguates same-arity
    /// overloads by argument types (e.g. `math::square(2.5)`).
    pub(crate) fn resolve_qualified_fn_sig_typed(
        &self,
        namespace: &str,
        name: &str,
        args: &[Expr],
    ) -> Option<crate::backend::c::generator::FnSig> {
        let arg_count = args.len();
        let mut best_tier: Option<(u8, bool)> = None;
        let mut candidates: Vec<&crate::backend::c::generator::FnSig> = Vec::new();
        for f in self.fns.iter().filter(|f| {
            !f.is_method
                && f.impl_target.is_none()
                && (f.base_name == name || f.base_name == format!("${name}"))
        }) {
            let ns = f.ns.trim_end_matches("__");
            let score = if ns.rsplit("__").next() == Some(namespace) {
                3
            } else if ns == namespace || ns == format!("std_{namespace}") {
                2
            } else {
                continue;
            };
            let minimum = f
                .default_values
                .iter()
                .take(f.variadic_index.unwrap_or(f.params.len()))
                .take_while(|default| default.is_none())
                .count();
            if arg_count < minimum || (f.variadic_index.is_none() && arg_count > f.params.len()) {
                continue;
            }
            let exact = f.params.len() == arg_count;
            let tier = (score, exact);
            match best_tier {
                None => {
                    best_tier = Some(tier);
                    candidates.push(f);
                }
                Some(t) if tier > t => {
                    best_tier = Some(tier);
                    candidates.clear();
                    candidates.push(f);
                }
                Some(t) if tier == t => candidates.push(f),
                _ => {}
            }
        }
        if candidates.is_empty() {
            return None;
        }
        if candidates.len() == 1 {
            return Some(candidates[0].clone());
        }
        let arg_types: Vec<Option<BaseType>> = args.iter().map(|a| self.expr_type(a)).collect();
        Self::pick_by_arg_types(candidates, &arg_types)
    }

    /// `resolve_constructor_sig` variant that disambiguates same-arity
    /// `init` overloads by comparing argument expression types against the
    /// declared parameter types (e.g. `Error::init("msg")` picks the
    /// `char[]` overload over `Error`/`int32`).
    pub(crate) fn resolve_constructor_sig_args(
        &self,
        type_name: &str,
        args: &[Expr],
    ) -> Option<&crate::backend::c::generator::FnSig> {
        let arg_count = args.len();
        let mut candidates: Vec<&crate::backend::c::generator::FnSig> = self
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
            .collect();
        if candidates.len() <= 1 {
            return self.resolve_constructor_sig(type_name, arg_count);
        }
        let mut best: Option<(&crate::backend::c::generator::FnSig, usize)> = None;
        for sig in candidates.drain(..) {
            let mut score = 0usize;
            for (index, arg) in args.iter().enumerate() {
                let param_ty = sig.params.get(index + 1).map(|(_, ty)| ty);
                let arg_ty = self.expr_type(arg);
                match (param_ty, arg_ty) {
                    (Some(pt), Some(at)) if ctor_type_compatible(pt, &at) => score += 1,
                    (Some(_), Some(_)) => {}
                    _ => score += 1,
                }
            }
            let better = match best {
                None => true,
                Some((_, best_score)) => score > best_score,
            };
            if better {
                best = Some((sig, score));
            }
        }
        best.map(|(sig, _)| sig)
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
                let code = self.visit_expr(arg)?;
                // Extern/`@c` callees have no signature to drive
                // conversions; a `const char*` argument passed to a
                // `char[]` parameter would trip -Wdiscarded-qualifiers,
                // so cast it explicitly (safe: `char*` converts back to
                // `const char*` implicitly for genuinely-const params).
                let code = if self
                    .expr_type(arg)
                    .and_then(|t| types::c_type(&t).ok())
                    .as_deref()
                    == Some("const char*")
                {
                    format!("(char*)({})", code)
                } else {
                    code
                };
                codes.push(code);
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
            let code =
                self.visit_expr_with_expected_type(arg, expected_type.as_ref())?;
            // Meta-type parameters (`function`, `object`) erase to `void*`;
            // wrap the argument so functions, structs, and scalars all
            // convert without -Werror diagnostics.
            let code = if expected_type
                .as_ref()
                .is_some_and(Self::is_meta_type)
            {
                self.meta_arg_code(arg, &code)?
            } else {
                code
            };
            codes.push(code);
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
            let param_ty = signature.params.get(param_index).map(|(_, ty)| ty);
            let mut code = self.visit_expr_with_expected_type(default, param_ty)?;
            // Collapsed smart-pointer wrappers (`mutRef<T>` etc.) lower to
            // `T*`; their default is a null pointer, not a struct literal.
            if let Some(ty) = param_ty {
                let normalized = types::normalize_wrapper_type(ty);
                if matches!(normalized, BaseType::RawPointer(_) | BaseType::Address(_))
                    && let Ok(ct) = types::c_type(&normalized)
                {
                    code = format!("(({})0)", ct);
                }
            }
            codes.push(code);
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
                    _ => match operand {
                        // `T x[] = [a, b]` lowers to a dynamic array type but
                        // the declaration recorded its element count.
                        Expr::Identifier(name) => self
                            .array_lengths
                            .get(name)
                            .copied()
                            .ok_or_else(|| {
                                "C99 variadic spread requires a fixed-size array or string literal"
                                    .to_string()
                            })?,
                        _ => {
                            return Err(
                                "C99 variadic spread requires a fixed-size array or string literal"
                                    .to_string(),
                            );
                        }
                    },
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

    /// True when `expr` has a `ustr`/`array<uchar>` type — a
    /// length-headered `uint32_t` code-point array.
    fn expr_is_ustr_like(&self, expr: &Expr) -> bool {
        match self.expr_type(expr) {
            Some(BaseType::UStr) => true,
            Some(BaseType::Array { base_type, .. }) => {
                matches!(base_type.as_ref(), BaseType::UChar)
            }
            _ => false,
        }
    }

    /// Classifies an operand of a unicode `+` chain: `0` passes through
    /// (`ustr`/`array<uchar>`), `1` is a NUL-terminated UTF-8 `str`,
    /// `2` is a headered `array<char>` buffer.
    fn ustr_concat_operand_kind(ty: &Option<BaseType>) -> Option<u8> {
        match ty {
            Some(BaseType::UStr) => Some(0),
            Some(BaseType::Array { base_type, .. }) => match base_type.as_ref() {
                BaseType::UChar => Some(0),
                BaseType::Char => Some(2),
                _ => None,
            },
            Some(BaseType::Str) => Some(1),
            _ => None,
        }
    }

    /// Wraps an already-emitted operand of a unicode `+` chain in the
    /// conversion helper matching its operand kind.
    fn ustr_concat_operand_code(&mut self, ty: &Option<BaseType>, code: &str) -> String {
        match Self::ustr_concat_operand_kind(ty) {
            Some(1) => {
                self.runtime_helpers
                    .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                format!("__fl_ustr_create((const char*)({}))", code)
            }
            Some(2) => {
                self.runtime_helpers
                    .insert(crate::backend::c::runtime::C99RuntimeHelper::Ustr);
                format!("__fl_charbuf_to_ustr((const char*)({}))", code)
            }
            _ => code.to_string(),
        }
    }

    /// Converts an emitted argument to the length-headered buffer layout
    /// expected by `char[]`/`uchar[]`/`ustr` parameters (and `str` results
    /// for `ustr` values). Returns `None` when no conversion is needed.
    fn str_buffer_conversion(
        &mut self,
        code: &str,
        expr_ty: &Option<BaseType>,
        expected: &BaseType,
    ) -> Option<String> {
        use crate::backend::c::runtime::C99RuntimeHelper;
        let expected = types::normalize_wrapper_type(expected);
        let is_char_buf = |ty: &BaseType| {
            matches!(ty, BaseType::Array { base_type, size }
                if size.is_none() && matches!(base_type.as_ref(), BaseType::Char))
        };
        let is_uchar_buf = |ty: &BaseType| {
            matches!(ty, BaseType::Array { base_type, size }
                if size.is_none() && matches!(base_type.as_ref(), BaseType::UChar))
        };
        let ty = expr_ty.as_ref()?;
        let ustr_helper = |this: &mut Self, inner: String| {
            this.runtime_helpers.insert(C99RuntimeHelper::Ustr);
            inner
        };
        match (&expected, ty) {
            // `str`/`ustr` -> `char[]`: UTF-8 bytes in a headered buffer.
            (BaseType::Array { base_type, size }, BaseType::Str)
                if size.is_none() && matches!(base_type.as_ref(), BaseType::Char) =>
            {
                Some(ustr_helper(
                    self,
                    format!("__fl_charbuf_create((const char*)({}))", code),
                ))
            }
            (BaseType::Array { base_type, size }, BaseType::UStr)
                if size.is_none() && matches!(base_type.as_ref(), BaseType::Char) =>
            {
                Some(ustr_helper(
                    self,
                    format!(
                        "__fl_charbuf_create(__fl_ustr_to_utf8((const uint32_t*)({})))",
                        code
                    ),
                ))
            }
            // `str` -> `uchar[]`/`ustr`: decode UTF-8 to code points.
            (BaseType::Array { base_type, size }, BaseType::Str)
                if size.is_none() && matches!(base_type.as_ref(), BaseType::UChar) =>
            {
                Some(ustr_helper(
                    self,
                    format!("__fl_ustr_create((const char*)({}))", code),
                ))
            }
            (BaseType::UStr, BaseType::Str) => Some(ustr_helper(
                self,
                format!("__fl_ustr_create((const char*)({}))", code),
            )),
            // `char[]` -> `uchar[]`/`ustr`: widen bytes to code points.
            (BaseType::Array { base_type, size }, _)
                if size.is_none()
                    && matches!(base_type.as_ref(), BaseType::UChar)
                    && is_char_buf(ty) =>
            {
                Some(ustr_helper(
                    self,
                    format!("__fl_charbuf_to_ustr((const char*)({}))", code),
                ))
            }
            (BaseType::UStr, _) if is_char_buf(ty) => Some(ustr_helper(
                self,
                format!("__fl_charbuf_to_ustr((const char*)({}))", code),
            )),
            // `ustr`/`uchar[]` -> `str`: encode UTF-8.
            (BaseType::Str, BaseType::UStr) => Some(ustr_helper(
                self,
                format!("__fl_ustr_to_utf8((const uint32_t*)({}))", code),
            )),
            (BaseType::Str, _) if is_uchar_buf(ty) => Some(ustr_helper(
                self,
                format!("__fl_ustr_to_utf8((const uint32_t*)({}))", code),
            )),
            _ => None,
        }
    }

    /// Whether `expr` has a string-like type for `+` concatenation: `str`,
    /// `ustr`, or a char buffer (`char[]`/`uchar[]`) used as a C string.
    pub(crate) fn expr_str_like(&self, expr: &Expr) -> bool {
        match self.expr_type(expr) {
            Some(BaseType::Str) | Some(BaseType::UStr) => true,
            Some(BaseType::Array { base_type, .. }) => {
                matches!(base_type.as_ref(), BaseType::Char | BaseType::UChar)
            }
            _ => false,
        }
    }

    /// True for erased meta-types (`function`, `object`, ...) that lower
    /// to `void*` in C99.
    pub(crate) fn is_meta_type(ty: &BaseType) -> bool {
        matches!(
            ty,
            BaseType::Function { .. }
                | BaseType::Object
                | BaseType::Identifier
                | BaseType::Expr
                | BaseType::TypeExpr(_)
                | BaseType::New(_)
        )
    }

    /// Wraps an argument for a meta-type (`void*`) parameter: function
    /// designators and pointers convert directly, aggregates are passed
    /// by address, and scalars go through `intptr_t`.
    fn meta_arg_code(&self, arg: &Expr, code: &str) -> Result<String, String> {
        let arg_ty = self
            .expr_type(arg)
            .or_else(|| self.print_expr_type(arg));
        let normalized = arg_ty
            .as_ref()
            .map(types::normalize_wrapper_type);
        let out = match normalized.as_ref() {
            Some(
                BaseType::Struct { .. }
                | BaseType::Blueprint { .. }
                | BaseType::Enum { .. }
                | BaseType::Block { .. }
                | BaseType::Label { .. }
                | BaseType::Tuple(_),
            ) => format!("(void*)&({})", code),
            Some(
                BaseType::Int(_)
                | BaseType::UInt(_)
                | BaseType::ISize
                | BaseType::USize
                | BaseType::Float(_)
                | BaseType::Char
                | BaseType::UChar
                | BaseType::Bool
                | BaseType::Number,
            ) => format!("(void*)(intptr_t)({})", code),
            _ => format!("(void*)({})", code),
        };
        Ok(out)
    }

    /// Converts an expression to a NUL-terminated `const char*` for string
    /// concatenation, mirroring FastLang's generic `add<Other>` impl which
    /// appends `other.as_str()`. Returns `None` when the type has no string
    /// conversion (caller falls back to the raw operator).
    fn expr_to_cstr(&mut self, expr: &Expr) -> Result<Option<String>, String> {
        use crate::backend::c::runtime::C99RuntimeHelper;
        let Some(ty) = self
            .expr_type(expr)
            .or_else(|| self.print_expr_type(expr))
        else {
            return Ok(None);
        };
        let mut ty = types::normalize_wrapper_type(&ty);
        while let BaseType::Type(inner) = &ty {
            ty = types::normalize_wrapper_type(inner.as_ref());
        }
        let code = self.visit_expr(expr)?;
        let out = match &ty {
            BaseType::Str => code,
            BaseType::UStr => {
                self.runtime_helpers.insert(C99RuntimeHelper::Ustr);
                format!("__fl_ustr_to_utf8((const uint32_t*)({}))", code)
            }
            BaseType::Array { base_type, .. }
                if matches!(base_type.as_ref(), BaseType::Char) =>
            {
                code
            }
            BaseType::Array { base_type, .. }
                if matches!(base_type.as_ref(), BaseType::UChar) =>
            {
                self.runtime_helpers.insert(C99RuntimeHelper::Ustr);
                format!("__fl_ustr_to_utf8((const uint32_t*)({}))", code)
            }
            BaseType::Bool => format!("(({}) ? \"true\" : \"false\")", code),
            BaseType::Int(_) | BaseType::ISize => {
                self.runtime_helpers.insert(C99RuntimeHelper::AsStr);
                format!(
                    "__fl_as_str_primitive((__fl_as_str_value){{.signed_value = (long long)({})}}, 0)",
                    code
                )
            }
            BaseType::UInt(_) | BaseType::USize => {
                self.runtime_helpers.insert(C99RuntimeHelper::AsStr);
                format!(
                    "__fl_as_str_primitive((__fl_as_str_value){{.unsigned_value = (unsigned long long)({})}}, 1)",
                    code
                )
            }
            BaseType::Float(_) => {
                self.runtime_helpers.insert(C99RuntimeHelper::AsStr);
                format!(
                    "__fl_as_str_primitive((__fl_as_str_value){{.float_value = (double)({})}}, 2)",
                    code
                )
            }
            BaseType::Char => {
                self.runtime_helpers.insert(C99RuntimeHelper::AsStr);
                format!(
                    "__fl_as_str_primitive((__fl_as_str_value){{.char_value = (char)({})}}, 3)",
                    code
                )
            }
            BaseType::UChar => {
                self.runtime_helpers.insert(C99RuntimeHelper::Ustr);
                format!("__fl_codepoint_str((uint32_t)({}))", code)
            }
            BaseType::Void => "\"()\"".to_string(),
            BaseType::Struct { .. }
            | BaseType::Enum { .. }
            | BaseType::Blueprint { .. }
            | BaseType::Array { .. } => {
                // User types stringify through their `as_str`/`display`
                // handle, matching the generic impl's `other.as_str()`.
                let handle = ["as_str", "display"].iter().find_map(|name| {
                    self.find_handle_sig(&ty, name).cloned().map(|sig| (name, sig))
                });
                let Some((_, sig)) = handle else {
                    return Ok(None);
                };
                self.note_called_speculative(&sig.c_name);
                let receiver = self.receiver_this_code(expr, &code)?;
                format!("{}({})", sig.c_name, receiver)
            }
            _ => return Ok(None),
        };
        Ok(Some(out))
    }

    pub(crate) fn expr_type(&self, expr: &Expr) -> Option<BaseType> {
        self.expr_type_inner(expr)
    }

    fn expr_type_inner(&self, expr: &Expr) -> Option<BaseType> {
        match expr {
            Expr::LiteralInt(_) => Some(BaseType::Int(Size::S32)),
            Expr::LiteralUInt(_) => Some(BaseType::UInt(Size::S32)),
            Expr::LiteralFloat(_) => Some(BaseType::Float(Size::S64)),
            Expr::LiteralString(_) => Some(BaseType::Str),
            Expr::LiteralUString(_) => Some(BaseType::UStr),
            Expr::LiteralBool(_) => Some(BaseType::Bool),
            Expr::LiteralChar(_) => Some(BaseType::Char),
            Expr::LiteralUChar(_) => Some(BaseType::UChar),
            Expr::TokenStream(_) => Some(BaseType::Str),
            Expr::Identifier(name) => self
                .var_types
                .get(name)
                .cloned()
                // `auto`/`unknown`/unsubstituted generic bindings carry no
                // concrete C type; report them as unknown so callers fall
                // back (e.g. `if` branches, print defaults) instead of
                // failing on `auto`.
                .filter(|t| {
                    !matches!(
                        t,
                        BaseType::Auto | BaseType::Unknown | BaseType::GenericParam(_)
                    )
                }),
            Expr::This => self.impl_target.as_ref().map(|t| {
                // `impl array<T>` targets type `this` as `T[]`.
                if let Some(elem) = crate::middle_end::monomorphize::array_impl_elem(t) {
                    return BaseType::Array {
                        base_type: Box::new(elem),
                        size: Box::new(None),
                    };
                }
                // Primitive impls (`impl char`, `impl str`) type `this` as
                // the primitive itself — it is a by-value parameter.
                if crate::backend::c::decl::is_primitive_type_name(t) {
                    return BaseType::from_str(t);
                }
                // Monomorphized enum impls target `__fl_enum_*` C
                // names; report the enum kind so `match this`
                // lowering emits `this->tag` and qualified cases.
                if self.enums.iter().any(|def| def.name == *t) {
                    BaseType::Enum {
                        name: t.clone(),
                        underlying_type: None,
                        variants: Vec::new(),
                        methods: Box::new(std::collections::HashMap::new()),
                        generics: Vec::new(),
                    }
                } else {
                    BaseType::Struct {
                        name: t.clone(),
                        fields: Box::default(),
                        methods: Box::default(),
                        generics: Vec::new(),
                    }
                }
            }),
            Expr::UnaryOp { operator, operand } => {
                if operator == "!" {
                    Some(BaseType::Bool)
                } else if operator == "*" {
                    // `*p` yields the pointee type so `(*p).field` lowers to
                    // `.` access rather than `->`.
                    match self
                        .expr_type(operand)
                        .map(|t| types::normalize_wrapper_type(&t))
                    {
                        Some(BaseType::RawPointer(inner) | BaseType::Address(inner)) => {
                            Some(*inner)
                        }
                        other => other,
                    }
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
                    if let Some(signature) = self.find_method_sig(property, &object_type) {
                        return Some(signature.ret.clone());
                    }
                    // UFCS: `obj.prop(args)` resolves to free `prop(obj, ...)`.
                    if let Some(ufcs) = self.resolve_ufcs_sig(property, &object_type, args) {
                        return Some(ufcs.ret.clone());
                    }
                }
                // `Type::method(args)` — static/associated call: resolve the
                // method signature on the type so the return type is known
                // (needed for operator-overload detection on the result).
                if let Expr::NamespaceAccess {
                    namespace,
                    property,
                } = &**callee
                    && let Expr::Identifier(prop) = property.as_ref()
                {
                    let dollar = format!("${prop}");
                    if let Some(sig) = self.fns.iter().find(|f| {
                        f.is_method
                            && (f.base_name == *prop || f.base_name == dollar)
                            && f.impl_target.as_deref() == Some(namespace.as_str())
                            && f.params.first().map(|p| p.0.as_str()) != Some("this")
                    }) {
                        return Some(sig.ret.clone());
                    }
                    if let Some(sig) = self.resolve_qualified_fn_sig_typed(namespace, prop, args) {
                        return Some(sig.ret.clone());
                    }
                }
                // Executable block calls (`name()`) return the block's
                // declared result type.
                if let Expr::Identifier(name) = callee.as_ref()
                    && let Some((_, ret)) = self.block_fn_names.get(name)
                {
                    return Some(ret.clone());
                }
                // `f(args)` on a `function`-typed value lowers to an
                // `int64_t` cast-call.
                if let Expr::Identifier(name) = callee.as_ref()
                    && self.var_types.get(name).is_some_and(|ty| {
                        Self::is_meta_type(&types::normalize_wrapper_type(ty))
                    })
                {
                    return Some(BaseType::Int(Size::S64));
                }
                if let Some(name) = call_name(callee) {
                    let base = name.rsplit("::").next().unwrap_or(name.as_str());
                    if let Some(sig) = self.resolve_fn_sig_typed(base, args) {
                        return Some(sig.ret.clone());
                    }
                }
                // `Type(args)` aggregate construction returns the struct.
                if let Expr::Identifier(name) = callee.as_ref()
                    && self.structs.iter().any(|s| s.name == *name)
                {
                    return Some(BaseType::Struct {
                        name: name.clone(),
                        fields: Box::default(),
                        methods: Box::default(),
                        generics: Vec::new(),
                    });
                }
                None
            }
            Expr::New { type_node, target } => {
                // `new T[a, b, ...]` lowers to a heap-allocated dynamic
                // array (`T*`), not a `T` value.
                if matches!(target.as_ref(), Expr::ArrayLiteral(_))
                    && !matches!(type_node, BaseType::Array { .. })
                {
                    return Some(BaseType::Array {
                        base_type: Box::new(type_node.clone()),
                        size: Box::new(None),
                    });
                }
                // `new T(...)` in expression position lowers to a `T`
                // value (heap allocation is handled by the declaring
                // statement, which knows the LHS type).
                Some(type_node.clone())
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
                // Collapsed smart-pointer wrappers: `.ptr` is `T*` and
                // `.counter` is the (unused) `shared*` refcount pointer.
                // The blueprint's declared field types still mention the
                // generic parameter `T`, so resolve them structurally here.
                if types::is_pointer_wrapper(&obj_ty) {
                    match property.as_str() {
                        "ptr" => {
                            if let BaseType::Blueprint { generics, .. }
                            | BaseType::Struct { generics, .. } = &obj_ty
                                && let Some(inner) = generics.first()
                            {
                                return Some(BaseType::RawPointer(Box::new(inner.clone())));
                            }
                        }
                        "counter" => {
                            return Some(BaseType::RawPointer(Box::new(BaseType::Blueprint {
                                name: "shared".to_string(),
                                generics: Vec::new(),
                                fields: Box::default(),
                                methods: Box::default(),
                            })));
                        }
                        _ => {}
                    }
                }
                // `ptr->field` / `ptr.field` on `T*`/`ref<T>` receivers
                // resolves the field on the pointee type.
                let field_owner = match &obj_ty {
                    BaseType::RawPointer(inner) | BaseType::Address(inner) => {
                        inner.as_ref()
                    }
                    other => other,
                };
                match field_owner {
                    BaseType::Tuple(fields) => {
                        let names = obj_ty.tuple_field_names();
                        let idx = names.iter().position(|n| n == property)?;
                        Some(fields[idx].1.clone())
                    }
                    BaseType::Struct { name, fields, .. }
                    | BaseType::Blueprint { name, fields, .. } => {
                        // Prefer the concrete struct definition: generic
                        // blueprints carry unsubstituted `T` field types,
                        // while the monomorphized `__fl_*` def has them
                        // resolved. Fall back to inline fields for types
                        // without a collected definition.
                        let c_name = types::c_type(field_owner).unwrap_or_default();
                        let def = self
                            .structs
                            .iter()
                            .find(|s| s.name == c_name)
                            .or_else(|| self.structs.iter().find(|s| s.name == *name));
                        if let Some(field_type) = def.and_then(|s| {
                            s.fields
                                .iter()
                                .find(|(field_name, _)| field_name == property)
                                .map(|(_, field_type)| field_type.clone())
                        }) {
                            return Some(field_type);
                        }
                        fields.get(property).cloned()
                    }
                    _ => None,
                }
            }
            Expr::IfExpr {
                then_branch,
                else_branch,
                ..
            } => self
                .expr_type(then_branch)
                .or_else(|| self.expr_type(else_branch)),
            Expr::BlockExpr { final_expr, .. } => final_expr
                .as_ref()
                .and_then(|f| self.expr_type(f)),
            Expr::IndexAccess { object, indices } => {
                // `EnumType[N]` yields the enum type itself.
                if indices.len() == 1
                    && matches!(indices[0], Expr::LiteralInt(_))
                    && let Some(def) = self.enum_def_for_expr(object)
                {
                    return Some(BaseType::Enum {
                        name: def.name.clone(),
                        underlying_type: None,
                        variants: Vec::new(),
                        methods: Box::new(std::collections::HashMap::new()),
                        generics: def.generic_args.clone(),
                    });
                }
                let obj_ty = self.expr_type(object)?;
                match types::normalize_wrapper_type(&obj_ty) {
                    // `str[i]` yields a byte; `ustr[i]` a `uchar` code point.
                    BaseType::Str => Some(BaseType::Char),
                    BaseType::UStr => Some(BaseType::UChar),
                    BaseType::Array { base_type, .. } => Some(*base_type),
                    BaseType::RawPointer(inner) | BaseType::Address(inner) => Some(*inner),
                    ty => self
                        .find_handle_sig(&ty, "index_access")
                        .map(|sig| sig.ret.clone()),
                }
            }
            Expr::HandleCall {
                object,
                handle_name,
                ..
            } => {
                let obj_ty = self.expr_type(object)?;
                // `ref.call(args)` on a function reference yields the
                // function's return type.
                if handle_name == "call"
                    && let BaseType::Fn { return_type, .. }
                    | BaseType::Lambda { return_type, .. }
                    | BaseType::Method { return_type, .. } =
                        types::normalize_wrapper_type(&obj_ty)
                {
                    return Some(*return_type);
                }
                self.find_handle_sig(&obj_ty, handle_name)
                    .map(|sig| sig.ret.clone())
            }
            Expr::BinaryOp {
                operator,
                left,
                right,
            } if operator == "+" => {
                // Mirror `visit_expr`'s `+` lowering: dynamic-array concat
                // wins for array operands, otherwise string concat yields
                // `str` so chained `a + b + c` keeps a usable type. Operand
                // types are computed once each — re-deriving them through
                // `expr_str_like`/`expr_is_ustr_like` per check makes long
                // concat chains exponential.
                let left_ty = self.expr_type(left);
                let right_ty = self.expr_type(right);
                if Self::ustr_concat_operand_kind(&left_ty) == Some(0)
                    || Self::ustr_concat_operand_kind(&right_ty) == Some(0)
                {
                    // Unicode `+` lowers to a `uint32_t` code-point array
                    // concat (with `str`/`array<char>` operands converted).
                    return Some(BaseType::UStr);
                }
                let right_is_dyn = matches!(
                    &right_ty,
                    Some(BaseType::Array { size, .. }) if size.iter().next().is_none()
                ) || matches!(&**right, Expr::ArrayLiteral(_));
                let left_dyn = matches!(
                    &left_ty,
                    Some(BaseType::Array { size, .. }) if size.iter().next().is_none()
                );
                if left_dyn && right_is_dyn {
                    left_ty
                } else if Self::ustr_concat_operand_kind(&left_ty).is_some() {
                    // `str + <non-string>` lowers to `__fl_str_cat` with the
                    // rhs converted via `as_str`/`__fl_as_str_primitive`, so
                    // the result is `str` for any convertible rhs.
                    Some(BaseType::Str)
                } else {
                    None
                }
            }
            Expr::BinaryOp { operator, left, .. }
                if matches!(
                    operator.as_str(),
                    "*" | "-" | "/" | "%" | "<<" | ">>" | "&" | "|" | "^"
                ) =>
            {
                // Arithmetic/bitwise binary ops yield the left operand's
                // type (sufficient for lambda return inference).
                self.expr_type(left)
            }
            Expr::BinaryOp { operator, .. }
                if matches!(
                    operator.as_str(),
                    "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||"
                ) =>
            {
                Some(BaseType::Bool)
            }
            Expr::Lambda {
                params,
                return_type,
                body,
            } => {
                // Best-effort signature for `var_types`/expected-type
                // propagation; concrete types are resolved again at
                // lowering time by `resolve_lambda_signature`.
                let expected = self
                    .current_expected_type
                    .as_ref()
                    .map(types::normalize_wrapper_type);
                let exp_params = match &expected {
                    Some(
                        BaseType::Lambda { params, .. }
                        | BaseType::Fn { params, .. }
                        | BaseType::Method { params, .. },
                    ) => params.clone(),
                    _ => Vec::new(),
                };
                let param_types: Vec<BaseType> = params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        if matches!(
                            p.type_node,
                            BaseType::Unknown | BaseType::Auto | BaseType::GenericParam(_)
                        ) {
                            exp_params
                                .get(i)
                                .filter(|t| !matches!(t, BaseType::GenericParam(_)))
                                .cloned()
                                .unwrap_or(BaseType::Int(Size::S64))
                        } else {
                            p.type_node.clone()
                        }
                    })
                    .collect();
                let ret = return_type
                    .clone()
                    .or_else(|| match &expected {
                        Some(
                            BaseType::Lambda { return_type, .. }
                            | BaseType::Fn { return_type, .. }
                            | BaseType::Method { return_type, .. },
                        ) => Some(return_type.as_ref().clone())
                            .filter(|t| !matches!(t, BaseType::GenericParam(_))),
                        _ => None,
                    })
                    .or_else(|| self.infer_lambda_return_type(body))
                    .unwrap_or(BaseType::Void);
                Some(BaseType::Lambda {
                    name: None,
                    params: param_types,
                    return_type: Box::new(ret),
                })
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
        self.note_called_speculative(&c_name);
        // The handle method's `this` parameter is `T*`: pass `this` and
        // other pointer-typed receivers directly; take the address of
        // plain values.
        let l = self.handle_receiver_code(left)?;
        let r = self.visit_expr(right)?;
        Ok(Some(format!("{}({}, {})", c_name, l, r)))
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
        self.note_called_speculative(&c_name);
        let o = self.handle_receiver_code(operand)?;
        Ok(Some(format!("{}({})", c_name, o)))
    }

    /// Records a resolved call to a speculatively-marked method so its body
    /// is emitted by the post-pass even though normal reachability skipped it.
    pub(crate) fn note_called_speculative(&mut self, c_name: &str) {
        if self.speculative_fns.contains(c_name) {
            self.called_speculative_fns.insert(c_name.to_string());
        }
        // Handle-method calls synthesized during late rendering phases
        // (variadic instance bodies, lambda definitions, the speculative
        // drain) miss the reachability scan entirely; queue a body emission
        // through the speculative drain and a main-TU prototype so the call
        // links. `needed_fns` alone cannot detect this: call sites insert
        // the name before `note_called_speculative` runs, so the real
        // signal is whether a body was already emitted.
        if self.late_render_phase
            && !self.emitted_body_fns.contains(c_name)
            && !self.emitted_speculative_fns.contains(c_name)
            && let Some(f) = self
                .fns
                .iter()
                .find(|f| f.c_name == c_name && f.is_method)
                .cloned()
        {
            self.called_speculative_fns.insert(c_name.to_string());
            // `emit_fn_definition_inner` skips bodies outside `needed_fns`;
            // mark it so the speculative drain actually renders the body.
            self.needed_fns.insert(c_name.to_string());
            let ret = types::c_type(&f.ret).unwrap_or_else(|_| "int".to_string());
            let proto = format!(
                "{} {}({});",
                ret,
                c_name,
                crate::backend::c::generator::C99Generator::sig_param_str(&f)
            );
            if !self.generic_variadic_prototypes.contains(&proto) {
                self.generic_variadic_prototypes.push(proto);
            }
        }
    }

    /// Emits `expr` as a handle-method `this` argument: `this` and
    /// pointer-typed receivers are already `T*`; lvalues need `&`; rvalues
    /// (call results, binary-op results) are materialized through a
    /// compound-literal array element since C99 has no statement expressions.
    fn handle_receiver_code(&mut self, expr: &Expr) -> Result<String, String> {
        let code = self.visit_expr(expr)?;
        self.receiver_this_code(expr, &code)
    }

    /// Display-dispatch for an already-emitted print value `(code, ty)`:
    /// struct/enum/blueprint/array values print through their `display`
    /// handle, mirroring the direct-argument path in `visit_clib_print`.
    /// Used for spread-expanded variadic arguments where the original
    /// `Expr` is no longer available; the receiver is `&code` for plain
    /// identifiers and a compound-literal copy otherwise.
    fn display_print_value(&mut self, code: &str, ty: &BaseType) -> Option<(String, BaseType)> {
        let mut printable_ty = types::normalize_wrapper_type(ty);
        while let BaseType::Type(inner) = &printable_ty {
            printable_ty = types::normalize_wrapper_type(inner);
        }
        let is_displayable = matches!(
            printable_ty,
            BaseType::Struct { .. } | BaseType::Enum { .. } | BaseType::Blueprint { .. }
        ) || matches!(
            printable_ty,
            BaseType::Array { ref base_type, .. }
                if !matches!(base_type.as_ref(), BaseType::Char)
        );
        if !is_displayable {
            return None;
        }
        let sig = self.find_handle_sig(&printable_ty, "display").cloned()?;
        self.note_called_speculative(&sig.c_name);
        // Types that already lower to a C pointer (`array<T>` -> `T*`,
        // collapsed wrappers, `str`) are passed as-is; `&` would produce
        // `T**` against the `T*` `this` parameter.
        let already_pointer = types::c_type(&printable_ty)
            .map(|ct| ct.trim_end().ends_with('*'))
            .unwrap_or(false);
        let receiver = if already_pointer {
            code.to_string()
        } else if !code.is_empty() && code.chars().all(|c| c.is_alphanumeric() || c == '_') {
            format!("&{}", code)
        } else {
            let ct = types::c_type(&printable_ty).ok()?;
            format!("&(({}){{{}}})", ct, code)
        };
        Some((format!("{}({})", sig.c_name, receiver), BaseType::Str))
    }

    /// Lowers an already-emitted receiver expression to a `this` argument:
    /// `this`/pointer receivers pass through, lvalues take `&`, rvalues are
    /// materialized through a compound-literal array element.
    pub(crate) fn receiver_this_code(&self, expr: &Expr, code: &str) -> Result<String, String> {
        if matches!(expr, Expr::This) {
            return Ok(code.to_string());
        }
        if let Some(norm) = self
            .expr_type(expr)
            .map(|t| types::normalize_wrapper_type(&t))
        {
            // `this`/pointer receivers pass through, lvalues take `&`,
            // rvalues are materialized through a compound-literal array
            // element. Any type that already lowers to a C pointer
            // (`T*`, dynamic `T[]` arrays, collapsed wrappers, `str`)
            // is passed as-is — `&` would produce `T**`.
            if matches!(
                norm,
                BaseType::RawPointer(_) | BaseType::Address(_) | BaseType::Array { .. }
            ) || types::c_type(&norm)
                .map(|ct| ct.trim_end().ends_with('*'))
                .unwrap_or(false)
            {
                return Ok(code.to_string());
            }
        }
        let is_lvalue = matches!(
            expr,
            Expr::Identifier(_)
                | Expr::PropertyAccess { .. }
                | Expr::IndexAccess { .. }
                | Expr::This
        );
        if is_lvalue {
            return Ok(format!("&{}", code));
        }
        let ct = self
            .expr_type(expr)
            .and_then(|ty| types::c_type(&ty).ok())
            .ok_or_else(|| {
                format!(
                    "C99 cannot take the address of rvalue receiver `{}`",
                    expr.as_str()
                )
            })?;
        Ok(format!("&(({}[]){{{}}})[0]", ct, code))
    }

    /// Positional aggregate initialization for `new T(arg, ...)` when no
    /// `init` constructor exists — the C++ backend lowers this to
    /// parenthesized aggregate init `T(a, b)`, which C99 spells as a
    /// designated-initializer compound literal `(T){ .f0 = a, .f1 = b }`.
    /// Args map to struct fields in declaration order; returns `None` when
    /// `c_type_name` is not a known struct/blueprint or no args are given.
    /// The second tuple element lists field names covered by arguments so
    /// callers can skip their default-value assigns.
    pub(crate) fn aggregate_new_code(
        &mut self,
        c_type_name: &str,
        args: &[Expr],
    ) -> Result<Option<(String, Vec<String>)>, String> {
        if args.is_empty() {
            return Ok(None);
        }
        let Some(def) = self
            .structs
            .iter()
            .find(|s| s.name == c_type_name)
            .cloned()
        else {
            return Ok(None);
        };
        let mut parts = Vec::new();
        let mut covered = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            let Some((field_name, field_ty)) = def.fields.get(index) else {
                break;
            };
            let code = self.visit_expr_with_expected_type(arg, Some(field_ty))?;
            parts.push(format!(".{} = {}", field_name, code));
            covered.push(field_name.clone());
        }
        if parts.is_empty() {
            return Ok(None);
        }
        Ok(Some((
            format!("({}){{{}}}", c_type_name, parts.join(", ")),
            covered,
        )))
    }

    /// Value-position aggregate literal for `Type(args)` calls (the C++
    /// backend's parenthesized `T(a, b)` construction). Positional args
    /// fill leading fields; remaining fields take their declared defaults
    /// (member initializers), matching C++ `T()` semantics. Returns `None`
    /// when `c_type_name` is not a known struct.
    pub(crate) fn aggregate_literal_code(
        &mut self,
        c_type_name: &str,
        args: &[Expr],
    ) -> Result<Option<String>, String> {
        let Some(def) = self
            .structs
            .iter()
            .find(|s| s.name == c_type_name)
            .cloned()
        else {
            return Ok(None);
        };
        let defaults: std::collections::HashMap<String, (BaseType, Expr)> = self
            .field_defaults
            .get(c_type_name)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|(n, t, e)| (n, (t, e)))
            .collect();
        let mut parts = Vec::new();
        for (index, (field_name, field_ty)) in def.fields.iter().enumerate() {
            if let Some(arg) = args.get(index) {
                let code = self.visit_expr_with_expected_type(arg, Some(field_ty))?;
                parts.push(format!(".{} = {}", field_name, code));
            } else if let Some((default_ty, default_expr)) = defaults.get(field_name) {
                let code =
                    self.visit_expr_with_expected_type(default_expr, Some(default_ty))?;
                parts.push(format!(".{} = {}", field_name, code));
            }
        }
        Ok(Some(format!(
            "({}){{{}}}",
            c_type_name,
            parts.join(", ")
        )))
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
        // `$name` handles (e.g. `$display`) are compiler-invoked; the `$`
        // is stripped from the C name but kept in `base_name`.
        let dollar_name = format!("${handle_name}");
        self.fns
            .iter()
            .find(|f| {
                f.impl_target.as_deref() == Some(struct_name)
                    && (f.base_name == handle_name || f.base_name == dollar_name)
                    && f.params.first().map(|p| p.0.as_str()) == Some("this")
            })
            .map(|f| f.c_name.clone())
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

pub(crate) fn escape_c_string(s: &str) -> String {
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
        '\0' => "\\0".to_string(),
        _ => c.to_string(),
    }
}

/// Loose type compatibility for constructor-overload scoring: both sides
/// lower to the same C representation closely enough that the call is
/// plausible (e.g. `str` literal vs `char[]` parameter, any numeric vs any
/// numeric, same-named aggregate types).
pub(crate) fn ctor_type_compatible(param: &BaseType, arg: &BaseType) -> bool {
    use BaseType::*;
    let is_char_buf = |ty: &BaseType| {
        matches!(
            ty,
            Array { base_type, .. }
                if matches!(base_type.as_ref(), Char | UChar)
        )
    };
    let is_numeric = |ty: &BaseType| {
        matches!(
            ty,
            Int(_) | UInt(_) | ISize | USize | Float(_) | Char | UChar | Bool
        )
    };
    fn aggregate_name(ty: &BaseType) -> Option<&str> {
        match ty {
            Struct { name, .. }
            | Enum { name, .. }
            | Blueprint { name, .. }
            | Block { name, .. }
            | Label { name, .. } => Some(name.as_str()),
            _ => None,
        }
    }
    match (param, arg) {
        (Str | UStr, Str | UStr) => true,
        (Str | UStr, Array { .. }) => is_char_buf(arg),
        (Array { .. }, Str | UStr) => is_char_buf(param),
        (Array { .. }, Array { .. }) => is_char_buf(param) == is_char_buf(arg),
        (RawPointer(_) | Address(_), _) | (_, RawPointer(_) | Address(_)) => true,
        _ => {
            if is_numeric(param) && is_numeric(arg) {
                return true;
            }
            match (aggregate_name(param), aggregate_name(arg)) {
                (Some(a), Some(b)) => a == b,
                _ => param == arg,
            }
        }
    }
}
