//! Statement emission for the C99 backend.

use crate::backend::c::expr::expr_name;
use crate::backend::c::generator::C99Generator;
use crate::backend::c::types;
use crate::frontend::parser::ast::*;
use crate::middle_end::semantic::handle_resolver::op_to_handle;

fn pattern_field_bindings(stmts: &[Stmt]) -> Vec<(String, String)> {
    let mut bindings = Vec::new();
    for stmt in stmts {
        match stmt {
            Stmt::Declaration(Decl::VarDecl { name, .. }) => {
                bindings.push((name.clone(), name.clone()));
            }
            Stmt::ReassignStmt {
                target: Expr::Identifier(field),
                value: Expr::Identifier(binding),
                ..
            } => bindings.push((field.clone(), binding.clone())),
            Stmt::ExpressionStmt(Expr::Identifier(name))
            | Stmt::CallStmt(Expr::Identifier(name)) => {
                bindings.push((name.clone(), name.clone()));
            }
            _ => {}
        }
    }
    bindings
}

/// Flattens a `|` alternation pattern (`1 | 2 | 3`) into its leaf
/// expressions; non-alternation patterns yield a single leaf.
fn collect_match_alternatives<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>) {
    match expr {
        Expr::BinaryOp {
            left,
            operator,
            right,
        } if operator == "|" => {
            collect_match_alternatives(left, out);
            collect_match_alternatives(right, out);
        }
        _ => out.push(expr),
    }
}

/// Extracts the variant identifier from a simple enum-pattern leaf
/// (`Status::Active`, `Active`, or `Status::Active(...)`).
fn leaf_variant_name(expr: &Expr) -> Option<String> {
    let name_expr = match expr {
        Expr::NamespaceAccess { property, .. } => property.as_ref(),
        Expr::Identifier(name) => return Some(name.clone()),
        Expr::Call { callee, .. } => callee.as_ref(),
        Expr::Instantiate { target, .. } => target.as_ref(),
        _ => return None,
    };
    match name_expr {
        Expr::Identifier(name) => Some(name.clone()),
        Expr::NamespaceAccess { property, .. } => match property.as_ref() {
            Expr::Identifier(name) => Some(name.clone()),
            _ => None,
        },
        _ => None,
    }
}

