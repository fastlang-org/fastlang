//! Post-expansion sweep and backend-readiness verification.
//!
//! After `evaluate_attributes` and `evaluate_ast` have run, the AST must not
//! carry compile-time-only declarations into a backend. [`sweep_compile_time_nodes`]
//! removes them (and clears raw attributes, which no backend reads — verified
//! by grep over `src/backend/`), and [`assert_backend_ready`] rejects anything
//! compile-time that still survives with an internal error.

use crate::frontend::parser::ast::*;
use crate::loader::Program;

/// Remove compile-time-only declarations and clear raw attributes everywhere.
///
/// Removed: `Decl::MacroDecl`, `Decl::CompileDecl`, and attribute-alias
/// `Decl::DefineDecl` (ordinary `define` declarations stay). Raw `attributes`
/// are cleared on Struct/Impl/Fn/Enum/Define declarations; every built-in
/// attribute has already been lowered into normalized AST flags by
/// `evaluate_attributes`, and no backend reads the raw list.
pub fn sweep_compile_time_nodes(ast: &mut Vec<Stmt>) {
    ast.retain(|stmt| !is_swept_stmt(stmt));
    for stmt in ast.iter_mut() {
        sweep_stmt(stmt);
    }
}

fn is_swept_decl(decl: &Decl) -> bool {
    matches!(decl, Decl::MacroDecl { .. } | Decl::CompileDecl { .. })
        || matches!(decl, Decl::DefineDecl { attribute_alias, .. } if !attribute_alias.is_empty())
}

fn is_swept_stmt(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Declaration(decl) if is_swept_decl(decl))
}

fn sweep_decl_list(decls: &mut Vec<Decl>) {
    decls.retain(|decl| !is_swept_decl(decl));
    for decl in decls.iter_mut() {
        sweep_decl(decl);
    }
}

fn sweep_either_block(block: &mut EitherBlock) {
    match block {
        EitherBlock::Inline(stmts) => sweep_compile_time_nodes(stmts),
        EitherBlock::External(expr) => sweep_expr(expr),
    }
}

fn sweep_stmt(stmt: &mut Stmt) {
    match stmt {
        Stmt::Splice(stmts) | Stmt::Block(stmts) | Stmt::ThisBlock(stmts) => {
            sweep_compile_time_nodes(stmts)
        }
        Stmt::Declaration(decl) => sweep_decl(decl),
        Stmt::CompileValidation { body, args } => {
            sweep_compile_time_nodes(body);
            for arg in args.iter_mut() {
                sweep_expr(arg);
            }
        }
        Stmt::CaseStmt { option, set, body } => {
            sweep_expr(option);
            sweep_expr(set);
            sweep_compile_time_nodes(body);
        }
        Stmt::SwitchStmt {
            condition, cases, ..
        } => {
            sweep_expr(condition);
            sweep_compile_time_nodes(cases);
        }
        Stmt::ReturnStmt(expr) | Stmt::YieldStmt(expr) => {
            if let Some(expr) = expr {
                sweep_expr(expr);
            }
        }
        Stmt::ForIn {
            item_decl,
            iterable,
            body,
        } => {
            sweep_stmt(item_decl);
            sweep_expr(iterable);
            sweep_compile_time_nodes(body);
        }
        Stmt::CallStmt(expr) | Stmt::ExpressionStmt(expr) | Stmt::ThrowStmt(expr) => {
            sweep_expr(expr)
        }
        Stmt::TryCatchStmt { try_block, catches } => {
            sweep_compile_time_nodes(try_block);
            for catch in catches.iter_mut() {
                sweep_compile_time_nodes(&mut catch.body);
            }
        }
        Stmt::ReassignStmt { target, value, .. } => {
            sweep_expr(target);
            sweep_expr(value);
        }
        Stmt::AddPropertyStmt { value, .. } => sweep_expr(value),
        Stmt::GotoStmt(expr) => sweep_expr(expr),
        Stmt::IfStmt {
            condition,
            then_block,
            else_block,
        } => {
            sweep_expr(condition);
            sweep_compile_time_nodes(then_block);
            if let Some(else_block) = else_block {
                sweep_compile_time_nodes(else_block);
            }
        }
        Stmt::LoopStmt { count, body } => {
            if let Some(count) = count {
                sweep_expr(count);
            }
            sweep_either_block(body);
        }
        Stmt::WhileStmt { condition, body } => {
            sweep_expr(condition);
            sweep_either_block(body);
        }
        Stmt::DoWhileStmt { body, condition } => {
            sweep_either_block(body);
            sweep_expr(condition);
        }
        Stmt::ForStmt {
            init,
            condition,
            increment,
            body,
        } => {
            if let Some(init) = init {
                sweep_stmt(init);
            }
            if let Some(condition) = condition {
                sweep_expr(condition);
            }
            if let Some(increment) = increment {
                sweep_stmt(increment);
            }
            sweep_either_block(body);
        }
        Stmt::ForInStmt {
            item,
            iterable,
            body,
        } => {
            sweep_stmt(item);
            sweep_expr(iterable);
            sweep_either_block(body);
        }
        Stmt::DelStmt { target, .. } => sweep_expr(target),
        Stmt::BreakStmt | Stmt::ContinueStmt | Stmt::LeaveStmt | Stmt::UsingStmt(_) => {}
    }
}

