//! Statement emission for the C99 backend.

use crate::backend::c::generator::C99Generator;
use crate::backend::c::types;
use crate::frontend::parser::ast::*;
use crate::middle_end::semantic::handle_resolver::op_to_handle;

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
            Stmt::Declaration(decl) => self.visit_local_decl(decl),
            Stmt::Block(stmts) => {
                self.emit_line("{");
                self.indent_level_inc();
                for s in stmts {
                    self.visit_stmt(s)?;
                }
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
                        let code = self.visit_expr(e)?;
                        // `return this` in a method whose return type is a
                        // struct value (not pointer) needs dereferencing:
                        // `this` is `Type*` but the function returns `Type`.
                        let needs_deref = matches!(e, Expr::This)
                            && self.current_return_type.as_ref().is_some_and(|rt| {
                                matches!(
                                    rt,
                                    BaseType::Struct { .. }
                                        | BaseType::Class { .. }
                                        | BaseType::Blueprint { .. }
                                )
                            });
                        if needs_deref {
                            self.emit_line(&format!("return *{};", code));
                        } else {
                            self.emit_line(&format!("return {};", code));
                        }
                    }
                    None => self.emit_line("return;"),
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
                for s in then_block {
                    self.visit_stmt(s)?;
                }
                self.indent_level_dec();
                if let Some(eb) = else_block {
                    self.emit_line("} else {");
                    self.indent_level_inc();
                    for s in eb {
                        self.visit_stmt(s)?;
                    }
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
                // Pop try buffers before continuing (control-flow exit).
                self.emit_try_pops();
                self.emit_line("continue;");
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
                let t = self.visit_expr(target)?;
                let v = self.visit_expr(value)?;
                let cop = match op.as_str() {
                    "=" | "" => "=",
                    "->" => "=",
                    other => other,
                };
                self.emit_line(&format!("{} {} {};", t, cop, v));
                Ok(())
            }
            Stmt::UsingStmt(_) => Ok(()),
            Stmt::ThrowStmt(expr) => {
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
                    .map(|bt| {
                        matches!(
                            bt,
                            BaseType::Struct { .. }
                                | BaseType::Class { .. }
                                | BaseType::Blueprint { .. }
                        )
                    })
                    .unwrap_or(false);
                let store_val = if is_struct {
                    // Struct values are stored by pointer to avoid copying.
                    format!("(void*)(&({}))", val)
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
            Stmt::TryCatchStmt { try_block, catches } => self.emit_try_catch(try_block, catches),
            // All other statement kinds are outside the C99 subset; emit a
            // clean error naming the unsupported feature.
            _ => Err(self.unsupported_with_context(&format!("statement {:?}", stmt))),
        }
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
                let ct = if matches!(type_node, BaseType::Unknown) {
                    self.expr_type(value)
                        .and_then(|bt| types::c_type(&bt).ok())
                        .unwrap_or_else(|| "int32_t".to_string())
                } else {
                    types::c_type(type_node)?
                };
                let registered_type = if matches!(type_node, BaseType::Unknown) {
                    self.expr_type(value).unwrap_or_else(|| type_node.clone())
                } else {
                    type_node.clone()
                };
                self.var_types.insert(name.clone(), registered_type);
                let is_uninit = matches!(value, Expr::Default(_))
                    || matches!(value, Expr::LiteralUndefined)
                    || assign_op.is_empty();
                if is_uninit {
                    self.emit_line(&format!("{} {};", ct, name));
                } else {
                    let mut val = self.visit_expr(value)?;
                    // Type-directed single-value unpacking: `int x = divide(..)`
                    // where divide returns a tuple extracts the first element.
                    if !matches!(type_node, BaseType::Tuple(_))
                        && assign_op != ":="
                        && let Expr::Call { callee, args, .. } = value
                        && let Expr::Identifier(callee_name) = &**callee
                        && let Some(sig) = self.resolve_fn_sig(callee_name, args.len())
                        && let BaseType::Tuple(fields) = &sig.ret
                        && let Some((first_label, _)) = fields.first()
                    {
                        let first = first_label.clone().unwrap_or_else(|| "_0".to_string());
                        val = format!("({}).{}", val, first);
                    }
                    self.emit_line(&format!("{} {} = {};", ct, name, val));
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
                    let val = self.visit_expr(value)?;
                    self.emit_line(&format!("{} {} = {};", ct, name, val));
                }
                Ok(())
            }
            // All other local declaration kinds are outside the C99 subset;
            // emit a clean error naming the unsupported feature.
            Decl::MachineDecl { .. } => Err(self.unsupported_with_context("machine")),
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
        let t = self.visit_expr(target)?;
        let v = self.visit_expr(value)?;
        Ok(Some(format!("{} = {}(&{}, {})", t, c_name, t, v)))
    }

    /// Emits `__fast_exc_pop()` for each active try block (for control-flow exits).
    fn emit_try_pops(&mut self) {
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
        for s in try_block {
            self.visit_stmt(s)?;
        }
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
                let is_struct = matches!(
                    pt,
                    BaseType::Struct { .. } | BaseType::Class { .. } | BaseType::Blueprint { .. }
                );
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
            } else {
                self.emit_line(&format!(
                    "void* {} = __fast_exc_vals[{}];",
                    c.param, idx_var
                ));
            }
            // Pop BEFORE catch body so throw inside catch uses outer depth.
            self.emit_line("__fast_exc_pop();");
            for s in &c.body {
                self.visit_stmt(s)?;
            }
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

    /// Emits an EitherBlock body.
    fn visit_either_block(&mut self, block: &EitherBlock) -> Result<(), String> {
        match block {
            EitherBlock::Inline(stmts) => {
                for s in stmts {
                    self.visit_stmt(s)?;
                }
                Ok(())
            }
            EitherBlock::External(expr) => {
                let code = self.visit_expr(expr)?;
                self.emit_line(&format!("{};", code));
                Ok(())
            }
        }
    }

    /// Renders a statement as a single-line string (for for-init/for-inc).
    fn stmt_to_string(&mut self, stmt: &Stmt) -> Result<String, String> {
        let saved = std::mem::take(&mut self.output);
        let saved_indent = self.indent;
        self.indent = 0;
        self.visit_stmt(stmt)?;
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