impl C99Generator {
    /// Emits a single statement.
    pub(crate) fn visit_stmt(&mut self, stmt: &Stmt) -> Result<(), String> {
        match stmt {
            Stmt::Splice(stmts) => {
                for s in stmts {
                    self.visit_stmt(s)?;
                }
                Ok(())
            }
            Stmt::Declaration(decl) => {
                self.visit_local_decl(decl)?;
                // Locals the body never reads still must compile under
                // `-Wall -Wextra -Werror`; `(void)x;` is the canonical
                // C99 suppression and is harmless for used variables.
                match decl {
                    Decl::VarDecl { name, .. } | Decl::ArrayDecl { name, .. }
                        if !self.in_for_header =>
                    {
                        self.emit_line(&format!("(void){};", name));
                    }
                    Decl::DestructureDecl { assignments, .. } if !self.in_for_header => {
                        for (name, ..) in assignments {
                            self.emit_line(&format!("(void){};", name));
                        }
                    }
                    Decl::ObjectDestructureDecl { fields, .. } if !self.in_for_header => {
                        for (_, name) in fields {
                            if name != "_" {
                                self.emit_line(&format!("(void){};", name));
                            }
                        }
                    }
                    _ => {}
                }
                Ok(())
            }
            Stmt::Block(stmts) => {
                self.emit_line("{");
                self.indent_level_inc();
                self.visit_scoped_stmts(stmts)?;
                self.indent_level_dec();
                self.emit_line("}");
                Ok(())
            }
            Stmt::ThisBlock(stmts) => {
                for s in stmts {
                    self.visit_stmt(s)?;
                }
                Ok(())
            }
            Stmt::ReturnStmt(expr) => {
                // Pop try buffers before returning (control-flow exit).
                self.emit_try_pops();
                match expr {
                    Some(e) => {
                        let return_type = self.current_return_type.clone();
                        let code = self.visit_expr_with_expected_type(e, return_type.as_ref())?;
                        // `char[]` returns (`char*`) receiving an immutable
                        // `str` (`const char*`) need an explicit cast to
                        // satisfy -Wdiscarded-qualifiers.
                        let code = if return_type
                            .as_ref()
                            .and_then(|rt| types::c_type(rt).ok())
                            .as_deref()
                            == Some("char*")
                            && self
                                .expr_type(e)
                                .and_then(|t| types::c_type(&t).ok())
                                .as_deref()
                                == Some("const char*")
                        {
                            format!("(char*)({})", code)
                        } else {
                            code
                        };
                        // `return this` in a method whose return type is a
                        // struct value (not pointer) needs dereferencing:
                        // `this` is `Type*` but the function returns `Type`.
                        // Likewise `return val` where `val: T&` lowers to
                        // `T*` while the return type is the value `T`.
                        let expr_ct = self.expr_type(e).and_then(|t| types::c_type(&t).ok());
                        let ret_ct = return_type.as_ref().and_then(|rt| types::c_type(rt).ok());
                        let ref_to_value = matches!(
                            (&expr_ct, &ret_ct),
                            (Some(e), Some(r))
                                if e.trim_end().ends_with('*') && !r.trim_end().ends_with('*')
                        );
                        let needs_deref = ref_to_value
                            || (matches!(e, Expr::This)
                                && self.current_return_type.as_ref().is_some_and(|rt| {
                                    matches!(rt, BaseType::Struct { .. } | BaseType::Blueprint { .. })
                                }));
                        if needs_deref {
                            self.emit_line(&format!("return *{};", code));
                        } else {
                            self.emit_line(&format!("return {};", code));
                        }
                    }
                    None => {
                        if self.promote_void_main {
                            self.emit_line("return 0;");
                        } else {
                            self.emit_line("return;");
                        }
                    }
                }
                Ok(())
            }
            Stmt::IfStmt {
                condition,
                then_block,
                else_block,
            } => {
                let cond = self.visit_expr(condition)?;
                self.emit_line(&format!("if ({}) {{", cond));
                self.indent_level_inc();
                self.visit_scoped_stmts(then_block)?;
                self.indent_level_dec();
                if let Some(eb) = else_block {
                    self.emit_line("} else {");
                    self.indent_level_inc();
                    self.visit_scoped_stmts(eb)?;
                    self.indent_level_dec();
                }
                self.emit_line("}");
                Ok(())
            }
            Stmt::WhileStmt { condition, body } => {
                let cond = self.visit_expr(condition)?;
                self.emit_line(&format!("while ({}) {{", cond));
                self.indent_level_inc();
                self.loop_depth += 1;
                self.visit_either_block(body)?;
                self.loop_depth -= 1;
                self.indent_level_dec();
                self.emit_line("}");
                Ok(())
            }
            Stmt::DoWhileStmt { body, condition } => {
                self.emit_line("do {");
                self.indent_level_inc();
                self.loop_depth += 1;
                self.visit_either_block(body)?;
                self.loop_depth -= 1;
                self.indent_level_dec();
                let cond = self.visit_expr(condition)?;
                self.emit_line(&format!("}} while ({});", cond));
                Ok(())
            }
            Stmt::ForStmt {
                init,
                condition,
                increment,
                body,
            } => {
                let init_code = match init {
                    Some(s) => self.stmt_to_string(s)?,
                    None => String::new(),
                };
                let cond_code = match condition {
                    Some(e) => self.visit_expr(e)?,
                    None => String::new(),
                };
                let inc_code = match increment {
                    Some(s) => self.stmt_to_string(s)?,
                    None => String::new(),
                };
                self.emit_line(&format!(
                    "for ({}; {}; {}) {{",
                    init_code, cond_code, inc_code
                ));
                self.indent_level_inc();
                self.loop_depth += 1;
                self.visit_either_block(body)?;
                self.loop_depth -= 1;
                self.indent_level_dec();
                self.emit_line("}");
                Ok(())
            }
            Stmt::ForInStmt {
                item,
                iterable,
                body,
            } => {
                if let Expr::Identifier(pack_name) = iterable
                    && let Some(pack_values) = self.generic_variadic_packs.get(pack_name).cloned()
                {
                    let item_name = match item.as_ref() {
                        Stmt::Declaration(Decl::VarDecl { name, .. }) => name.clone(),
                        Stmt::ExpressionStmt(Expr::Identifier(name))
                        | Stmt::CallStmt(Expr::Identifier(name)) => name.clone(),
                        _ => {
                            return Err(self.unsupported_with_context(
                                "heterogeneous variadic loop item must be an identifier",
                            ));
                        }
                    };
                    for (value_name, value_type) in pack_values {
                        let item_c_type = types::c_type(&value_type)?;
                        let previous_type = self.var_types.insert(item_name.clone(), value_type);
                        self.emit_line("do {");
                        self.indent_level_inc();
                        self.emit_line(&format!("{} {} = {};", item_c_type, item_name, value_name));
                        self.emit_line(&format!("(void){};", item_name));
                        self.loop_depth += 1;
                        match body {
                            EitherBlock::Inline(stmts) => {
                                for statement in stmts {
                                    self.visit_stmt(statement)?;
                                }
                            }
                            EitherBlock::External(expr) => {
                                let code = self.visit_expr(expr)?;
                                self.emit_line(&format!("{};", code));
                            }
                        }
                        self.loop_depth -= 1;
                        self.indent_level_dec();
                        self.emit_line("} while (0);");
                        if let Some(previous_type) = previous_type {
                            self.var_types.insert(item_name.clone(), previous_type);
                        } else {
                            self.var_types.remove(&item_name);
                        }
                    }
                    return Ok(());
                }
                let iterable_type = self.expr_type(iterable).ok_or_else(|| {
                    self.unsupported_with_context("for-in over an untyped C99 value")
                })?;
                let iterable_type = types::normalize_wrapper_type(&iterable_type);
                let item_name = match item.as_ref() {
                    Stmt::Declaration(Decl::VarDecl { name, .. }) => name.clone(),
                    Stmt::ExpressionStmt(Expr::Identifier(name))
                    | Stmt::CallStmt(Expr::Identifier(name)) => name.clone(),
                    _ => {
                        return Err(
                            self.unsupported_with_context("for-in item must be an identifier")
                        );
                    }
                };
                self.label_counter += 1;
                let index = format!("__fl_for_idx_{}", self.label_counter);
                let src_name = format!("__fl_for_src_{}", self.label_counter);

                if let BaseType::Array { base_type, size } = &iterable_type {
                    // Fast path: length-headered `T*` index loop. The source
                    // is materialized once so rvalue iterables
                    // (`arr.chain(other)`, `range(...)`) are not evaluated
                    // twice.
                    let src_ty = types::c_type(&iterable_type)?;
                    let src_code = self.visit_expr(iterable)?;
                    self.emit_line(&format!("{} {} = {};", src_ty, src_name, src_code));
                    let length_code = if let Expr::Identifier(name) = iterable
                        && let Some(length_name) = self.variadic_lengths.get(name)
                    {
                        length_name.clone()
                    } else if let Some(size) = size.as_ref() {
                        self.visit_expr(size)?
                    } else {
                        self.runtime_helpers
                            .insert(crate::backend::c::runtime::C99RuntimeHelper::Array);
                        format!("(size_t)__fl_array_len((const void*)({}))", src_name)
                    };
                    let item_c_type = types::c_type(base_type)?;
                    let item_type = (**base_type).clone();
                    let previous_type = self.var_types.insert(item_name.clone(), item_type);
                    self.emit_line(&format!(
                        "for (size_t {} = 0; {} < ({}); ++{}) {{",
                        index, index, length_code, index
                    ));
                    self.indent_level_inc();
                    self.emit_line(&format!(
                        "{} {} = {}[{}];",
                        item_c_type, item_name, src_name, index
                    ));
                    self.loop_depth += 1;
                    match body {
                        EitherBlock::Inline(stmts) => {
                            for statement in stmts {
                                self.visit_stmt(statement)?;
                            }
                        }
                        EitherBlock::External(expr) => {
                            let code = self.visit_expr(expr)?;
                            self.emit_line(&format!("{};", code));
                        }
                    }
                    self.loop_depth -= 1;
                    self.indent_level_dec();
                    self.emit_line("}");
                    if let Some(previous_type) = previous_type {
                        self.var_types.insert(item_name, previous_type);
                    } else {
                        self.var_types.remove(&item_name);
                    }
                    return Ok(());
                }

                // Iterator protocol: `coll-.iter()` yields an iterator value;
                // `is_done_iter()`/`next()` are its handle methods. Types
                // that are themselves iterable (they expose `is_done_iter`
                // and `next` but no `iter`) iterate over themselves,
                // mirroring C++'s `fastlang_get_iter` fallback.
                let iter_sig = self.find_handle_sig(&iterable_type, "iter").cloned();
                let self_iterates = iter_sig.is_none()
                    && self
                        .find_handle_sig(&iterable_type, "is_done_iter")
                        .is_some()
                    && self
                        .find_handle_sig(&iterable_type, "next")
                        .is_some();
                if iter_sig.is_none() && !self_iterates {
                    return Err(self.unsupported_with_context(
                        "for-in requires an array or a type with an `iter` handle",
                    ));
                }
                let (iter_c_type, iter_code, iter_next_ty) = if let Some(iter_sig) = &iter_sig {
                    self.note_called_speculative(&iter_sig.c_name);
                    let iter_code = self.visit_handle_call(iterable, "iter", &[])?;
                    (
                        types::c_type(&iter_sig.ret)?,
                        iter_code,
                        iter_sig.ret.clone(),
                    )
                } else {
                    (
                        types::c_type(&iterable_type)?,
                        self.visit_expr(iterable)?,
                        iterable_type.clone(),
                    )
                };
                self.emit_line("{");
                self.indent_level_inc();
                self.emit_line(&format!("{} {} = {};", iter_c_type, index, iter_code));
                let is_done_name = self
                    .find_handle_c_name(iter_c_type.trim_end_matches('*'), "is_done_iter")
                    .ok_or_else(|| {
                        self.unsupported_with_context(
                            "for-in iterator type lacks an `is_done_iter` handle",
                        )
                    })?;
                let next_name = self
                    .find_handle_c_name(iter_c_type.trim_end_matches('*'), "next")
                    .ok_or_else(|| {
                        self.unsupported_with_context("for-in iterator type lacks a `next` handle")
                    })?;
                self.note_called_speculative(&is_done_name);
                self.note_called_speculative(&next_name);
                let next_sig = self.find_handle_sig(&iter_next_ty, "next").cloned();
                let item_type = next_sig
                    .as_ref()
                    .map(|sig| sig.ret.clone())
                    .unwrap_or(BaseType::Unknown);
                let item_c_type = types::c_type(&item_type)?;
                let previous_type = self.var_types.insert(item_name.clone(), item_type);
                self.emit_line(&format!("while (!{}(&{})) {{", is_done_name, index));
                self.indent_level_inc();
                self.emit_line(&format!(
                    "{} {} = {}(&{});",
                    item_c_type, item_name, next_name, index
                ));
                self.loop_depth += 1;
                match body {
                    EitherBlock::Inline(stmts) => {
                        for statement in stmts {
                            self.visit_stmt(statement)?;
                        }
                    }
                    EitherBlock::External(expr) => {
                        let code = self.visit_expr(expr)?;
                        self.emit_line(&format!("{};", code));
                    }
                }
                self.loop_depth -= 1;
                self.indent_level_dec();
                self.emit_line("}");
                if let Some(previous_type) = previous_type {
                    self.var_types.insert(item_name, previous_type);
                } else {
                    self.var_types.remove(&item_name);
                }
                self.indent_level_dec();
                self.emit_line("}");
                Ok(())
            }
            Stmt::LoopStmt { count, body } => {
                match count {
                    Some(c) => {
                        let n = self.visit_expr(c)?;
                        self.label_counter += 1;
                        let lbl = format!("__loop_{}", self.label_counter);
                        self.emit_line(&format!(
                            "for (int32_t {} = 0; {} < ({}); {}++) {{",
                            lbl, lbl, n, lbl
                        ));
                        self.indent_level_inc();
                        self.loop_depth += 1;
                        self.visit_either_block(body)?;
                        self.loop_depth -= 1;
                        self.indent_level_dec();
                        self.emit_line("}");
                    }
                    None => {
                        self.emit_line("for (;;) {");
                        self.indent_level_inc();
                        self.loop_depth += 1;
                        self.visit_either_block(body)?;
                        self.loop_depth -= 1;
                        self.indent_level_dec();
                        self.emit_line("}");
                    }
                }
                Ok(())
            }
            Stmt::BreakStmt => {
                // Pop try buffers before breaking (control-flow exit).
                self.emit_try_pops();
                self.emit_line("break;");
                Ok(())
            }
            Stmt::ContinueStmt => {
                self.emit_try_pops();
                if let Some(next) = self.fn_label_next {
                    if next == 0 {
                        if let Some(body) = self.fn_label_leave_body.clone() {
                            for statement in body {
                                self.visit_stmt(&statement)?;
                            }
                        }
                        if let Some(ret) = self.current_return_type.clone() {
                            let c_type = types::c_type(&ret)?;
                            if c_type == "void" {
                                self.emit_line("return;");
                            } else {
                                self.emit_line(&format!("return ({}){{0}};", c_type));
                            }
                        }
                    } else {
                        self.emit_line(&format!("__target_state = {};", next));
                        self.emit_line("continue;");
                    }
                } else {
                    self.emit_line("continue;");
                }
                Ok(())
            }
            Stmt::GotoStmt(expr) => {
                let target = match expr {
                    Expr::Label(name) => name.trim_start_matches('@').to_string(),
                    Expr::Identifier(name) => name.trim_start_matches('@').to_string(),
                    _ => return Err(self.unsupported_with_context("non-identifier goto target")),
                };
                match self
                    .fn_label_states
                    .as_ref()
                    .and_then(|states| states.get(&target).copied())
                {
                    Some(state) => {
                        self.emit_try_pops();
                        self.emit_line(&format!("__target_state = {};", state));
                        self.emit_line("continue;");
                        Ok(())
                    }
                    None if self.fn_label_states.is_some() => Err(format!(
                        "Semantic Error: unknown function label '@{}'",
                        target
                    )),
                    None => {
                        Err(self
                            .unsupported_with_context("goto outside a function label dispatcher"))
                    }
                }
            }
            Stmt::LeaveStmt => {
                self.emit_try_pops();
                if let Some(body) = self.fn_label_leave_body.clone() {
                    for statement in body {
                        self.visit_stmt(&statement)?;
                    }
                }
                if let Some(ret) = self.current_return_type.clone() {
                    let c_type = types::c_type(&ret)?;
                    if c_type == "void" {
                        self.emit_line("return;");
                    } else {
                        self.emit_line(&format!("return ({}){{0}};", c_type));
                    }
                }
                Ok(())
            }
            Stmt::ExpressionStmt(e) => {
                let code = self.visit_expr(e)?;
                self.emit_line(&format!("{};", code));
                Ok(())
            }
            Stmt::CallStmt(e) => {
                let code = self.visit_expr(e)?;
                self.emit_line(&format!("{};", code));
                Ok(())
            }
            Stmt::ReassignStmt { target, op, value } => {
                // Struct compound assignment: `v += w` -> `v = Vec2__add(&v, w)`.
                if let Some(lowered) = self.try_struct_reassign(target, op, value)? {
                    self.emit_line(&format!("{};", lowered));
                    return Ok(());
                }
                // Propagate the target's type so enum variant constructors
                // (`x = Some(v)`) resolve the correct monomorphized enum.
                let expected = self.expr_type(target);
                let t = self.visit_expr(target)?;
                let v = match expected.as_ref() {
                    Some(ty) => self.visit_expr_with_expected_type(value, Some(ty))?,
                    None => self.visit_expr(value)?,
                };
                let cop = match op.as_str() {
                    "=" | "" => "=",
                    "->" => "=",
                    other => other,
                };
                // `str += x` lowers to `s = __fl_str_cat(s, x)`: `str` is
                // `const char*` in C99 and has no `+=` operator.
                let target_bt = match target {
                    Expr::Cast { target_type, .. } => Some(target_type.clone()),
                    _ => expected.clone(),
                };
                if op == "+="
                    && matches!(target_bt, Some(BaseType::Str))
                    && (self.expr_str_like(value)
                        || matches!(
                            self.expr_type(value),
                            Some(BaseType::Char | BaseType::UChar)
                        ))
                {
                    self.runtime_helpers
                        .insert(crate::backend::c::runtime::C99RuntimeHelper::StrConcat);
                    let r_char = matches!(
                        self.expr_type(value),
                        Some(BaseType::Char | BaseType::UChar)
                    );
                    if r_char {
                        self.emit_line(&format!(
                            "{} = __fl_str_cat_char((const char*)({}), (int)({}));",
                            t, t, v
                        ));
                    } else {
                        self.emit_line(&format!(
                            "{} = __fl_str_cat((const char*)({}), (const char*)({}));",
                            t, t, v
                        ));
                    }
                    return Ok(());
                }
                // `mutRef`/`ref` collapse to `T*` in C99. Compound
                // assignment (`+=`, `-=`, ...) writes through the reference
                // (`*p op= v`, matching C++ `add_reassign` -> `*ptr += v`),
                // while plain `=` rebinds the pointer like C++ `operator=`.
                let is_compound = !matches!(op.as_str(), "=" | "" | ":=" | "->" | "=>");
                let is_ref_target = is_compound
                    && target_bt.as_ref().is_some_and(|ty| {
                        let (name, generics) = match ty {
                            BaseType::Blueprint { name, generics, .. }
                            | BaseType::Struct { name, generics, .. } => {
                                (name.as_str(), generics.as_slice())
                            }
                            _ => return false,
                        };
                        let leaf = name.rsplit("::").next().unwrap_or(name);
                        matches!(leaf, "mutRef" | "ref") && !generics.is_empty()
                    });
                if is_ref_target {
                    self.emit_line(&format!("(*({})) {} {};", t, cop, v));
                } else {
                    self.emit_line(&format!("{} {} {};", t, cop, v));
                }
                Ok(())
            }
            Stmt::UsingStmt(_) => Ok(()),
            Stmt::ThrowStmt(expr) => {
                self.runtime_helpers
                    .insert(crate::backend::c::runtime::C99RuntimeHelper::Exception);
                let val = self.visit_expr(expr)?;
                let ty_name = self.expr_type_name(expr);
                // Store the thrown value and its type, then unwind to the
                // nearest enclosing try via longjmp. Pointer-sized values
                // (strings, pointers) are stored directly; integers go
                // through intptr_t to avoid truncation.
                let is_ptr = self
                    .expr_type(expr)
                    .map(|bt| {
                        types::is_string(&bt)
                            || matches!(bt, BaseType::RawPointer(_) | BaseType::Address(_))
                    })
                    .unwrap_or(false);
                let is_struct = self
                    .expr_type(expr)
                    .map(|bt| matches!(bt, BaseType::Struct { .. } | BaseType::Blueprint { .. }))
                    .unwrap_or(false);
                let store_val = if is_struct {
                    // Struct values are boxed on the heap: the throwing
                    // frame is unwound by longjmp, so a pointer into it
                    // would dangle in the catch handler.
                    let ct = self
                        .expr_type(expr)
                        .and_then(|ty| types::c_type(&ty).ok())
                        .unwrap_or_else(|| "void*".to_string());
                    format!(
                        "(void*)__fl_exc_box(&(({}[]){{{}}})[0], sizeof({}))",
                        ct, val, ct
                    )
                } else if is_ptr {
                    format!("(void*)({})", val)
                } else {
                    format!("(void*)(intptr_t)({})", val)
                };
                self.emit_line(&format!(
                    "__fast_exc_vals[__fast_exc_depth - 1] = {};",
                    store_val
                ));
                self.emit_line(&format!(
                    "__fast_exc_types[__fast_exc_depth - 1] = \"{}\";",
                    ty_name
                ));
                self.emit_line("longjmp(__fast_exc_bufs[__fast_exc_depth - 1], 1);");
                Ok(())
            }
            Stmt::SwitchStmt {
                condition, cases, ..
            } => {
                let enum_name = match self.expr_type(condition).as_ref() {
                    Some(ty @ BaseType::Enum { .. }) | Some(ty @ BaseType::Blueprint { .. }) => {
                        Some(types::c_type(ty)?)
                    }
                    _ => None,
                };
                let mut condition_code = self.visit_expr(condition)?;
                // `match this` inside a method: `this` is `EnumType*`, so
                // dereference it to match on the enum value.
                if enum_name.is_some() && matches!(condition, Expr::This) {
                    condition_code = format!("(*{})", condition_code);
                }
                let match_temp = if let Some(name) = &enum_name {
                    self.label_counter += 1;
                    let temp = format!("__match_val_{}", self.label_counter);
                    self.emit_line(&format!("{} {} = {};", name, temp, condition_code));
                    Some(temp)
                } else {
                    None
                };
                let switch_code = match &match_temp {
                    Some(temp) => format!("{}.tag", temp),
                    None => condition_code,
                };
                self.emit_line(&format!("switch ({}) {{", switch_code));
                self.indent_level_inc();
                for case in cases {
                    let Stmt::CaseStmt { option, body, .. } = case else {
                        continue;
                    };
                    let is_default = matches!(option, Expr::Identifier(name) if name == "void");
                    let (variant, tuple_bindings, struct_bindings) = match option {
                        Expr::Call { callee, args, .. } => {
                            let variant = match &**callee {
                                Expr::NamespaceAccess { property, .. } => match &**property {
                                    Expr::Identifier(name) => name.clone(),
                                    _ => String::new(),
                                },
                                Expr::Identifier(name) => name.clone(),
                                _ => String::new(),
                            };
                            (variant, args.as_slice(), Vec::new())
                        }
                        Expr::Instantiate { target, args } => {
                            let variant = match &**target {
                                Expr::NamespaceAccess { property, .. } => match &**property {
                                    Expr::Identifier(name) => name.clone(),
                                    _ => String::new(),
                                },
                                _ => String::new(),
                            };
                            let fields = args
                                .first()
                                .and_then(|arg| match arg {
                                    Expr::ObjectLiteral(stmts) => {
                                        Some(pattern_field_bindings(stmts))
                                    }
                                    _ => None,
                                })
                                .unwrap_or_default();
                            (variant, &[][..], fields)
                        }
                        Expr::NamespaceAccess { property, .. } => {
                            let variant = match &**property {
                                Expr::Identifier(name) => name.clone(),
                                _ => String::new(),
                            };
                            (variant, &[][..], Vec::new())
                        }
                        Expr::Identifier(name) if name != "void" => {
                            (name.clone(), &[][..], Vec::new())
                        }
                        _ => (String::new(), &[][..], Vec::new()),
                    };

                    if is_default {
                        self.emit_line("default: {");
                    } else {
                        // Alternation patterns (`1 | 2 | 3 =>`) lower to
                        // stacked `case` labels, one per leaf.
                        let mut leaves = Vec::new();
                        collect_match_alternatives(option, &mut leaves);
                        let mut labels = String::new();
                        if leaves.len() > 1 {
                            for leaf in &leaves {
                                let tag = match enum_name.as_deref() {
                                    Some(name) => match leaf_variant_name(leaf) {
                                        Some(v) => format!("{}_{}", name, v),
                                        None => String::new(),
                                    },
                                    None => self.visit_expr(leaf)?,
                                };
                                if tag.is_empty() {
                                    labels.clear();
                                    break;
                                }
                                labels.push_str(&format!("case {}: ", tag));
                            }
                        }
                        if labels.is_empty() {
                            let tag = match enum_name.as_deref() {
                                Some(name) => format!("{}_{}", name, variant),
                                // Scalar match: the case label is the pattern
                                // expression itself (`0 =>`, `'a' =>`, `SOME_CONST =>`).
                                None => self.visit_expr(option)?,
                            };
                            self.emit_line(&format!("case {}: {{", tag));
                        } else {
                            self.emit_line(&format!("{}{{", labels));
                        }
                    }
                    self.indent_level_inc();

                    if !is_default && let Some(enum_name) = enum_name.as_deref() {
                        let enum_variant = self
                            .enums
                            .iter()
                            .find(|def| def.name == enum_name)
                            .and_then(|def| {
                                def.variants
                                    .iter()
                                    .find(|item| item.name == variant)
                                    .cloned()
                            });
                        let Some(match_temp) = match_temp.as_deref() else {
                            return Err(
                                self.unsupported_with_context("payload binding in non-enum match")
                            );
                        };
                        if let Some(enum_variant) = enum_variant {
                            match &enum_variant.payload {
                                EnumVariantPayload::None => {}
                                EnumVariantPayload::Tuple(payload_types) => {
                                    if !tuple_bindings.is_empty()
                                        && tuple_bindings.len() != payload_types.len()
                                    {
                                        return Err(format!(
                                            "C99 match pattern for `{}::{}` expects {} payload bindings, got {}",
                                            enum_name,
                                            variant,
                                            payload_types.len(),
                                            tuple_bindings.len()
                                        ));
                                    }
                                    for (index, (binding, payload_type)) in
                                        tuple_bindings.iter().zip(payload_types).enumerate()
                                    {
                                        let Expr::Identifier(name) = binding else {
                                            return Err(self.unsupported_with_context(
                                                "non-identifier enum payload pattern",
                                            ));
                                        };
                                        if name == "_" {
                                            continue;
                                        }
                                        let c_type = types::c_type(payload_type)?;
                                        self.emit_line(&format!(
                                            "{} {} = {}.{}_{};",
                                            c_type, name, match_temp, variant, index
                                        ));
                                        self.emit_line(&format!("(void){};", name));
                                        self.var_types.insert(name.clone(), payload_type.clone());
                                    }
                                }
                                EnumVariantPayload::Struct(payload_fields) => {
                                    for (field_name, binding_name) in &struct_bindings {
                                        let Some(field) = payload_fields
                                            .iter()
                                            .find(|field| field.name == *field_name)
                                        else {
                                            return Err(format!(
                                                "unknown match payload field `{}::{}`",
                                                variant, field_name
                                            ));
                                        };
                                        if binding_name == "_" {
                                            continue;
                                        }
                                        let c_type = types::c_type(&field.type_node)?;
                                        self.emit_line(&format!(
                                            "{} {} = {}.{}_{};",
                                            c_type, binding_name, match_temp, variant, field_name
                                        ));
                                        self.emit_line(&format!("(void){};", binding_name));
                                        self.var_types
                                            .insert(binding_name.clone(), field.type_node.clone());
                                    }
                                }
                            }
                        }
                    }

                    self.visit_scoped_stmts(body)?;
                    if !is_default {
                        self.emit_line("break;");
                    }
                    self.indent_level_dec();
                    self.emit_line("}");
                }
                self.indent_level_dec();
                self.emit_line("}");
                Ok(())
            }
            Stmt::TryCatchStmt { try_block, catches } => self.emit_try_catch(try_block, catches),
            // Compile-time validation blocks are evaluated (or skipped) by the
            // middle-end; backends treat them as no-ops, matching the C++
            // backend.
            Stmt::CompileValidation { .. } => Ok(()),
            Stmt::DelStmt { target, is_array } => self.visit_del_stmt(target, *is_array),
            // All other statement kinds are outside the C99 subset; emit a
            // clean error naming the unsupported feature.
            _ => Err(self.unsupported_with_context(&format!("statement {:?}", stmt))),
        }
    }