fn sweep_decl(decl: &mut Decl) {
    match decl {
        Decl::VarDecl { value, .. } => sweep_expr(value),
        Decl::DestructureDecl { assignments, .. } => {
            for (_, _, expr) in assignments.iter_mut() {
                sweep_expr(expr);
            }
        }
        Decl::ObjectDestructureDecl { rhs, .. } => sweep_expr(rhs),
        Decl::ArrayDecl { length, value, .. } => {
            sweep_expr(length);
            sweep_expr(value);
        }
        Decl::BlockDecl { statements, .. } => sweep_compile_time_nodes(statements),
        Decl::ClassDecl {
            public_block,
            private_block,
            static_block,
            handle_block,
            constructor,
            ..
        } => {
            sweep_decl_list(public_block);
            sweep_decl_list(private_block);
            sweep_decl_list(static_block);
            sweep_decl_list(handle_block);
            if let Some(constructors) = constructor {
                for ctor in constructors.iter_mut() {
                    sweep_compile_time_nodes(&mut ctor.body);
                }
            }
        }
        Decl::BlueprintDecl { definition, .. } => {
            if let BlueprintDef::Explicit(fields) = definition {
                for field in fields.iter_mut() {
                    if let Some(default) = &mut field.default_value {
                        sweep_expr(default);
                    }
                }
            }
        }
        Decl::ImplDecl {
            attributes,
            methods,
            handle_block,
            static_block,
            ..
        } => {
            attributes.clear();
            sweep_decl_list(methods);
            sweep_decl_list(handle_block);
            sweep_decl_list(static_block);
        }
        Decl::StructDecl {
            attributes,
            public_block,
            private_block,
            handle_block,
            static_block,
            constructor,
            ..
        } => {
            attributes.clear();
            sweep_decl_list(public_block);
            sweep_decl_list(private_block);
            sweep_decl_list(handle_block);
            sweep_decl_list(static_block);
            if let Some(constructors) = constructor {
                for ctor in constructors.iter_mut() {
                    sweep_compile_time_nodes(&mut ctor.body);
                }
            }
        }
        Decl::EnumDecl {
            attributes,
            handle_block,
            ..
        } => {
            attributes.clear();
            sweep_decl_list(handle_block);
        }
        Decl::FnDecl {
            attributes, body, ..
        } => {
            attributes.clear();
            sweep_compile_time_nodes(body);
        }
        Decl::ExternBlockDecl { decls, .. } => sweep_decl_list(decls),
        Decl::LabelDecl { max_runs, body, .. } => {
            if let Some(max_runs) = max_runs {
                sweep_expr(max_runs);
            }
            sweep_compile_time_nodes(body);
        }
        Decl::MachineDecl {
            labels,
            handle_block,
            ..
        } => {
            sweep_decl_list(labels);
            sweep_decl_list(handle_block);
        }
        Decl::DefineDecl { attributes, .. } => attributes.clear(),
        Decl::NamespaceDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
            sweep_decl_list(decls)
        }
        Decl::ObjectDecl { .. }
        | Decl::FnAliasDecl { .. }
        | Decl::ExternFnDecl { .. }
        | Decl::Import { .. }
        | Decl::MacroDecl { .. } => {}
    }
}

