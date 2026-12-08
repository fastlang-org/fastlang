//! Statement emission for the C99 backend.

use crate::backend::c::generator::C99Generator;
use crate::backend::c::types;
use crate::frontend::parser::ast::*;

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
                match expr {
                    Some(e) => {
                        let code = self.visit_expr(e)?;
                        self.emit_line(&format!("return {};", code));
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
                self.emit_line(&format!("for ({}; {}; {}) {{", init_code, cond_code, inc_code));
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
                        self.emit_line(&format!("for (int32_t {} = 0; {} < ({}); {}++) {{", lbl, lbl, n, lbl));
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
                self.emit_line("break;");
                Ok(())
            }
            Stmt::ContinueStmt => {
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
            Stmt::ForInStmt { .. } | Stmt::ForIn { .. } => Err(unsupported("for-in loop")),
            Stmt::ThrowStmt(_) => Err(unsupported("throw")),
            Stmt::TryCatchStmt { .. } => Err(unsupported("try/catch")),
            Stmt::YieldStmt(_) => Err(unsupported("yield")),
            Stmt::GotoStmt(_) => Err(unsupported("goto")),
            Stmt::LeaveStmt => Err(unsupported("leave")),
            Stmt::SwitchStmt { .. } => Err(unsupported("switch")),
            Stmt::CaseStmt { .. } => Err(unsupported("case")),
            Stmt::CompileValidation { .. } => Err(unsupported("@compile validation")),
            Stmt::AddPropertyStmt { .. } => Err(unsupported("add property")),
            Stmt::DelStmt { .. } => Err(unsupported("del")),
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
                let ct = types::c_type(type_node)?;
                self.var_types.insert(name.clone(), type_node.clone());
                let is_uninit = matches!(value, Expr::Default(_))
                    || matches!(value, Expr::LiteralUndefined)
                    || assign_op.is_empty();
                if is_uninit {
                    self.emit_line(&format!("{} {};", ct, name));
                } else {
                    let val = self.visit_expr(value)?;
                    self.emit_line(&format!("{} {} = {};", ct, name, val));
                }
                Ok(())
            }
            Decl::ArrayDecl { .. } => Err(unsupported("array declaration")),
            Decl::DestructureDecl { .. } => Err(unsupported("destructuring")),
            Decl::ObjectDestructureDecl { .. } => Err(unsupported("object destructuring")),
            Decl::ObjectDecl { .. } => Err(unsupported("object declaration")),
            Decl::BlockDecl { .. } => Err(unsupported("block declaration")),
            Decl::DefineDecl { .. } => Err(unsupported("define")),
            Decl::FnDecl { .. } => Err(unsupported("nested function")),
            Decl::ClassDecl { .. } => Err(unsupported("class")),
            Decl::BlueprintDecl { .. } => Err(unsupported("blueprint")),
            Decl::MachineDecl { .. } => Err(unsupported("machine")),
            Decl::MacroDecl { .. } => Err(unsupported("macro")),
            Decl::CompileDecl { .. } => Err(unsupported("@compile")),
            Decl::EnumDecl { .. } => Err(unsupported("enum")),
            Decl::StructDecl { .. } => Err(unsupported("nested struct")),
            Decl::ImplDecl { .. } => Err(unsupported("nested impl")),
            Decl::NamespaceDecl { .. } => Err(unsupported("nested namespace")),
            Decl::Import { .. } => Ok(()),
            Decl::ExternBlockDecl { .. } | Decl::ExternFnDecl { .. } => Ok(()),
            Decl::LabelDecl { .. } => Err(unsupported("label")),
            Decl::FnAliasDecl { .. } => Err(unsupported("fn alias")),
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

fn unsupported(feature: &str) -> String {
    format!("not supported by C99 backend yet: {}", feature)
}