    /// Visits a statement list that forms a C scope (block, branch, loop
    /// body, function body) and emits `drop` handle calls for stack
    /// variables declared directly in it, in reverse declaration order —
    /// C99 has no destructors, so scope exit must run them explicitly.
    /// Variables consumed by `del` are skipped via `dropped_local_vars`.
    pub(crate) fn visit_scoped_stmts(&mut self, stmts: &[Stmt]) -> Result<(), String> {
        let mut decls: Vec<(String, BaseType)> = Vec::new();
        for s in stmts {
            self.visit_stmt(s)?;
            if let Stmt::Declaration(Decl::VarDecl { name, type_node, .. }) = s {
                decls.push((name.clone(), type_node.clone()));
            }
        }
        for (name, declared) in decls.iter().rev() {
            if self.dropped_local_vars.contains(name) {
                continue;
            }
            let ty = self.var_types.get(name).cloned().unwrap_or_else(|| declared.clone());
            let norm = types::normalize_wrapper_type(&ty);
            if matches!(
                norm,
                BaseType::RawPointer(_) | BaseType::Address(_) | BaseType::Array { .. }
            ) || matches!(norm, BaseType::Str | BaseType::UStr)
            {
                continue;
            }
            let Ok(ct) = types::c_type(&norm) else {
                continue;
            };
            if ct.trim_end().ends_with('*') {
                continue;
            }
            if let Some(drop_c) = self.find_handle_c_name(&ct, "drop") {
                self.note_called_speculative(&drop_c);
                self.emit_line(&format!("{}(&{});", drop_c, name));
            }
        }
        Ok(())
    }