fn sweep_expr(expr: &mut Expr) {
    match expr {
        Expr::ArrayLiteral(elems) => {
            for elem in elems.iter_mut() {
                sweep_expr(elem);
            }
        }
        Expr::Spread(inner) | Expr::QuestionMark(inner) => sweep_expr(inner),
        Expr::ObjectLiteral(stmts) => sweep_compile_time_nodes(stmts),
        Expr::Instantiate { target, args } => {
            sweep_expr(target);
            for arg in args.iter_mut() {
                sweep_expr(arg);
            }
        }
        Expr::ArrayAllocate { size, length, .. } => {
            sweep_expr(size);
            if let Some(length) = length {
                sweep_expr(length);
            }
        }
        Expr::New { target, .. } => sweep_expr(target),
        Expr::UnaryOp { operand, .. } => sweep_expr(operand),
        Expr::Cast { expr, .. } => sweep_expr(expr),
        Expr::IndexAccess { object, indices } => {
            sweep_expr(object);
            for index in indices.iter_mut() {
                sweep_expr(index);
            }
        }
        Expr::Call { callee, args, .. } | Expr::MacroCall { callee, args } => {
            sweep_expr(callee);
            for arg in args.iter_mut() {
                sweep_expr(arg);
            }
        }
        Expr::PropertyAccess { object, .. } => sweep_expr(object),
        Expr::HandleCall { object, args, .. } => {
            sweep_expr(object);
            for arg in args.iter_mut() {
                sweep_expr(arg);
            }
        }
        Expr::NamespaceAccess { property, .. } => sweep_expr(property),
        Expr::BinaryOp { left, right, .. } => {
            sweep_expr(left);
            sweep_expr(right);
        }
        Expr::PrefixUpdate { right, .. } => sweep_expr(right),
        Expr::PostfixUpdate { left, .. } => sweep_expr(left),
        Expr::Lambda { body, .. } => sweep_compile_time_nodes(body),
        Expr::IfExpr {
            condition,
            then_branch,
            else_branch,
        } => {
            sweep_expr(condition);
            sweep_expr(then_branch);
            sweep_expr(else_branch);
        }
        Expr::BlockExpr {
            statements,
            final_expr,
        } => {
            sweep_compile_time_nodes(statements);
            if let Some(final_expr) = final_expr {
                sweep_expr(final_expr);
            }
        }
        Expr::InPlaceBlock { body } => sweep_compile_time_nodes(body),
        Expr::ForeignBlock { chunks, .. } => {
            for chunk in chunks.iter_mut() {
                match chunk {
                    ForeignChunk::Interpolation(expr) => sweep_expr(expr),
                    ForeignChunk::Statements(stmts) => sweep_compile_time_nodes(stmts),
                    ForeignChunk::Static(_) => {}
                }
            }
        }
        Expr::LiteralInt(_)
        | Expr::LiteralUInt(_)
        | Expr::LiteralFloat(_)
        | Expr::LiteralString(_)
        | Expr::LiteralUString(_)
        | Expr::LiteralBool(_)
        | Expr::LiteralChar(_)
        | Expr::LiteralUChar(_)
        | Expr::LiteralVoid
        | Expr::LiteralUndefined
        | Expr::Identifier(_)
        | Expr::Super
        | Expr::This
        | Expr::Global
        | Expr::Default(_) => {}
    }
}

/// Verify that no compile-time-only nodes remain before backend codegen.
///
/// Rejects, with the real span where the node carries one: `Decl::MacroDecl`,
/// `Decl::CompileDecl`, attribute-alias `DefineDecl`, leftover raw attributes,
/// unresolved `Stmt::CompileValidation`, `Expr::MacroCall`, and unresolved
/// `@compile` intrinsics.
///
/// `Stmt::CompileValidation` inside a function body is *not* rejected:
/// `evaluate_ast` deliberately keeps it because it depends on the function's
/// parameters and is evaluated by the interpreter on each call (with or
/// without arguments); backends drop the node. Its body is therefore not
/// walked here. A `CompileValidation` outside a function body should have
/// been evaluated and stripped by `evaluate_ast`; surviving instances are
/// unresolved. `@compile` intrinsics inside generic functions/impls are
/// likewise per-instantiation survivors and are allowed there.
pub fn assert_backend_ready(program: &Program) -> Result<(), String> {
    for module in &program.modules {
        check_stmts(&module.ast, false, false)
            .map_err(|e| format!("{} [in module {}]", e, module.name))?;
    }
    check_stmts(&program.main_ast, false, false).map_err(|e| format!("{} [in main file]", e))
}

fn internal_error(kind: &str, detail: &str) -> String {
    format!(
        "Internal Error: {} reached backend codegen ({})",
        kind, detail
    )
}

fn check_stmts(stmts: &[Stmt], in_function_body: bool, generic: bool) -> Result<(), String> {
    for stmt in stmts {
        check_stmt(stmt, in_function_body, generic)?;
    }
    Ok(())
}

fn check_either_block(
    block: &EitherBlock,
    in_function_body: bool,
    generic: bool,
) -> Result<(), String> {
    match block {
        EitherBlock::Inline(stmts) => check_stmts(stmts, in_function_body, generic),
        EitherBlock::External(expr) => check_expr(expr, generic),
    }
}

fn check_stmt(stmt: &Stmt, in_function_body: bool, generic: bool) -> Result<(), String> {
    match stmt {
        Stmt::Splice(stmts) | Stmt::Block(stmts) | Stmt::ThisBlock(stmts) => {
            check_stmts(stmts, in_function_body, generic)
        }
        Stmt::Declaration(decl) => check_decl(decl, generic),
        Stmt::CompileValidation { body, args } => {
            if !in_function_body {
                return Err(internal_error(
                    "Stmt::CompileValidation",
                    "compile validation outside a function body was not evaluated and stripped",
                ));
            }
            // By-design survivor: evaluated per call by the interpreter
            // (with or without arguments), dropped by backends. Body/args
            // are not backend code.
            let _ = (body, args);
            Ok(())
        }
        Stmt::CaseStmt { option, set, body } => {
            check_expr(option, generic)?;
            check_expr(set, generic)?;
            check_stmts(body, in_function_body, generic)
        }
        Stmt::SwitchStmt {
            condition, cases, ..
        } => {
            check_expr(condition, generic)?;
            check_stmts(cases, in_function_body, generic)
        }
        Stmt::ReturnStmt(expr) | Stmt::YieldStmt(expr) => match expr {
            Some(expr) => check_expr(expr, generic),
            None => Ok(()),
        },
        Stmt::ForIn {
            item_decl,
            iterable,
            body,
        } => {
            check_stmt(item_decl, in_function_body, generic)?;
            check_expr(iterable, generic)?;
            check_stmts(body, in_function_body, generic)
        }
        Stmt::CallStmt(expr) | Stmt::ExpressionStmt(expr) | Stmt::ThrowStmt(expr) => {
            check_expr(expr, generic)
        }
        Stmt::TryCatchStmt { try_block, catches } => {
            check_stmts(try_block, in_function_body, generic)?;
            for catch in catches {
                check_stmts(&catch.body, in_function_body, generic)?;
            }
            Ok(())
        }
        Stmt::ReassignStmt { target, value, .. } => {
            check_expr(target, generic)?;
            check_expr(value, generic)
        }
        Stmt::AddPropertyStmt { value, .. } => check_expr(value, generic),
        Stmt::GotoStmt(expr) => check_expr(expr, generic),
        Stmt::IfStmt {
            condition,
            then_block,
            else_block,
        } => {
            check_expr(condition, generic)?;
            check_stmts(then_block, in_function_body, generic)?;
            match else_block {
                Some(else_block) => check_stmts(else_block, in_function_body, generic),
                None => Ok(()),
            }
        }
        Stmt::LoopStmt { count, body } => {
            if let Some(count) = count {
                check_expr(count, generic)?;
            }
            check_either_block(body, in_function_body, generic)
        }
        Stmt::WhileStmt { condition, body } => {
            check_expr(condition, generic)?;
            check_either_block(body, in_function_body, generic)
        }
        Stmt::DoWhileStmt { body, condition } => {
            check_either_block(body, in_function_body, generic)?;
            check_expr(condition, generic)
        }
        Stmt::ForStmt {
            init,
            condition,
            increment,
            body,
        } => {
            if let Some(init) = init {
                check_stmt(init, in_function_body, generic)?;
            }
            if let Some(condition) = condition {
                check_expr(condition, generic)?;
            }
            if let Some(increment) = increment {
                check_stmt(increment, in_function_body, generic)?;
            }
            check_either_block(body, in_function_body, generic)
        }
        Stmt::ForInStmt {
            item,
            iterable,
            body,
        } => {
            check_stmt(item, in_function_body, generic)?;
            check_expr(iterable, generic)?;
            check_either_block(body, in_function_body, generic)
        }
        Stmt::DelStmt { target, .. } => check_expr(target, generic),
        Stmt::BreakStmt | Stmt::ContinueStmt | Stmt::LeaveStmt | Stmt::UsingStmt(_) => Ok(()),
    }
}