    /// Emits `del target` / `del target[]`, mirroring the C++ backend:
    /// dynamic arrays free their length-headered buffer, heap pointers run
    /// the pointee's `drop` handle then `__fl_free`, and stack values with a
    /// `drop` handle run it on their address. Non-owning/static values emit
    /// nothing.
    fn visit_del_stmt(&mut self, target: &Expr, is_array: bool) -> Result<(), String> {
        use crate::backend::c::runtime::C99RuntimeHelper;
        let code = self.visit_expr(target)?;
        if is_array {
            self.runtime_helpers.insert(C99RuntimeHelper::Array);
            self.emit_line(&format!("__fl_array_free({});", code));
            return Ok(());
        }
        let ty = self
            .del_target_type(target)
            .map(|t| types::normalize_wrapper_type(&t));
        match ty {
            Some(BaseType::Array { size, .. }) => {
                // `T[]` lowers to a length-headered heap buffer; fixed-size
                // arrays are stack storage and must not be freed.
                if size.iter().next().is_none() {
                    self.runtime_helpers.insert(C99RuntimeHelper::Array);
                    self.emit_line(&format!("__fl_array_free({});", code));
                }
            }
            Some(BaseType::RawPointer(inner)) | Some(BaseType::Address(inner)) => {
                // Heap pointer: run the pointee's `drop` handle (if any),
                // then release the allocation itself.
                let owner = types::c_type(&inner)
                    .map(|ct| ct.trim_end_matches('*').to_string())
                    .unwrap_or_default();
                if !owner.is_empty()
                    && let Some(drop_c) = self.find_handle_c_name(&owner, "drop")
                {
                    self.note_called_speculative(&drop_c);
                    self.emit_line(&format!("{}({});", drop_c, code));
                }
                self.runtime_helpers.insert(C99RuntimeHelper::Heap);
                self.emit_line(&format!("__fl_free({});", code));
            }
            Some(other) => {
                // Stack value: only types with a `drop` handle need action.
                let ct = types::c_type(&other)?;
                if let Some(drop_c) = self.find_handle_c_name(&ct, "drop") {
                    self.note_called_speculative(&drop_c);
                    self.emit_line(&format!("{}(&{});", drop_c, code));
                }
            }
            None => {
                self.emit_line(&format!("(void){};", code));
            }
        }
        // Scope exit must not re-run `drop` for a variable consumed here.
        if let Expr::Identifier(name) = target {
            self.dropped_local_vars.insert(name.clone());
        }
        Ok(())
    }

    /// Best-effort type of a `del` target: identifiers come from
    /// `var_types`, `this.field`/`obj.field` resolve through the owner
    /// struct's field table, everything else falls back to `expr_type`.
    fn del_target_type(&self, target: &Expr) -> Option<BaseType> {
        match target {
            Expr::Identifier(name) => self.var_types.get(name).cloned(),
            Expr::PropertyAccess { object, property } => {
                let owner_ty = match object.as_ref() {
                    Expr::This => self.impl_target.clone().map(|name| BaseType::Struct {
                        name,
                        fields: Box::default(),
                        methods: Box::default(),
                        generics: Vec::new(),
                    }),
                    Expr::Identifier(name) => self.var_types.get(name).cloned(),
                    _ => self.expr_type(object),
                }?;
                self.struct_field_type(&owner_ty, property)
            }
            _ => self.expr_type(target),
        }
    }

    /// Looks up `field`'s declared type on the struct/blueprint `owner_ty`
    /// by matching lowered C names (mono `__fl_*` names, written names, and
    /// pointee names for pointer receivers).
    fn struct_field_type(&self, owner_ty: &BaseType, field: &str) -> Option<BaseType> {
        let norm = types::normalize_wrapper_type(owner_ty);
        let mut names: Vec<String> = Vec::new();
        if let Ok(ct) = types::c_type(&norm) {
            names.push(ct.trim_end_matches('*').to_string());
        }
        if let BaseType::RawPointer(inner) | BaseType::Address(inner) = &norm
            && let Ok(ct) = types::c_type(inner)
        {
            names.push(ct);
        }
        if let Some(bn) = norm.blueprint_name() {
            names.push(bn.to_string());
        }
        self.structs
            .iter()
            .filter(|s| names.iter().any(|n| n == &s.name))
            .find_map(|s| {
                s.fields
                    .iter()
                    .find(|(n, _)| n == field)
                    .map(|(_, t)| t.clone())
            })
    }