fn check_decl_list(decls: &[Decl], generic: bool) -> Result<(), String> {
    for decl in decls {
        check_decl(decl, generic)?;
    }
    Ok(())
}

fn check_attributes(attributes: &[Attribute], owner: &str) -> Result<(), String> {
    if let Some(attr) = attributes.first() {
        return Err(format!(
            "Internal Error: leftover attribute '#[{}]' on {} reached backend codegen (span {}..{})",
            attr.name, owner, attr.span.lo, attr.span.hi
        ));
    }
    Ok(())
}

fn check_decl(decl: &Decl, generic: bool) -> Result<(), String> {
    match decl {
        Decl::MacroDecl { name, .. } => Err(internal_error(
            "Decl::MacroDecl",
            &format!("macro '{}' was not removed by expansion/sweep", name),
        )),
        Decl::CompileDecl { name, .. } => Err(internal_error(
            "Decl::CompileDecl",
            &format!(
                "compile block '{}' was not removed by expansion/sweep",
                name
            ),
        )),
        Decl::DefineDecl {
            name,
            attributes,
            attribute_alias,
            value,
            ..
        } => {
            if !attribute_alias.is_empty() {
                return Err(internal_error(
                    "Decl::DefineDecl (attribute alias)",
                    &format!("attribute alias '{}' was not removed by sweep", name),
                ));
            }
            check_attributes(attributes, "define")?;
            match value {
                Some(value) => check_expr(value, generic),
                None => Ok(()),
            }
        }
        Decl::VarDecl { value, .. } => check_expr(value, generic),
        Decl::DestructureDecl { assignments, .. } => {
            for (_, _, expr) in assignments {
                check_expr(expr, generic)?;
            }
            Ok(())
        }
        Decl::ObjectDestructureDecl { rhs, .. } => check_expr(rhs, generic),
        Decl::ArrayDecl { length, value, .. } => {
            check_expr(length, generic)?;
            check_expr(value, generic)
        }
        Decl::BlockDecl { statements, .. } => check_stmts(statements, true, generic),
        Decl::ClassDecl {
            public_block,
            private_block,
            static_block,
            handle_block,
            constructor,
            ..
        } => {
            check_decl_list(public_block, generic)?;
            check_decl_list(private_block, generic)?;
            check_decl_list(static_block, generic)?;
            check_decl_list(handle_block, generic)?;
            if let Some(constructors) = constructor {
                for ctor in constructors {
                    check_stmts(&ctor.body, true, generic)?;
                }
            }
            Ok(())
        }
        Decl::BlueprintDecl { definition, .. } => {
            if let BlueprintDef::Explicit(fields) = definition {
                for field in fields {
                    if let Some(default) = &field.default_value {
                        check_expr(default, generic)?;
                    }
                }
            }
            Ok(())
        }
        Decl::ImplDecl {
            attributes,
            target_generics,
            methods,
            handle_block,
            static_block,
            ..
        } => {
            check_attributes(attributes, "impl")?;
            let member_generic = generic || !target_generics.is_empty();
            check_decl_list(methods, member_generic)?;
            check_decl_list(handle_block, member_generic)?;
            check_decl_list(static_block, member_generic)
        }
        Decl::StructDecl {
            attributes,
            public_block,
            private_block,
            handle_block,
            static_block,
            constructor,
            ..
        } => {
            check_attributes(attributes, "struct")?;
            check_decl_list(public_block, generic)?;
            check_decl_list(private_block, generic)?;
            check_decl_list(handle_block, generic)?;
            check_decl_list(static_block, generic)?;
            if let Some(constructors) = constructor {
                for ctor in constructors {
                    check_stmts(&ctor.body, true, generic)?;
                }
            }
            Ok(())
        }
        Decl::EnumDecl {
            attributes,
            handle_block,
            ..
        } => {
            check_attributes(attributes, "enum")?;
            check_decl_list(handle_block, generic)
        }
        Decl::FnDecl {
            name,
            generics,
            params,
            attributes,
            body,
            ..
        } => {
            check_attributes(attributes, &format!("fn '{}'", name))?;
            // Access-handle definitions are skipped by backends and expanded
            // at use sites by the interpreter, so @compile intrinsics inside
            // them are by-design survivors (mirrors the backend skip rule).
            let access_handle = matches!(
                name.as_str(),
                "property_access" | "handle_access" | "namespace_access" | "arrow" | "fat_arrow"
            ) && params.len() == 1
                && matches!(
                    params[0].type_node.as_str().as_str(),
                    "MemberType" | "blueprint::MemberType" | "unknown"
                );
            check_stmts(body, true, generic || !generics.is_empty() || access_handle)
        }
        Decl::ExternBlockDecl { decls, .. } => check_decl_list(decls, generic),
        Decl::LabelDecl { max_runs, body, .. } => {
            if let Some(max_runs) = max_runs {
                check_expr(max_runs, generic)?;
            }
            check_stmts(body, false, generic)
        }
        Decl::MachineDecl {
            labels,
            handle_block,
            ..
        } => {
            check_decl_list(labels, generic)?;
            check_decl_list(handle_block, generic)
        }
        Decl::NamespaceDecl { decls, .. } => check_decl_list(decls, generic),
        Decl::ObjectDecl { .. }
        | Decl::FnAliasDecl { .. }
        | Decl::ExternFnDecl { .. }
        | Decl::Import { .. } => Ok(()),
    }
}

fn check_expr(expr: &Expr, generic: bool) -> Result<(), String> {
    match expr {
        Expr::MacroCall { callee, .. } => {
            let callee_name = match &**callee {
                Expr::Identifier(id) => id.clone(),
                Expr::NamespaceAccess {
                    namespace,
                    property,
                } => match &**property {
                    Expr::Identifier(p) => format!("{}::{}", namespace, p),
                    _ => namespace.clone(),
                },
                _ => "<expr>".to_string(),
            };
            Err(internal_error(
                "Expr::MacroCall",
                &format!("macro call '{}' was not expanded", callee_name),
            ))
        }
        Expr::Identifier(name) if name.starts_with("@compile::") && !generic => {
            Err(internal_error(
                "unresolved @compile intrinsic",
                &format!("'{}' was not folded at compile time", name),
            ))
        }
        Expr::NamespaceAccess {
            namespace,
            property,
        } => {
            if namespace == "@compile"
                && !generic
                && let Expr::Identifier(prop) = &**property
                && !matches!(prop.as_str(), "backend" | "system" | "time")
            {
                return Err(internal_error(
                    "unresolved @compile intrinsic",
                    &format!("'@compile::{}' was not folded at compile time", prop),
                ));
            }
            check_expr(property, generic)
        }
        Expr::ArrayLiteral(elems) => {
            for elem in elems {
                check_expr(elem, generic)?;
            }
            Ok(())
        }
        Expr::Spread(inner) | Expr::QuestionMark(inner) => check_expr(inner, generic),
        Expr::ObjectLiteral(stmts) => check_stmts(stmts, false, generic),
        Expr::Instantiate { target, args } => {
            check_expr(target, generic)?;
            for arg in args {
                check_expr(arg, generic)?;
            }
            Ok(())
        }
        Expr::ArrayAllocate { size, length, .. } => {
            check_expr(size, generic)?;
            match length {
                Some(length) => check_expr(length, generic),
                None => Ok(()),
            }
        }
        Expr::New { target, .. } => check_expr(target, generic),
        Expr::UnaryOp { operand, .. } => check_expr(operand, generic),
        Expr::Cast { expr, .. } => check_expr(expr, generic),
        Expr::IndexAccess { object, indices } => {
            check_expr(object, generic)?;
            for index in indices {
                check_expr(index, generic)?;
            }
            Ok(())
        }
        Expr::Call { callee, args, .. } => {
            check_expr(callee, generic)?;
            for arg in args {
                check_expr(arg, generic)?;
            }
            Ok(())
        }
        Expr::PropertyAccess { object, .. } => check_expr(object, generic),
        Expr::HandleCall { object, args, .. } => {
            check_expr(object, generic)?;
            for arg in args {
                check_expr(arg, generic)?;
            }
            Ok(())
        }
        Expr::BinaryOp { left, right, .. } => {
            check_expr(left, generic)?;
            check_expr(right, generic)
        }
        Expr::PrefixUpdate { right, .. } => check_expr(right, generic),
        Expr::PostfixUpdate { left, .. } => check_expr(left, generic),
        Expr::Lambda { body, .. } => check_stmts(body, true, generic),
        Expr::IfExpr {
            condition,
            then_branch,
            else_branch,
        } => {
            check_expr(condition, generic)?;
            check_expr(then_branch, generic)?;
            check_expr(else_branch, generic)
        }
        Expr::BlockExpr {
            statements,
            final_expr,
        } => {
            check_stmts(statements, false, generic)?;
            match final_expr {
                Some(final_expr) => check_expr(final_expr, generic),
                None => Ok(()),
            }
        }
        Expr::InPlaceBlock { body } => check_stmts(body, false, generic),
        Expr::ForeignBlock { chunks, .. } => {
            for chunk in chunks {
                match chunk {
                    ForeignChunk::Interpolation(expr) => check_expr(expr, generic)?,
                    ForeignChunk::Statements(stmts) => check_stmts(stmts, false, generic)?,
                    ForeignChunk::Static(_) => {}
                }
            }
            Ok(())
        }
        Expr::LiteralInt(_)
        | Expr::LiteralUInt(_)
        | Expr::LiteralFloat(_)
        | Expr::LiteralString(_)
        | Expr::LiteralUString(_)
        | Expr::LiteralBool(_)
        | Expr::LiteralChar(_)
        | Expr::LiteralUChar(_)
        | Expr::LiteralVoid
        | Expr::LiteralUndefined
        | Expr::Identifier(_)
        | Expr::Super
        | Expr::This
        | Expr::Global
        | Expr::Default(_) => Ok(()),
    }
}