    /// Emits a local declaration statement.
    fn visit_local_decl(&mut self, decl: &Decl) -> Result<(), String> {
        match decl {
            Decl::VarDecl {
                type_node,
                name,
                value,
                assign_op,
                ..
            } => {
                // Bare `lambda`/`fn` types (no parameter list, unknown
                // return) infer their signature from the lambda literal.
                let bare_fn_ty = types::fn_signature(type_node).is_some_and(|(p, _)| {
                    p.is_empty()
                        && matches!(
                            type_node,
                            BaseType::Lambda { .. } | BaseType::Fn { .. } | BaseType::Method { .. }
                        )
                }) && matches!(type_node, BaseType::Lambda { return_type, .. }
                    | BaseType::Fn { return_type, .. }
                    | BaseType::Method { return_type, .. } if matches!(**return_type, BaseType::Unknown | BaseType::Auto));
                let infer_ty =
                    matches!(type_node, BaseType::Unknown | BaseType::Auto) || bare_fn_ty;
                let ct = if infer_ty {
                    self.expr_type(value)
                        .and_then(|bt| types::c_type(&bt).ok())
                        .unwrap_or_else(|| "int32_t".to_string())
                } else {
                    types::c_type(type_node)?
                };
                let registered_type = if infer_ty {
                    self.expr_type(value).unwrap_or_else(|| type_node.clone())
                } else {
                    type_node.clone()
                };
                self.var_types.insert(name.clone(), registered_type.clone());
                // String-literal initializers for char/uchar buffers and
                // `ustr` need length-headered runtime construction, not a
                // bare C string cast: `array<char> s = "..."`,
                // `array<uchar> s = u"..."`, `ustr s = u"..."`.
                if let Expr::LiteralString(lit) | Expr::LiteralUString(lit) = value {
                    let buf_kind = match &registered_type {
                        BaseType::Array { base_type, size }
                            if size.is_none()
                                && matches!(
                                    base_type.as_ref(),
                                    BaseType::Char | BaseType::UChar
                                ) =>
                        {
                            Some(matches!(base_type.as_ref(), BaseType::UChar))
                        }
                        BaseType::UStr => Some(true),
                        _ => None,
                    };
                    if let Some(is_uchar_buf) = buf_kind {
                        use crate::backend::c::runtime::C99RuntimeHelper;
                        self.runtime_helpers.insert(C99RuntimeHelper::Ustr);
                        let lit_code = format!("\"{}\"", crate::backend::c::expr::escape_c_string(lit));
                        let init = if is_uchar_buf {
                            "__fl_ustr_create".to_string()
                        } else {
                            "__fl_charbuf_create".to_string()
                        };
                        self.emit_line(&format!("{} {} = {}({});", ct, name, init, lit_code));
                        return Ok(());
                    }
                }
                // `ustr u = 'x'` builds a single-code-point unicode string.
                if matches!(registered_type, BaseType::UStr)
                    && matches!(value, Expr::LiteralUChar(_) | Expr::LiteralChar(_))
                {
                    use crate::backend::c::runtime::C99RuntimeHelper;
                    self.runtime_helpers.insert(C99RuntimeHelper::Ustr);
                    let val = self.visit_expr(value)?;
                    self.emit_line(&format!(
                        "{} {} = __fl_ustr_from_codepoint((uint32_t)({}));",
                        ct, name, val
                    ));
                    return Ok(());
                }
                let is_uninit = matches!(value, Expr::Default(None))
                    || matches!(value, Expr::LiteralUndefined)
                    || assign_op.is_empty();
                // Function-typed locals (`lambda<...>`, `Fn<...>`) declare
                // as `ret (*name)(params)` — the type-only spelling
                // `ret (*)(params) name` is not valid C.
                if let Some((fp, fr)) = types::fn_signature(&registered_type) {
                    let decl = types::fn_ptr_decl(name, &fp, &fr)?;
                    if is_uninit || assign_op == "->" {
                        self.emit_line(&format!("{};", decl));
                    } else {
                        let val =
                            self.visit_expr_with_expected_type(value, Some(&registered_type))?;
                        self.emit_line(&format!("{} = {};", decl, val));
                    }
                    return Ok(());
                }
                if let Expr::New {
                    target,
                    type_node: new_type_node,
                    ..
                } = value
                {
                    let new_ct = types::c_type(new_type_node).ok();
                    let constructor = match &**target {
                        Expr::Instantiate { target, args } => {
                            let type_name = expr_name(target);
                            Some((
                                type_name
                                    .strip_prefix("struct::")
                                    .unwrap_or(&type_name)
                                    .to_string(),
                                args,
                            ))
                        }
                        Expr::Call { callee, args, .. } => Some((expr_name(callee), args)),
                        _ => None,
                    };
                    let new_args: &[Expr] = match target.as_ref() {
                        Expr::Instantiate { args, .. } | Expr::Call { args, .. } => args,
                        _ => &[],
                    };
                    let signature = constructor.and_then(|(type_name, args)| {
                        // Prefer the lowered C name of the `new T` type node
                        // (`node<T>` -> `__fl_struct_node_int32`) so generic
                        // constructors resolve; fall back to the written
                        // callee spelling.
                        let mut lookups = Vec::new();
                        // `new Box(7)` with omitted generic arguments resolves
                        // against the declared type's monomorphized
                        // constructor when it pins the same base type.
                        if let Ok(expected_ct) = types::c_type(&registered_type) {
                            let expected_base = registered_type
                                .blueprint_name()
                                .map(|n| n.rsplit("::").next().unwrap_or(n).to_string());
                            let new_base = new_type_node
                                .blueprint_name()
                                .map(|n| n.rsplit("::").next().unwrap_or(n).to_string())
                                .or_else(|| Some(type_name.clone()));
                            if expected_base.is_some() && expected_base == new_base {
                                lookups.push(expected_ct);
                            }
                        }
                        if let Some(ct) = &new_ct {
                            lookups.push(ct.clone());
                        }
                        lookups.push(type_name);
                        lookups.iter().find_map(|lookup| {
                            self.resolve_constructor_sig_args(lookup, args)
                                .cloned()
                                .map(|sig| (sig, args))
                        })
                    });
                    if let Some((signature, args)) = signature {
                        self.note_called_speculative(&signature.c_name);
                        let storage_type = ct.trim_end_matches('*');
                        if !ct.ends_with('*') {
                            // By-value struct/enum construction: `init`
                            // returns the filled value, so call it on a
                            // zero-initialized compound literal receiver.
                            let mut call_args = vec![format!("&(({}){{0}})", storage_type)];
                            call_args.extend(self.visit_call_args(args, Some(&signature), 1)?);
                            self.emit_line(&format!(
                                "{} {} = {}({});",
                                ct,
                                name,
                                signature.c_name,
                                call_args.join(", ")
                            ));
                        } else {
                            use crate::backend::c::runtime::C99RuntimeHelper;
                            self.runtime_helpers.insert(C99RuntimeHelper::Heap);
                            self.emit_line(&format!(
                                "{} {} = ({}*)__fl_malloc(sizeof({}));",
                                ct, name, storage_type, storage_type
                            ));
                            let mut call_args = vec![name.clone()];
                            call_args.extend(self.visit_call_args(args, Some(&signature), 1)?);
                            self.emit_line(&format!(
                                "*{} = {}({});",
                                name,
                                signature.c_name,
                                call_args.join(", ")
                            ));
                        }
                    } else if !ct.ends_with('*')
                        && (matches!(
                            registered_type,
                            BaseType::Blueprint { .. }
                                | BaseType::Block { .. }
                                | BaseType::Label { .. }
                        ) || (matches!(
                            registered_type,
                            BaseType::Struct { .. } | BaseType::Enum { .. }
                        ) && new_ct
                            .as_deref()
                            .is_some_and(|n| n.trim_end_matches('*') == ct.trim_end_matches('*'))))
                    {
                        // `T x = new T(args)` with no `init` constructor
                        // lowers to positional aggregate init (C++ `T(a, b)`)
                        // when the declared and allocated base types match;
                        // covered fields skip their declared default assigns.
                        if let Some((init_code, covered)) =
                            self.aggregate_new_code(&ct, new_args)?
                        {
                            self.emit_line(&format!("{} {} = {};", ct, name, init_code));
                            self.emit_field_default_assigns_skip(&ct, name, &covered)?;
                        } else {
                            self.emit_line(&format!("{} {} = {{0}};", ct, name));
                            self.emit_field_default_assigns(&ct, name)?;
                        }
                    } else if !ct.ends_with('*')
                        && matches!(
                            registered_type,
                            BaseType::Struct { .. } | BaseType::Enum { .. }
                        )
                    {
                        // `new T()` allocates the *new* type, which differs
                        // from the declared type: heap-allocate `new_ct` so a
                        // `T x = new U()` mismatch is a C type error, matching
                        // the C++ backend's `new U()` pointer semantics.
                        use crate::backend::c::runtime::C99RuntimeHelper;
                        self.runtime_helpers.insert(C99RuntimeHelper::Heap);
                        let new_storage = new_ct
                            .as_deref()
                            .unwrap_or(&ct)
                            .trim_end_matches('*');
                        self.emit_line(&format!(
                            "{} {} = ({}*)__fl_malloc(sizeof({}));",
                            ct, name, new_storage, new_storage
                        ));
                    } else if ct.ends_with('*')
                        && (matches!(new_type_node, BaseType::Array { .. })
                            || matches!(target.as_ref(), Expr::ArrayLiteral(_)))
                    {
                        // `new T[](...)` / `new T[elems]` / `new T[n]` /
                        // `new T[a, b, ...]`: length-headered dynamic array
                        // (freed via `del x[]` -> `__fl_array_free`).
                        use crate::backend::c::runtime::C99RuntimeHelper;
                        self.runtime_helpers.insert(C99RuntimeHelper::Array);
                        let elem_ty: &BaseType = match new_type_node {
                            BaseType::Array { base_type, .. } => base_type.as_ref(),
                            other => other,
                        };
                        let elem_ct = types::c_type(elem_ty)?;
                        match &**target {
                            Expr::ArrayLiteral(elems) => {
                                let mut parts = Vec::with_capacity(elems.len());
                                for elem in elems {
                                    let val = self.visit_expr_with_expected_type(
                                        elem,
                                        Some(elem_ty),
                                    )?;
                                    parts.push(format!("&(({}){{{}}})", elem_ct, val));
                                }
                                self.emit_line(&format!(
                                    "{} {} = ({}*)__fl_array_create((size_t){}, sizeof({}){});",
                                    ct,
                                    name,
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
                            _ => {
                                let count = if let BaseType::Array { size, .. } = new_type_node
                                    && let Some(sz) = size.iter().next()
                                {
                                    self.visit_expr(sz)?
                                } else if let Expr::ArrayAllocate { size: sz, .. } = target.as_ref()
                                {
                                    self.visit_expr(sz)?
                                } else {
                                    "0".to_string()
                                };
                                self.emit_line(&format!(
                                    "{} {} = ({}*)__fl_array_alloc(sizeof({}), (size_t)({}));",
                                    ct, name, elem_ct, elem_ct, count
                                ));
                            }
                        }
                    } else if ct.ends_with('*') {
                        // `new T(...)` with no constructor (e.g. `new int32(42)`
                        // or `new T[]`): heap-allocate a zeroed object and
                        // store the single argument through the pointer.
                        use crate::backend::c::runtime::C99RuntimeHelper;
                        self.runtime_helpers.insert(C99RuntimeHelper::Heap);
                        let storage_type = ct.trim_end_matches('*');
                        self.emit_line(&format!(
                            "{} {} = ({}*)__fl_malloc(sizeof({}));",
                            ct, name, storage_type, storage_type
                        ));
                        if new_args.len() == 1 {
                            let val = self
                                .visit_expr_with_expected_type(&new_args[0], Some(new_type_node))?;
                            self.emit_line(&format!("*{} = {};", name, val));
                        }
                    } else {
                        self.emit_line(&format!("{} {};", ct, name));
                    }
                } else if assign_op == "->" {
                    // `T x -> value` invokes the type's `arrow_assign` (or
                    // `arrow`) handle method after default-initializing,
                    // mirroring the C++ backend.
                    let type_c_name = types::c_type(&registered_type).unwrap_or_default();
                    let handle = self
                        .find_handle_c_name(&type_c_name, "arrow_assign")
                        .or_else(|| self.find_handle_c_name(&type_c_name, "arrow"));
                    if let Some(h) = handle {
                        self.note_called_speculative(&h);
                        let zero = if !ct.ends_with('*')
                            && matches!(
                                registered_type,
                                BaseType::Struct { .. }
                                    | BaseType::Blueprint { .. }
                                    | BaseType::Enum { .. }
                                    | BaseType::Block { .. }
                                    | BaseType::Label { .. }
                            ) {
                            " = {0}".to_string()
                        } else {
                            String::new()
                        };
                        self.emit_line(&format!("{} {}{};", ct, name, zero));
                        if !zero.is_empty() {
                            self.emit_field_default_assigns(&ct, name)?;
                        }
                        let val = self.visit_expr(value)?;
                        self.emit_line(&format!("{}(&{}, {});", h, name, val));
                    } else {
                        let val =
                            self.visit_expr_with_expected_type(value, Some(&registered_type))?;
                        self.emit_line(&format!("{} {} = {};", ct, name, val));
                    }
                } else if is_uninit {
                    // Zero-initialize aggregate locals so conditional early
                    // returns never read indeterminate fields (-Werror).
                    let zero_init = !ct.ends_with('*')
                        && matches!(
                            registered_type,
                            BaseType::Struct { .. }
                                | BaseType::Blueprint { .. }
                                | BaseType::Block { .. }
                                | BaseType::Label { .. }
                                | BaseType::Enum { .. }
                        );
                    if zero_init {
                        self.emit_line(&format!("{} {} = {{0}};", ct, name));
                        self.emit_field_default_assigns(&ct, name)?;
                    } else {
                        self.emit_line(&format!("{} {};", ct, name));
                    }
                } else {
                    // `T x = value` dispatches to the type's `equal_assign`
                    // handle when one exists (mirroring the C++ backend):
                    // default-initialize, then invoke the handle.
                    let mut dispatched = false;
                    if matches!(assign_op.as_str(), "" | "=" | ":=")
                        && !ct.ends_with('*')
                        && matches!(
                            registered_type,
                            BaseType::Struct { .. }
                                | BaseType::Blueprint { .. }
                                | BaseType::Enum { .. }
                                | BaseType::Block { .. }
                                | BaseType::Label { .. }
                        )
                        && let Ok(type_c_name) = types::c_type(&registered_type)
                        && let Some(h) =
                            self.find_handle_c_name(&type_c_name, "equal_assign")
                    {
                        self.note_called_speculative(&h);
                        self.emit_line(&format!("{} {} = {{0}};", ct, name));
                        self.emit_field_default_assigns(&ct, name)?;
                        let val = self.visit_expr(value)?;
                        self.emit_line(&format!("{}(&{}, {});", h, name, val));
                        dispatched = true;
                    }
                    if !dispatched {
                        dispatched = self.try_share_var_init(&ct, name, value)?;
                    }
                    if !dispatched {
                        let val =
                            self.visit_expr_with_expected_type(value, Some(&registered_type))?;
                        self.emit_line(&format!("{} {} = {};", ct, name, val));
                    }
                }
                Ok(())
            }
            Decl::ArrayDecl {
                type_node,
                name,
                length,
                value,
                ..
            } => {
                let values = match value {
                    Expr::ArrayLiteral(values) => Some(values),
                    _ => None,
                };
                let declared_length = match length {
                    Expr::LiteralInt(value) if *value > 0 => Some(*value as usize),
                    _ => None,
                };
                let array_length = declared_length.or_else(|| values.map(|items| items.len()));
                let Some(array_length) = array_length else {
                    // Dynamic-length array (`T x[] = new T[](n)` or `T x[];`):
                    // lowers to a pointer; allocations carry a length header so
                    // `.len` and `del` keep working.
                    let element_c_type = types::c_type(type_node)?;
                    let ptr_type = format!("{}*", element_c_type);
                    let array_type = BaseType::Array {
                        base_type: Box::new(type_node.clone()),
                        size: Box::new(None),
                    };
                    self.var_types.insert(name.clone(), array_type.clone());
                    match value {
                        Expr::New { .. } | Expr::ArrayAllocate { .. } => {
                            let val = self.visit_expr(value)?;
                            self.emit_line(&format!("{} {} = {};", ptr_type, name, val));
                        }
                        Expr::Default(_) | Expr::LiteralUndefined => {
                            self.emit_line(&format!("{} {} = NULL;", ptr_type, name));
                        }
                        _ => {
                            // Any other expression statically typed as a
                            // dynamic array (e.g. a function returning `T[]`).
                            if matches!(
                                self.expr_type(value),
                                Some(BaseType::Array { size, .. })
                                    if size.iter().next().is_none()
                            ) {
                                let val =
                                    self.visit_expr_with_expected_type(value, Some(&array_type))?;
                                self.emit_line(&format!("{} {} = {};", ptr_type, name, val));
                                return Ok(());
                            }
                            return Err(self.unsupported_with_context(
                                "C99 dynamic array declaration requires `new T[](...)`, an array-typed expression, or no initializer",
                            ));
                        }
                    }
                    return Ok(());
                };
                if values.is_some_and(|items| items.len() > array_length) {
                    return Err(format!(
                        "C99 array `{}` has {} initializer elements but length {}",
                        name,
                        values.map_or(0, |items| items.len()),
                        array_length
                    ));
                }
                // Record the statically-known length so `...name` spreads
                // can expand elements (mirrors C++ `array_lengths`).
                self.array_lengths.insert(name.clone(), array_length);
                // Every FastLang array lowers to a length-headered `T*`
                // (matching the C++ backend's `fastlang_array` semantics)
                // so `.len`, `del`, iteration, and `impl array<T>` methods
                // work uniformly regardless of the declared bound.
                self.runtime_helpers
                    .insert(crate::backend::c::runtime::C99RuntimeHelper::Array);
                let element_c_type = types::c_type(type_node)?;
                let ptr_type = format!("{}*", element_c_type);
                let array_type = BaseType::Array {
                    base_type: Box::new(type_node.clone()),
                    size: Box::new(None),
                };
                self.var_types.insert(name.clone(), array_type.clone());
                if values.is_some_and(|items| {
                    items.iter().any(|item| matches!(item, Expr::Spread { .. }))
                }) {
                    // Spread elements need the concat-tree lowering in
                    // `Expr::ArrayLiteral`; delegate the whole literal.
                    let val = self.visit_expr_with_expected_type(value, Some(&array_type))?;
                    self.emit_line(&format!("{} {} = {};", ptr_type, name, val));
                    return Ok(());
                }
                if let Some(values) = values {
                    let mut initializers = Vec::with_capacity(array_length);
                    for value in values {
                        initializers
                            .push(self.visit_expr_with_expected_type(value, Some(type_node))?);
                    }
                    while initializers.len() < array_length {
                        initializers.push("0".to_string());
                    }
                    let args = initializers
                        .iter()
                        .map(|init| format!("&(({}){{{}}})", element_c_type, init))
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.emit_line(&format!(
                        "{} {} = __fl_array_create((size_t){}, sizeof({}){});",
                        ptr_type,
                        name,
                        array_length,
                        element_c_type,
                        if args.is_empty() {
                            String::new()
                        } else {
                            format!(", {}", args)
                        }
                    ));
                } else {
                    self.emit_line(&format!(
                        "{} {} = __fl_array_alloc(sizeof({}), (size_t){});",
                        ptr_type, name, element_c_type, array_length
                    ));
                }
                Ok(())
            }
            Decl::DestructureDecl { assignments, .. } => {
                for (name, leaf_ty, value) in assignments {
                    let ct = leaf_ty
                        .as_ref()
                        .and_then(|ty| types::c_type(ty).ok())
                        .or_else(|| self.expr_type(value).and_then(|bt| types::c_type(&bt).ok()))
                        .unwrap_or_else(|| "int32_t".to_string());
                    if let Some(bt) = self.expr_type(value).or_else(|| leaf_ty.clone()) {
                        self.var_types.insert(name.clone(), bt);
                    }
                    if matches!(value, Expr::Default(_) | Expr::LiteralUndefined) {
                        let zero_init = !ct.ends_with('*')
                            && leaf_ty.as_ref().is_some_and(|ty| {
                                matches!(
                                    ty,
                                    BaseType::Struct { .. }
                                        | BaseType::Blueprint { .. }
                                        | BaseType::Block { .. }
                                        | BaseType::Label { .. }
                                        | BaseType::Enum { .. }
                                )
                            });
                        if zero_init {
                            self.emit_line(&format!("{} {} = {{0}};", ct, name));
                        } else {
                            self.emit_line(&format!("{} {};", ct, name));
                        }
                        continue;
                    }
                    // Pass the leaf type as the expected type so enum
                    // variant constructors (`Some(10)`, `None`) resolve.
                    let val = self.visit_expr_with_expected_type(value, leaf_ty.as_ref())?;
                    self.emit_line(&format!("{} {} = {};", ct, name, val));
                }
                Ok(())
            }
            Decl::ObjectDestructureDecl {
                type_name,
                fields,
                rhs,
                ..
            } => {
                // Positional destructuring (`PointBp {a, b, ..} = rhs` /
                // `{int32 x; ..} = rhs`): evaluate the RHS once into a temp,
                // then bind each pattern entry to the struct field at the
                // same position — mirroring C++ structured bindings.
                let rhs_ty = self.expr_type(rhs);
                let owner_ty = type_name
                    .as_ref()
                    .map(|n| BaseType::from_str(n))
                    .or(rhs_ty.clone())
                    .ok_or_else(|| {
                        self.unsupported_with_context(
                            "object destructure without a known struct type",
                        )
                    })?;
                let owner_c = types::c_type(&owner_ty)?;
                let owner_norm = types::normalize_wrapper_type(&owner_ty);
                let mut names: Vec<String> = Vec::new();
                if let Ok(ct) = types::c_type(&owner_norm) {
                    names.push(ct);
                }
                if let Some(bn) = owner_norm.blueprint_name() {
                    names.push(bn.rsplit("::").next().unwrap_or(bn).to_string());
                }
                let struct_fields: Vec<(String, BaseType)> = self
                    .structs
                    .iter()
                    .filter(|s| {
                        names
                            .iter()
                            .any(|n| n == &s.name || n == s.name.trim_end_matches('*'))
                    })
                    .find_map(|s| {
                        if s.fields.len() >= fields.len() {
                            Some(s.fields.clone())
                        } else {
                            None
                        }
                    })
                    .ok_or_else(|| {
                        self.unsupported_with_context("object destructure on a non-struct type")
                    })?;
                let rhs_code = self.visit_expr(rhs)?;
                self.label_counter += 1;
                let tmp = format!("__od_{}", self.label_counter);
                self.emit_line(&format!("{} {} = {};", owner_c, tmp, rhs_code));
                for (index, (pattern_ty, name)) in fields.iter().enumerate() {
                    if name == "_" {
                        continue;
                    }
                    let Some((field_name, field_ty)) = struct_fields.get(index) else {
                        return Err(format!(
                            "object destructure binds {} fields but the struct has {}",
                            fields.len(),
                            struct_fields.len()
                        ));
                    };
                    let ct = if matches!(pattern_ty, BaseType::Unknown | BaseType::Auto) {
                        types::c_type(field_ty)?
                    } else {
                        types::c_type(pattern_ty)?
                    };
                    self.emit_line(&format!("{} {} = {}.{};", ct, name, tmp, field_name));
                    self.var_types.insert(name.clone(), field_ty.clone());
                }
                Ok(())
            }
            Decl::BlockDecl {
                name,
                return_type,
                statements,
                ..
            } => self.register_block_fn(name, return_type.as_ref(), statements),
            // All other local declaration kinds are outside the C99 subset;
            // emit a clean error naming the unsupported feature.
            _ => Err(self.unsupported_with_context(&format!("local declaration {:?}", decl))),
        }
    }

    /// Lowers a struct compound assignment (`v += w`) to
    /// `v = Struct__handle(&v, w)`. Returns `None` for plain `=` or non-struct
    /// targets.
    fn try_struct_reassign(
        &mut self,
        target: &Expr,
        op: &str,
        value: &Expr,
    ) -> Result<Option<String>, String> {
        let handle = op_to_handle(op);
        if matches!(handle, HandleMethods::NotFound) {
            return Ok(None);
        }
        let handle_name = handle.as_str();
        let Some(struct_name) = self.struct_name_of(target) else {
            return Ok(None);
        };
        // Prefer the dedicated reassign handle (e.g. `add_reassign`), falling
        // back to the base handle (e.g. `add`) when only that is defined.
        let c_name = self
            .find_handle_c_name(&struct_name, handle_name)
            .or_else(|| {
                handle_name
                    .strip_suffix("_reassign")
                    .and_then(|base| self.find_handle_c_name(&struct_name, base))
            });
        let Some(c_name) = c_name else {
            return Ok(None);
        };
        self.note_called_speculative(&c_name);
        let t = self.visit_expr(target)?;
        let v = self.visit_expr(value)?;
        // Void-returning handles (`equal`, `arrow`, ...) mutate through
        // `this` — emit a plain call, not `t = handle(...)`.
        let returns_void = self
            .fns
            .iter()
            .find(|f| f.c_name == c_name)
            .is_some_and(|f| matches!(f.ret, BaseType::Void));
        if returns_void {
            Ok(Some(format!("{}(&{}, {})", c_name, t, v)))
        } else {
            Ok(Some(format!("{} = {}(&{}, {})", t, c_name, t, v)))
        }
    }

    /// Emits `__fast_exc_pop()` for each active try block (for control-flow exits).
    pub(crate) fn emit_try_pops(&mut self) {
        for _ in 0..self.try_depth {
            self.emit_line("__fast_exc_pop();");
        }
    }

    /// Emits a try/catch statement using setjmp/longjmp.
    ///
    /// Design:
    /// - `throw` stores value/type at current depth, then longjmps to that depth's jmp_buf.
    /// - The catch block pops the buffer BEFORE executing, so `throw` inside catch
    ///   propagates to the OUTER try (depth already decremented).
    /// - Locals modified in try body and read in catch are declared `volatile`.
    /// - Uncaught exceptions call `__fast_exc_uncaught` and exit(1).
    fn emit_try_catch(
        &mut self,
        try_block: &[Stmt],
        catches: &[CatchClause],
    ) -> Result<(), String> {
        self.label_counter += 1;
        let idx_var = format!("__exc_idx_{}", self.label_counter);
        self.emit_line(&format!("int {} = __fast_exc_push();", idx_var));
        self.emit_line(&format!(
            "if ({} >= 0 && setjmp(__fast_exc_bufs[{}]) == 0) {{",
            idx_var, idx_var
        ));
        self.indent_level_inc();
        // Track try depth and index for control-flow exits.
        self.try_depth += 1;
        self.try_indices.push(idx_var.clone());
        self.visit_scoped_stmts(try_block)?;
        self.try_indices.pop();
        self.try_depth -= 1;
        self.indent_level_dec();
        self.emit_line("__fast_exc_pop(); } else {");
        self.indent_level_inc();
        // Bind the thrown value to each catch parameter with type dispatch.
        // Pop the buffer BEFORE executing catch body so throw inside catch
        // propagates to outer try.
        for (i, c) in catches.iter().enumerate() {
            let is_last = i == catches.len() - 1;
            let cond = match &c.param_type {
                Some(pt) => {
                    let ct = types::c_type(pt)?;
                    format!(
                        "__fast_exc_types[{}] != NULL && strcmp(__fast_exc_types[{}], \"{}\") == 0",
                        idx_var, idx_var, ct
                    )
                }
                None => "1".to_string(),
            };
            if i == 0 {
                self.emit_line(&format!("if ({}) {{", cond));
            } else {
                self.emit_line(&format!("}} else if ({}) {{", cond));
            }
            self.indent_level_inc();
            // Declare and bind the catch parameter.
            if let Some(pt) = &c.param_type {
                let ct = types::c_type(pt)?;
                let is_ptr = types::is_string(pt)
                    || matches!(pt, BaseType::RawPointer(_) | BaseType::Address(_));
                let is_struct = matches!(pt, BaseType::Struct { .. } | BaseType::Blueprint { .. });
                let bind_val = if is_struct {
                    // Struct values were stored by pointer; dereference.
                    format!("(*({}*)__fast_exc_vals[{}])", ct, idx_var)
                } else if is_ptr {
                    format!("({})__fast_exc_vals[{}]", ct, idx_var)
                } else {
                    format!("({})(intptr_t)__fast_exc_vals[{}]", ct, idx_var)
                };
                self.emit_line(&format!("{} {} = {};", ct, c.param, bind_val));
                self.var_types.insert(c.param.clone(), pt.clone());
                self.emit_line(&format!("(void){};", c.param));
            } else {
                self.emit_line(&format!(
                    "void* {} = __fast_exc_vals[{}];",
                    c.param, idx_var
                ));
                self.emit_line(&format!("(void){};", c.param));
            }
            // Pop BEFORE catch body so throw inside catch uses outer depth.
            self.emit_line("__fast_exc_pop();");
            self.visit_scoped_stmts(&c.body)?;
            self.indent_level_dec();
            if is_last {
                self.emit_line("} else {");
                self.indent_level_inc();
                self.emit_line(&format!(
                    "__fast_exc_uncaught(__fast_exc_types[{}], __fast_exc_vals[{}]);",
                    idx_var, idx_var
                ));
                self.indent_level_dec();
                self.emit_line("}");
            }
        }
        self.indent_level_dec();
        self.emit_line("}");
        Ok(())
    }

    /// Returns a C type name string for an expression (for exception type tags).
    fn expr_type_name(&self, expr: &Expr) -> String {
        if let Some(bt) = self.expr_type(expr) {
            types::c_type(&bt).unwrap_or_else(|_| "int".to_string())
        } else {
            "int".to_string()
        }
    }

    /// Emits assignments for declared struct field defaults (`field = expr`)
    /// after a `{0}` declaration, mirroring C++ member-initializer
    /// semantics: zero-init alone leaves enum fields at tag 0 (often `Some`
    /// with a null payload) instead of their declared defaults. Struct-typed
    /// fields without their own default recurse so nested aggregates (e.g. a
    /// `HashSet`'s `list` member) get *their* defaults too.
    fn emit_field_default_assigns(
        &mut self,
        c_type_name: &str,
        var_name: &str,
    ) -> Result<(), String> {
        self.emit_nested_field_defaults(c_type_name, var_name.to_string(), 0, &[])
    }

    /// Like `emit_field_default_assigns`, but skips top-level fields whose
    /// names appear in `skip` (fields already initialized positionally by
    /// `new T(args)` aggregate construction).
    fn emit_field_default_assigns_skip(
        &mut self,
        c_type_name: &str,
        var_name: &str,
        skip: &[String],
    ) -> Result<(), String> {
        self.emit_nested_field_defaults(c_type_name, var_name.to_string(), 0, skip)
    }

    fn emit_nested_field_defaults(
        &mut self,
        c_type_name: &str,
        prefix: String,
        depth: usize,
        skip: &[String],
    ) -> Result<(), String> {
        if depth > 16 {
            return Ok(());
        }
        let mut defaulted: std::collections::HashSet<String> = std::collections::HashSet::new();
        if let Some(defaults) = self.field_defaults.get(c_type_name).cloned() {
            for (fname, fty, fexpr) in defaults {
                if depth == 0 && skip.iter().any(|s| s == &fname) {
                    continue;
                }
                let code = self.visit_expr_with_expected_type(&fexpr, Some(&fty))?;
                self.emit_line(&format!("{}.{} = {};", prefix, fname, code));
                defaulted.insert(fname);
            }
        }
        let Some(def) = self.structs.iter().find(|s| s.name == c_type_name).cloned() else {
            return Ok(());
        };
        for (fname, fty) in &def.fields {
            if defaulted.contains(fname) || (depth == 0 && skip.iter().any(|s| s == fname)) {
                continue;
            }
            let Ok(field_ct) = types::c_type(fty) else {
                continue;
            };
            if self.structs.iter().any(|s| s.name == field_ct) {
                self.emit_nested_field_defaults(
                    &field_ct,
                    format!("{}.{}", prefix, fname),
                    depth + 1,
                    &[],
                )?;
            }
        }
        Ok(())
    }

    /// Emits an EitherBlock body.
    fn visit_either_block(&mut self, block: &EitherBlock) -> Result<(), String> {
        match block {
            EitherBlock::Inline(stmts) => self.visit_scoped_stmts(stmts),
            EitherBlock::External(expr) => {
                let code = self.visit_expr(expr)?;
                self.emit_line(&format!("{};", code));
                Ok(())
            }
        }
    }

    /// Lowers `T x = v` for blueprints carrying a `share` directive into
    /// the constructor-equivalent helpers emitted by
    /// `drain_synthesized_fns` (pointer init allocates a fresh share cell;
    /// copy init runs the share hook). Returns `Ok(true)` when the
    /// declaration was emitted.
    pub(crate) fn try_share_var_init(
        &mut self,
        ct: &str,
        name: &str,
        value: &Expr,
    ) -> Result<bool, String> {
        if !self.share_blueprints.contains_key(ct) {
            return Ok(false);
        }
        // The C++ backend only synthesizes these constructors when the
        // blueprint has a `ptr` field; require the same shape here.
        let applicable = self
            .structs
            .iter()
            .find(|s| s.name == ct)
            .is_some_and(|def| def.fields.iter().any(|(n, _)| n == "ptr"));
        if !applicable {
            return Ok(false);
        }
        // `&v` lowers to a C `&` expression; `expr_type` reports the
        // pointee, so detect the address-of shape directly alongside the
        // pointer-typed cases (`T*`, `ref<T>` receivers).
        let is_addr_of = matches!(value, Expr::UnaryOp { operator, .. } if operator == "&");
        let is_ptr_typed = matches!(
            self.expr_type(value),
            Some(BaseType::Address(_)) | Some(BaseType::RawPointer(_))
        );
        if is_addr_of || is_ptr_typed {
            let helper =
                self.ensure_share_helper(ct, crate::backend::c::generator::ShareHelperKind::FromPtr)?;
            let val = self.visit_expr(value)?;
            self.emit_line(&format!("{} {} = {}({});", ct, name, helper, val));
            return Ok(true);
        }
        match self.expr_type(value) {
            Some(val_ty) if types::c_type(&val_ty).ok().as_deref() == Some(ct) => {
                let helper =
                    self.ensure_share_helper(ct, crate::backend::c::generator::ShareHelperKind::Copy)?;
                let val = self.visit_expr(value)?;
                self.emit_line(&format!("{} {} = {}({});", ct, name, helper, val));
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Registers the signature and queues the definition for a blueprint
    /// share helper; returns its C name.
    fn ensure_share_helper(
        &mut self,
        ct: &str,
        kind: crate::backend::c::generator::ShareHelperKind,
    ) -> Result<String, String> {
        use crate::backend::c::generator::{FnSig, ShareHelperKind};
        let helper = crate::backend::c::generator::share_helper_name(ct, kind);
        if self.emitted_synth_fns.contains(&helper) {
            return Ok(helper);
        }
        if !self.fns.iter().any(|f| f.c_name == helper) {
            let struct_bt = BaseType::Struct {
                name: ct.to_string(),
                fields: Box::default(),
                methods: Box::default(),
                generics: Vec::new(),
            };
            let params = match kind {
                ShareHelperKind::FromPtr => {
                    let ptr_ty = self
                        .structs
                        .iter()
                        .find(|s| s.name == ct)
                        .and_then(|def| {
                            def.fields
                                .iter()
                                .find(|(n, _)| n == "ptr")
                                .map(|(_, t)| t.clone())
                        })
                        .ok_or_else(|| format!("share blueprint `{}` has no `ptr` field", ct))?;
                    vec![("p".to_string(), ptr_ty)]
                }
                ShareHelperKind::Copy => vec![("other".to_string(), struct_bt.clone())],
            };
            self.needed_fns.insert(helper.clone());
            self.fns.push(FnSig {
                c_name: helper.clone(),
                base_name: helper.clone(),
                ns: String::new(),
                ret: struct_bt,
                params,
                variadic_index: None,
                default_values: Vec::new(),
                is_method: false,
                impl_target: None,
                is_inline: false,
                module: self.current_module.clone(),
                is_public: true,
            });
        }
        if !self
            .pending_share_helpers
            .iter()
            .any(|(c, k)| c == ct && *k == kind)
        {
            self.pending_share_helpers.push((ct.to_string(), kind));
        }
        Ok(helper)
    }

    /// Renders a statement as a single-line string (for for-init/for-inc).
    fn stmt_to_string(&mut self, stmt: &Stmt) -> Result<String, String> {
        let saved = std::mem::take(&mut self.output);
        let saved_indent = self.indent;
        let saved_for_header = self.in_for_header;
        self.in_for_header = true;
        self.indent = 0;
        self.visit_stmt(stmt)?;
        self.in_for_header = saved_for_header;
        let mut s = std::mem::replace(&mut self.output, saved);
        // Strip trailing newline, then the statement's terminating semicolon
        // (for-init / for-inc must not carry one).
        while s.ends_with('\n') {
            s.pop();
        }
        self.indent = saved_indent;
        let mut t = s.trim().to_string();
        if t.ends_with(';') {
            t.pop();
        }
        Ok(t.trim_end().to_string())
    }
}
