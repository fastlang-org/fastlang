//! Middle-end generic monomorphization and compile-time `default()` support.
//!
//! This pass runs once per backend invocation, before code generation, and
//! rewrites generic `struct`/`enum`/`blueprint`/`impl` declarations into
//! concrete, fully-substituted AST declarations named with the same mangled
//! `__fl_*` spellings the C99 backend uses. Both backends therefore receive
//! ordinary concrete declarations instead of duplicating monomorphization
//! logic.
//!
//! It also resolves `Expr::Default(Some(ty))` (produced by `T.default()`
//! substitution and interpreter folding) plus leftover `X.default()` /
//! `X.defaultable()` calls on concrete types into real expressions, so
//! backends never need a type-default runtime hack.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::frontend::parser::ast::*;
use crate::loader::LoadedModule;

// ---------------------------------------------------------------------------
// Canonical spellings, mangled names, and the generic-type alias registry.
// (Moved from `backend::c::types`; the C99 backend delegates here so middle-
// end instantiations and backend type lowering share one naming scheme.)
// ---------------------------------------------------------------------------

thread_local! {
    /// Maps the canonical spelling of a generic type *as written* (with
    /// defaulted arguments still omitted) to the concrete monomorphized C
    /// name chosen during instantiation. This lets `c_type` resolve
    /// `Pair<int32>` and `Pair<int32, int32>` to the same C struct.
    static GENERIC_TYPE_ALIASES: RefCell<HashMap<String, String>> =
        RefCell::new(HashMap::new());
}

/// Strips `struct::`/`enum::`/`blueprint::` kind qualifiers from a type
/// spelling. FastLang has a single type namespace, so `struct::node<i32>`
/// and `blueprint::node<i32>` denote the same type and must canonicalize
/// identically for monomorphization naming and alias lookup.
pub fn canonical_type_spelling(spelling: &str) -> String {
    spelling
        .replace("struct::", "")
        .replace("enum::", "")
        .replace("blueprint::", "")
}

/// Canonical `name<arg,arg>` spelling (last `::` segment only) used to key
/// monomorphized type aliases.
pub fn generic_type_canonical(name: &str, generics: &[BaseType]) -> String {
    let stripped = name.rsplit("::").next().unwrap_or(name);
    format!(
        "{}<{}>",
        stripped,
        generics
            .iter()
            .map(|generic| canonical_type_spelling(&generic.as_str()))
            .collect::<Vec<_>>()
            .join(",")
    )
}

/// Registers that the generic type spelled `name<provided...>` monomorphizes
/// to the C name `c_name`.
pub fn register_generic_type_alias(name: &str, provided: &[BaseType], c_name: &str) {
    let key = generic_type_canonical(name, provided);
    GENERIC_TYPE_ALIASES.with(|aliases| {
        aliases.borrow_mut().insert(key, c_name.to_string());
    });
}

/// Returns the registered monomorphized C name for a generic type spelling,
/// if instantiation has already resolved it.
pub fn lookup_generic_type_alias(name: &str, generics: &[BaseType]) -> Option<String> {
    let key = generic_type_canonical(name, generics);
    GENERIC_TYPE_ALIASES.with(|aliases| aliases.borrow().get(&key).cloned())
}

thread_local! {
    /// Maps a monomorphized `__fl_*` C name back to the source type name
    /// (last `::` segment) so backends can resolve enum variant constructors
    /// and diagnostics against the spelling used in FastLang source.
    static MONO_SOURCE_NAMES: RefCell<HashMap<String, String>> =
        RefCell::new(HashMap::new());
}

/// Records that `c_name` was monomorphized from source type `source_name`.
pub fn register_mono_source_name(c_name: &str, source_name: &str) {
    MONO_SOURCE_NAMES.with(|names| {
        names
            .borrow_mut()
            .insert(c_name.to_string(), source_name.to_string());
    });
}

/// Returns the FastLang source name for a monomorphized `__fl_*` C name.
pub fn mono_source_name(c_name: &str) -> Option<String> {
    MONO_SOURCE_NAMES.with(|names| names.borrow().get(c_name).cloned())
}

/// `Result<T>` historically monomorphizes with `E = char[]` appended when the
/// caller omits it; kept in sync with the C99 backend's `c_type` lowering.
pub fn generic_enum_args(name: &str, generics: &[BaseType]) -> Vec<BaseType> {
    let mut args = generics.to_vec();
    if name == "Result" && args.len() == 1 {
        args.push(BaseType::Array {
            base_type: Box::new(BaseType::Char),
            size: Box::new(None),
        });
    }
    args
}

thread_local! {
    /// Maps each emitted `__fl_*` C name back to the canonical spelling it
    /// was derived from, so colliding sanitized spellings can be detected
    /// and suffixed deterministically (`_2`, `_3`, ...).
    static MONO_NAME_OWNERS: RefCell<HashMap<String, String>> =
        RefCell::new(HashMap::new());
}

thread_local! {
    /// Concrete array element types discovered while scanning the program.
    /// `impl array<T>` blocks are monomorphized once per element type so
    /// C99 can lower `arr.map(...)`/`arr-.iter()`/`arr[i]` handle calls.
    static ARRAY_IMPL_ELEMS: RefCell<Vec<BaseType>> = const { RefCell::new(Vec::new()) };
    /// Maps a `__fl_array_impl_*` impl-target name back to the element
    /// type it was instantiated for (used by the C99 backend to type `this`
    /// inside array methods as `T[]`).
    static ARRAY_IMPL_TARGET_ELEMS: RefCell<HashMap<String, BaseType>> =
        RefCell::new(HashMap::new());
}

/// Deterministic impl-target name for `impl array<T>` instantiated with
/// element type `elem`. The hash suffix keeps distinct canonical spellings
/// that sanitize identically from colliding.
pub fn array_impl_target_name(elem: &BaseType) -> String {
    let canonical = canonical_type_spelling(&elem.as_str());
    format!(
        "__fl_array_impl_{}_{:016x}",
        crate::frontend::parser::ast::sanitize_mono_spelling(&canonical),
        mono_name_hash(&canonical)
    )
}

/// Records the `array<T>` impl instantiation for `elem` under `target`.
fn register_array_impl_target(target: &str, elem: &BaseType) {
    ARRAY_IMPL_TARGET_ELEMS.with(|map| {
        map.borrow_mut().insert(target.to_string(), elem.clone());
    });
}

/// Returns the element type an `__fl_array_impl_*` target was built for.
pub fn array_impl_elem(target: &str) -> Option<BaseType> {
    ARRAY_IMPL_TARGET_ELEMS.with(|map| map.borrow().get(target).cloned())
}

/// Drains the array element types recorded by `note_type` during instantiation
/// scanning. Deduplicated by canonical spelling.
fn take_array_impl_elems() -> Vec<BaseType> {
    ARRAY_IMPL_ELEMS.with(|elems| {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for elem in elems.borrow_mut().drain(..) {
            let key = canonical_type_spelling(&elem.as_str());
            if seen.insert(key) {
                out.push(elem);
            }
        }
        out
    })
}

/// Records `ty`'s concrete array element types for `impl array<T>`
/// instantiation. Generic/`T`-containing elements are skipped (they are
/// handled by the surrounding generic-type monomorphization instead).
fn note_array_impl_elem(ty: &BaseType) {
    if type_mentions_generic_param(ty) {
        return;
    }
    ARRAY_IMPL_ELEMS.with(|elems| elems.borrow_mut().push(ty.clone()));
}

/// FNV-1a hash used to shorten over-long mono names so generated
/// `FL_TYPE_DEF_*`/`FL_TYPE_FWD_*` include guards stay within limits.
fn mono_name_hash(canonical: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in canonical.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Builds a unique, human-readable `__fl_*` C name from `prefix` and the
/// canonical type spelling. Distinct spellings that sanitize to the same
/// fragment receive deterministic `_2`, `_3`, ... suffixes; names longer
/// than 240 chars additionally get a short hash suffix to keep preprocessor
/// guards valid.
pub fn unique_mono_name(prefix: &str, canonical: &str) -> String {
    let mut base = format!(
        "{}{}",
        prefix,
        crate::frontend::parser::ast::sanitize_mono_spelling(canonical)
    );
    if base.len() > 240 {
        base = format!("{}_{:016x}", base, mono_name_hash(canonical));
    }
    MONO_NAME_OWNERS.with(|owners| {
        let mut owners = owners.borrow_mut();
        if owners
            .get(&base)
            .is_some_and(|existing| existing == canonical)
        {
            return base;
        }
        let mut candidate = base.clone();
        let mut suffix = 2;
        while owners.contains_key(&candidate) {
            candidate = format!("{}_{}", base, suffix);
            suffix += 1;
        }
        owners.insert(candidate.clone(), canonical.to_string());
        candidate
    })
}

/// Deterministic mangled name for a monomorphized generic `struct`/`blueprint`
/// instantiation (matches `backend::c::types::generic_struct_c_name`).
pub fn mono_struct_name(name: &str, generics: &[BaseType]) -> String {
    if let Some(alias) = lookup_generic_type_alias(name, generics) {
        return alias;
    }
    unique_mono_name("__fl_struct_", &generic_type_canonical(name, generics))
}

/// Deterministic mangled name for a monomorphized generic `enum`
/// instantiation (matches `backend::c::types::generic_enum_c_name`).
pub fn mono_enum_name(name: &str, generics: &[BaseType]) -> String {
    if let Some(alias) = lookup_generic_type_alias(name, generics) {
        return alias;
    }
    let canonical = format!(
        "{}<{}>",
        name,
        generics
            .iter()
            .map(|generic| canonical_type_spelling(&generic.as_str()))
            .collect::<Vec<_>>()
            .join(",")
    );
    unique_mono_name("__fl_enum_", &canonical)
}

// ---------------------------------------------------------------------------
// Generic-parameter substitution (ported from the former C99 `mono.rs`).
// ---------------------------------------------------------------------------

/// Substitutes generic parameters inside a type.
pub fn subst_type(ty: &BaseType, map: &HashMap<String, BaseType>) -> BaseType {
    ty.substitute_generics(map)
}

/// Substitutes generic parameters inside a parameter list.
pub fn subst_params(params: &mut [Param], map: &HashMap<String, BaseType>) {
    for param in params {
        param.type_node = subst_type(&param.type_node, map);
        if let Some(default) = &mut param.default_value {
            subst_expr(default, map);
            // `name := T.default()` leaves the parameter untyped; recover
            // the concrete type from the substituted default expression.
            if matches!(
                param.type_node,
                BaseType::Unknown | BaseType::Auto | BaseType::GenericParam(_)
            ) && let Expr::Default(Some(ty)) = &*default
            {
                param.type_node = ty.clone();
            }
        }
    }
}

/// Returns the concrete type when `expr` is a `T.default()` call where `T`
/// is a generic parameter present in `map`.
fn type_default_target(expr: &Expr, map: &HashMap<String, BaseType>) -> Option<BaseType> {
    if let Expr::Call { callee, args, .. } = expr
        && args.is_empty()
        && let Expr::PropertyAccess { object, property } = &**callee
        && property == "default"
        && let Expr::Identifier(name) = &**object
    {
        return map.get(name).cloned();
    }
    None
}

/// Returns the concrete type when `expr` is a `T.defaultable()` call where
/// `T` is a generic parameter present in `map`.
fn type_defaultable_target(expr: &Expr, map: &HashMap<String, BaseType>) -> Option<BaseType> {
    if let Expr::Call { callee, args, .. } = expr
        && args.is_empty()
        && let Expr::PropertyAccess { object, property } = &**callee
        && property == "defaultable"
        && let Expr::Identifier(name) = &**object
    {
        return map.get(name).cloned();
    }
    None
}

/// Substitutes generic parameters inside an expression, including nested
/// statement bodies (lambdas, blocks, object literals).
pub fn subst_expr(expr: &mut Expr, map: &HashMap<String, BaseType>) {
    // Rewrite `T.default()` (where `T` is a generic parameter) into
    // `Expr::Default(Some(concrete))`; resolved to a real expression by the
    // compile-time default pass.
    if let Some(concrete) = type_default_target(expr, map) {
        *expr = Expr::Default(Some(concrete));
        return;
    }
    // `T.defaultable()` is rewritten to a `.defaultable()` access on the
    // concrete type spelling; the compile-time default pass folds it once
    // the default-handle registry is known.
    if type_defaultable_target(expr, map).is_some()
        && let Expr::Call { callee, .. } = expr
        && let Expr::PropertyAccess { object, .. } = &**callee
        && let Expr::Identifier(name) = &**object
        && let Some(concrete) = map.get(name)
    {
        *expr = Expr::Call {
            callee: Box::new(Expr::PropertyAccess {
                object: Box::new(Expr::Identifier(canonical_type_spelling(
                    &concrete.as_str(),
                ))),
                property: "defaultable".to_string(),
            }),
            generics: Vec::new(),
            args: Vec::new(),
        };
        return;
    }
    match expr {
        Expr::Instantiate { target, args } => {
            subst_expr(target, map);
            for arg in args {
                subst_expr(arg, map);
            }
        }
        Expr::ArrayAllocate {
            type_node,
            size,
            length,
        } => {
            *type_node = subst_type(type_node, map);
            subst_expr(size, map);
            if let Some(length) = length {
                subst_expr(length, map);
            }
        }
        Expr::New { type_node, target } => {
            *type_node = subst_type(type_node, map);
            subst_expr(target, map);
        }
        Expr::UnaryOp { operand, .. } | Expr::QuestionMark(operand) => subst_expr(operand, map),
        Expr::Spread { operand, .. } => subst_expr(operand, map),
        Expr::Default(Some(inner)) => *inner = subst_type(inner, map),
        Expr::Cast {
            expr: inner,
            target_type,
        } => {
            *target_type = subst_type(target_type, map);
            subst_expr(inner, map);
        }
        Expr::IndexAccess { object, indices } => {
            subst_expr(object, map);
            for index in indices {
                subst_expr(index, map);
            }
        }
        Expr::Call {
            callee,
            generics,
            args,
        } => {
            for generic in generics {
                *generic = subst_type(generic, map);
            }
            subst_expr(callee, map);
            for arg in args {
                subst_expr(arg, map);
            }
        }
        Expr::MacroCall { callee, args } => {
            subst_expr(callee, map);
            for arg in args {
                subst_expr(arg, map);
            }
        }
        Expr::PropertyAccess { object, .. } => subst_expr(object, map),
        Expr::HandleCall { object, args, .. } => {
            subst_expr(object, map);
            for arg in args {
                subst_expr(arg, map);
            }
        }
        Expr::NamespaceAccess { property, .. } => subst_expr(property, map),
        Expr::BinaryOp { left, right, .. } => {
            subst_expr(left, map);
            subst_expr(right, map);
        }
        Expr::PrefixUpdate { right, .. } => subst_expr(right, map),
        Expr::PostfixUpdate { left, .. } => subst_expr(left, map),
        Expr::Lambda {
            params,
            return_type,
            body,
        } => {
            subst_params(params, map);
            if let Some(ret) = return_type {
                *ret = subst_type(ret, map);
            }
            subst_stmts(body, map);
        }
        Expr::IfExpr {
            condition,
            then_branch,
            else_branch,
        } => {
            subst_expr(condition, map);
            subst_expr(then_branch, map);
            subst_expr(else_branch, map);
        }
        Expr::BlockExpr {
            statements,
            final_expr,
        } => {
            subst_stmts(statements, map);
            if let Some(final_expr) = final_expr {
                subst_expr(final_expr, map);
            }
        }
        Expr::ObjectLiteral(stmts) | Expr::InPlaceBlock { body: stmts } => subst_stmts(stmts, map),
        Expr::ForeignBlock { chunks, .. } => {
            for chunk in chunks {
                match chunk {
                    ForeignChunk::Interpolation(inner) => subst_expr(inner, map),
                    ForeignChunk::Statements(stmts) => subst_stmts(stmts, map),
                    ForeignChunk::Static(_) => {}
                }
            }
        }
        _ => {}
    }
}

/// Substitutes generic parameters inside a statement list.
pub fn subst_stmts(stmts: &mut [Stmt], map: &HashMap<String, BaseType>) {
    for stmt in stmts {
        subst_stmt(stmt, map);
    }
}

fn subst_either_block(block: &mut EitherBlock, map: &HashMap<String, BaseType>) {
    if let EitherBlock::Inline(stmts) = block {
        subst_stmts(stmts, map);
    } else if let EitherBlock::External(expr) = block {
        subst_expr(expr, map);
    }
}

/// Substitutes generic parameters inside a single statement.
pub fn subst_stmt(stmt: &mut Stmt, map: &HashMap<String, BaseType>) {
    match stmt {
        Stmt::Declaration(decl) => subst_decl(decl, map),
        Stmt::Splice(stmts) | Stmt::Block(stmts) | Stmt::ThisBlock(stmts) => {
            subst_stmts(stmts, map)
        }
        Stmt::CompileValidation { body, args } => {
            subst_stmts(body, map);
            for arg in args {
                subst_expr(arg, map);
            }
        }
        Stmt::CaseStmt { option, set, body } => {
            subst_expr(option, map);
            subst_expr(set, map);
            subst_stmts(body, map);
        }
        Stmt::SwitchStmt {
            condition, cases, ..
        } => {
            subst_expr(condition, map);
            subst_stmts(cases, map);
        }
        Stmt::ReturnStmt(Some(expr)) | Stmt::YieldStmt(Some(expr)) => subst_expr(expr, map),
        Stmt::ForIn {
            item_decl,
            iterable,
            body,
        } => {
            subst_stmt(item_decl, map);
            subst_expr(iterable, map);
            subst_stmts(body, map);
        }
        Stmt::CallStmt(expr) | Stmt::ExpressionStmt(expr) | Stmt::ThrowStmt(expr) => {
            subst_expr(expr, map)
        }
        Stmt::TryCatchStmt { try_block, catches } => {
            subst_stmts(try_block, map);
            for catch in catches {
                if let Some(param_type) = &mut catch.param_type {
                    *param_type = subst_type(param_type, map);
                }
                subst_stmts(&mut catch.body, map);
            }
        }
        Stmt::ReassignStmt { target, value, .. } => {
            subst_expr(target, map);
            subst_expr(value, map);
        }
        Stmt::AddPropertyStmt { value, .. } | Stmt::GotoStmt(value) => subst_expr(value, map),
        Stmt::IfStmt {
            condition,
            then_block,
            else_block,
        } => {
            subst_expr(condition, map);
            subst_stmts(then_block, map);
            if let Some(else_block) = else_block {
                subst_stmts(else_block, map);
            }
        }
        Stmt::LoopStmt { count, body } => {
            if let Some(count) = count {
                subst_expr(count, map);
            }
            subst_either_block(body, map);
        }
        Stmt::WhileStmt { condition, body } => {
            subst_expr(condition, map);
            subst_either_block(body, map);
        }
        Stmt::DoWhileStmt { body, condition } => {
            subst_either_block(body, map);
            subst_expr(condition, map);
        }
        Stmt::ForStmt {
            init,
            condition,
            increment,
            body,
        } => {
            if let Some(init) = init {
                subst_stmt(init, map);
            }
            if let Some(condition) = condition {
                subst_expr(condition, map);
            }
            if let Some(increment) = increment {
                subst_stmt(increment, map);
            }
            subst_either_block(body, map);
        }
        Stmt::ForInStmt {
            item,
            iterable,
            body,
        } => {
            subst_stmt(item, map);
            subst_expr(iterable, map);
            subst_either_block(body, map);
        }
        Stmt::DelStmt { target, .. } => subst_expr(target, map),
        Stmt::BreakStmt | Stmt::ContinueStmt | Stmt::LeaveStmt | Stmt::UsingStmt(_) => {}
        Stmt::ReturnStmt(None) | Stmt::YieldStmt(None) => {}
    }
}

/// Substitutes generic parameters inside a declaration (signatures, field
/// types, and nested bodies).
pub fn subst_decl(decl: &mut Decl, map: &HashMap<String, BaseType>) {
    match decl {
        Decl::VarDecl {
            type_node, value, ..
        } => {
            *type_node = subst_type(type_node, map);
            subst_expr(value, map);
        }
        Decl::ArrayDecl {
            type_node,
            length,
            value,
            ..
        } => {
            *type_node = subst_type(type_node, map);
            subst_expr(length, map);
            subst_expr(value, map);
        }
        Decl::DestructureDecl {
            type_node,
            assignments,
            ..
        } => {
            *type_node = subst_type(type_node, map);
            for (_, explicit, value) in assignments {
                if let Some(explicit) = explicit {
                    *explicit = subst_type(explicit, map);
                }
                subst_expr(value, map);
            }
        }
        Decl::ObjectDestructureDecl { fields, rhs, .. } => {
            for (field_type, _) in fields {
                *field_type = subst_type(field_type, map);
            }
            subst_expr(rhs, map);
        }
        Decl::BlockDecl {
            return_type,
            statements,
            ..
        } => {
            if let Some(ret) = return_type {
                *ret = subst_type(ret, map);
            }
            subst_stmts(statements, map);
        }
        Decl::FnDecl {
            params,
            return_type,
            body,
            labels,
            handle_block,
            ..
        } => {
            subst_params(params, map);
            *return_type = subst_type(return_type, map);
            subst_stmts(body, map);
            for label in labels {
                subst_decl(label, map);
            }
            for decl in handle_block {
                subst_decl(decl, map);
            }
        }
        Decl::LabelDecl { body, .. } => subst_stmts(body, map),
        Decl::NamespaceDecl { decls, .. } => {
            for decl in decls {
                subst_decl(decl, map);
            }
        }
        Decl::ImplDecl {
            methods,
            handle_block,
            static_block,
            ..
        } => {
            for decl in methods.iter_mut().chain(handle_block).chain(static_block) {
                subst_decl(decl, map);
            }
        }
        Decl::StructDecl {
            public_block,
            private_block,
            protected_block,
            layout_fields,
            handle_block,
            static_block,
            ..
        } => {
            for decl in public_block
                .iter_mut()
                .chain(private_block)
                .chain(protected_block)
                .chain(layout_fields)
                .chain(handle_block)
                .chain(static_block)
            {
                subst_decl(decl, map);
            }
        }
        Decl::EnumDecl {
            variants,
            handle_block,
            ..
        } => {
            for variant in variants {
                match &mut variant.payload {
                    EnumVariantPayload::Tuple(types) => {
                        for ty in types {
                            *ty = subst_type(ty, map);
                        }
                    }
                    EnumVariantPayload::Struct(fields) => {
                        for field in fields {
                            field.type_node = subst_type(&field.type_node, map);
                        }
                    }
                    EnumVariantPayload::None => {}
                }
                if let Some(discriminant) = &mut variant.discriminant {
                    subst_expr(discriminant, map);
                }
            }
            for decl in handle_block {
                subst_decl(decl, map);
            }
        }
        Decl::BlueprintDecl {
            definition: BlueprintDef::Explicit(fields),
            share_directive,
            ..
        } => {
            for field in fields {
                field.type_node = subst_type(&field.type_node, map);
                if let Some(default) = &mut field.default_value {
                    subst_expr(default, map);
                }
            }
            if let Some(sd) = share_directive {
                if let Some(cond) = &mut sd.condition {
                    subst_expr(cond, map);
                }
                if let Some(block) = &mut sd.then_block {
                    subst_stmts(block, map);
                }
            }
        }
        Decl::ExternFnDecl {
            params,
            return_type,
            ..
        } => {
            subst_params(params, map);
            *return_type = subst_type(return_type, map);
        }
        Decl::ExternBlockDecl { decls, .. } => {
            for decl in decls {
                subst_decl(decl, map);
            }
        }
        Decl::CompileDecl { decls, .. } => {
            for decl in decls {
                subst_decl(decl, map);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Compile-time `default()` / `defaultable()` resolution.
// ---------------------------------------------------------------------------

/// Names of types (last `::` segment) that declare a user `default` handle
/// method. Populated while collecting templates.
fn default_handle_types(stmts: &[Stmt], out: &mut HashSet<String>) {
    for stmt in stmts {
        let Stmt::Declaration(decl) = stmt else {
            continue;
        };
        default_handle_types_in_decl(decl, out);
    }
}

fn decls_have_default_method(decls: &[Decl]) -> bool {
    decls.iter().any(|decl| match decl {
        Decl::FnDecl { name, .. } => name == "default",
        Decl::NamespaceDecl { decls, .. } => decls_have_default_method(decls),
        _ => false,
    })
}

fn default_handle_types_in_decl(decl: &Decl, out: &mut HashSet<String>) {
    match decl {
        Decl::StructDecl {
            name,
            handle_block,
            static_block,
            handles,
            ..
        } => {
            if decls_have_default_method(handle_block)
                || decls_have_default_method(static_block)
                || handles.iter().any(|h| matches!(h, HandleMethods::Default))
            {
                out.insert(name.rsplit("::").next().unwrap_or(name).to_string());
            }
        }
        Decl::EnumDecl {
            name,
            handle_block,
            handles,
            ..
        } => {
            if decls_have_default_method(handle_block)
                || handles.iter().any(|h| matches!(h, HandleMethods::Default))
            {
                out.insert(name.rsplit("::").next().unwrap_or(name).to_string());
            }
        }
        Decl::ImplDecl {
            target,
            handle_block,
            static_block,
            methods,
            ..
        } => {
            if decls_have_default_method(handle_block)
                || decls_have_default_method(static_block)
                || decls_have_default_method(methods)
            {
                let base = target
                    .rsplit("::")
                    .next()
                    .unwrap_or(target)
                    .split('<')
                    .next()
                    .unwrap_or(target);
                out.insert(base.to_string());
            }
        }
        Decl::NamespaceDecl { decls, .. } => {
            for decl in decls {
                default_handle_types_in_decl(decl, out);
            }
        }
        _ => {}
    }
}

/// Source (unmangled) type name used for `default` handle lookups.
fn source_type_name(ty: &BaseType) -> Option<String> {
    match ty {
        BaseType::Struct { name, .. }
        | BaseType::Enum { name, .. }
        | BaseType::Blueprint { name, .. } => {
            Some(name.rsplit("::").next().unwrap_or(name).to_string())
        }
        _ => None,
    }
}

/// C99 naming for default-value expressions: monomorphized `__fl_*` names
/// for generic instantiations (via the shared alias registry), plain names
/// otherwise.
pub fn c99_default_type_name(ty: &BaseType) -> Option<String> {
    match ty {
        BaseType::Struct { name, generics, .. } => {
            if generics.is_empty() {
                Some(name.rsplit("::").next().unwrap_or(name).to_string())
            } else {
                Some(mono_struct_name(name, generics))
            }
        }
        BaseType::Enum { name, generics, .. } => {
            if generics.is_empty() {
                Some(name.rsplit("::").next().unwrap_or(name).to_string())
            } else {
                let args = generic_enum_args(name, generics);
                Some(mono_enum_name(name, &args))
            }
        }
        BaseType::Blueprint { name, generics, .. } => {
            if generics.is_empty() {
                Some(name.rsplit("::").next().unwrap_or(name).to_string())
            } else if let Some(alias) = lookup_generic_type_alias(name, generics) {
                Some(alias)
            } else {
                Some(mono_struct_name(name, generics))
            }
        }
        _ => None,
    }
}

/// Returns true when `ty` names a user type that declares a `default`
/// handle method.
pub fn type_has_default_handle(ty: &BaseType, default_handles: &HashSet<String>) -> bool {
    source_type_name(ty).is_some_and(|name| default_handles.contains(&name))
}

/// True for types that have a meaningful compile-time default: primitives
/// and named types declaring a `default` handle.
fn is_defaultable(ty: &BaseType, default_handles: &HashSet<String>) -> bool {
    match ty {
        BaseType::Int(_)
        | BaseType::UInt(_)
        | BaseType::USize
        | BaseType::ISize
        | BaseType::Float(_)
        | BaseType::Bool
        | BaseType::Char
        | BaseType::UChar => true,
        BaseType::Struct { .. } | BaseType::Enum { .. } | BaseType::Blueprint { .. } => {
            type_has_default_handle(ty, default_handles)
        }
        BaseType::Type(inner) => is_defaultable(inner, default_handles),
        _ => false,
    }
}

/// Backwards-compatible entry point used by generic substitution:
/// `T.defaultable()` folds using primitive/default-handle knowledge only.
pub fn defaultable_for_type(ty: &BaseType, default_handles: &HashSet<String>) -> bool {
    is_defaultable(ty, default_handles)
}

/// Builds the compile-time default expression for a concrete type.
///
/// * Primitives lower to literals.
/// * Pointer-like and string types lower to a null cast.
/// * Named types with a user `default` handle lower to a call of that
///   method on the (possibly monomorphized) type; `namer` supplies the
///   backend-specific type spelling (`__fl_*` for C99, `type_to_cpp` for
///   C++).
/// * Other named types lower to a zero-value instantiation expression.
///
/// Returns `None` for types that have no compile-time default (generic
/// parameters, `auto`, function types, ...); callers keep `Expr::Default`
/// for those.
pub fn default_expr_for_type_with(
    ty: &BaseType,
    default_handles: &HashSet<String>,
    namer: &dyn Fn(&BaseType) -> Option<String>,
) -> Option<Expr> {
    match ty {
        BaseType::Int(_) | BaseType::UInt(_) | BaseType::USize | BaseType::ISize => {
            Some(Expr::LiteralInt(0))
        }
        BaseType::Float(_) => Some(Expr::LiteralFloat(0.0)),
        BaseType::Bool => Some(Expr::LiteralBool(false)),
        BaseType::Char => Some(Expr::LiteralChar('\0')),
        BaseType::UChar => Some(Expr::LiteralUChar(0)),
        BaseType::Str | BaseType::UStr => Some(Expr::Cast {
            expr: Box::new(Expr::LiteralInt(0)),
            target_type: ty.clone(),
        }),
        BaseType::RawPointer(_) | BaseType::Address(_) | BaseType::Array { .. } => {
            Some(Expr::Cast {
                expr: Box::new(Expr::LiteralInt(0)),
                target_type: ty.clone(),
            })
        }
        BaseType::Type(inner) => default_expr_for_type_with(inner, default_handles, namer),
        BaseType::Struct { .. } | BaseType::Enum { .. } | BaseType::Blueprint { .. } => {
            let type_name = namer(ty)?;
            if type_has_default_handle(ty, default_handles) {
                // Call the user-defined `default` handle method on the
                // concrete (possibly monomorphized) type.
                return Some(Expr::Call {
                    callee: Box::new(Expr::NamespaceAccess {
                        namespace: type_name,
                        property: Box::new(Expr::Identifier("default".to_string())),
                    }),
                    generics: Vec::new(),
                    args: Vec::new(),
                });
            }
            Some(Expr::Instantiate {
                target: Box::new(Expr::Identifier(type_name)),
                args: Vec::new(),
            })
        }
        _ => None,
    }
}

/// Extracts a type spelling from an expression used in type position
/// (`int32`, `"int32"`, `type<int32>`, `Option<int32>`, ...).
fn type_spelling_of_expr(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Identifier(name) => Some(name.clone()),
        Expr::LiteralString(s) | Expr::LiteralUString(s) => {
            let stripped = s
                .strip_prefix("type<")
                .and_then(|inner| inner.strip_suffix('>'))
                .unwrap_or(s);
            Some(stripped.to_string())
        }
        Expr::NamespaceAccess {
            namespace,
            property,
        } => {
            if let Expr::Identifier(prop) = &**property {
                Some(format!("{}::{}", namespace, prop))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Resolves `X.default()` / `X.defaultable()` (call or bare property access)
/// on a concrete type expression.
fn resolve_type_member_call(
    expr: &mut Expr,
    default_handles: &HashSet<String>,
    namer: &dyn Fn(&BaseType) -> Option<String>,
) -> bool {
    let (object, property) = match &*expr {
        Expr::Call { callee, args, .. } if args.is_empty() => match &**callee {
            Expr::PropertyAccess { object, property } => (object, property),
            _ => return false,
        },
        Expr::PropertyAccess { object, property } => (object, property),
        _ => return false,
    };
    let Some(spelling) = type_spelling_of_expr(object.as_ref()) else {
        return false;
    };
    let ty = BaseType::from_str(&spelling);
    if property == "default" {
        if let Some(replacement) = default_expr_for_type_with(&ty, default_handles, namer) {
            *expr = replacement;
            return true;
        }
    } else if property == "defaultable" {
        *expr = Expr::LiteralBool(is_defaultable(&ty, default_handles));
        return true;
    }
    false
}

/// Resolves `Expr::Default(Some(ty))` and `.default()`/`.defaultable()`
/// calls on concrete type expressions into real expressions throughout
/// `expr`.
pub fn resolve_defaults_in_expr(
    expr: &mut Expr,
    default_handles: &HashSet<String>,
    namer: &dyn Fn(&BaseType) -> Option<String>,
) {
    // `Expr::Default(Some(ty))` -> concrete default expression.
    if let Expr::Default(Some(ty)) = expr
        && let Some(replacement) = default_expr_for_type_with(ty, default_handles, namer)
    {
        *expr = replacement;
        return;
    }
    if resolve_type_member_call(expr, default_handles, namer) {
        return;
    }
    match expr {
        Expr::Instantiate { target, args } => {
            resolve_defaults_in_expr(target, default_handles, namer);
            for arg in args {
                resolve_defaults_in_expr(arg, default_handles, namer);
            }
        }
        Expr::ArrayAllocate {
            type_node,
            size,
            length,
        } => {
            resolve_defaults_in_type(type_node, default_handles, namer);
            resolve_defaults_in_expr(size, default_handles, namer);
            if let Some(length) = length {
                resolve_defaults_in_expr(length, default_handles, namer);
            }
        }
        Expr::New { type_node, target } => {
            resolve_defaults_in_type(type_node, default_handles, namer);
            resolve_defaults_in_expr(target, default_handles, namer);
        }
        Expr::UnaryOp { operand, .. } | Expr::QuestionMark(operand) => {
            resolve_defaults_in_expr(operand, default_handles, namer)
        }
        Expr::Spread { operand, .. } => resolve_defaults_in_expr(operand, default_handles, namer),
        Expr::Default(Some(inner)) => resolve_defaults_in_type(inner, default_handles, namer),
        Expr::Cast {
            expr: inner,
            target_type,
        } => {
            resolve_defaults_in_type(target_type, default_handles, namer);
            resolve_defaults_in_expr(inner, default_handles, namer);
        }
        Expr::IndexAccess { object, indices } => {
            resolve_defaults_in_expr(object, default_handles, namer);
            for index in indices {
                resolve_defaults_in_expr(index, default_handles, namer);
            }
        }
        Expr::Call {
            callee,
            generics,
            args,
        } => {
            for generic in generics {
                resolve_defaults_in_type(generic, default_handles, namer);
            }
            resolve_defaults_in_expr(callee, default_handles, namer);
            for arg in args {
                resolve_defaults_in_expr(arg, default_handles, namer);
            }
        }
        Expr::MacroCall { callee, args } => {
            resolve_defaults_in_expr(callee, default_handles, namer);
            for arg in args {
                resolve_defaults_in_expr(arg, default_handles, namer);
            }
        }
        Expr::PropertyAccess { object, .. } => {
            resolve_defaults_in_expr(object, default_handles, namer)
        }
        Expr::HandleCall { object, args, .. } => {
            resolve_defaults_in_expr(object, default_handles, namer);
            for arg in args {
                resolve_defaults_in_expr(arg, default_handles, namer);
            }
        }
        Expr::NamespaceAccess { property, .. } => {
            resolve_defaults_in_expr(property, default_handles, namer)
        }
        Expr::BinaryOp { left, right, .. } => {
            resolve_defaults_in_expr(left, default_handles, namer);
            resolve_defaults_in_expr(right, default_handles, namer);
        }
        Expr::PrefixUpdate { right, .. } => resolve_defaults_in_expr(right, default_handles, namer),
        Expr::PostfixUpdate { left, .. } => resolve_defaults_in_expr(left, default_handles, namer),
        Expr::Lambda {
            params,
            return_type,
            body,
        } => {
            resolve_defaults_in_params(params, default_handles, namer);
            if let Some(ret) = return_type {
                resolve_defaults_in_type(ret, default_handles, namer);
            }
            resolve_defaults_in_stmts(body, default_handles, namer);
        }
        Expr::IfExpr {
            condition,
            then_branch,
            else_branch,
        } => {
            resolve_defaults_in_expr(condition, default_handles, namer);
            resolve_defaults_in_expr(then_branch, default_handles, namer);
            resolve_defaults_in_expr(else_branch, default_handles, namer);
        }
        Expr::BlockExpr {
            statements,
            final_expr,
        } => {
            resolve_defaults_in_stmts(statements, default_handles, namer);
            if let Some(final_expr) = final_expr {
                resolve_defaults_in_expr(final_expr, default_handles, namer);
            }
        }
        Expr::ObjectLiteral(stmts) | Expr::InPlaceBlock { body: stmts } => {
            resolve_defaults_in_stmts(stmts, default_handles, namer)
        }
        Expr::ForeignBlock { chunks, .. } => {
            for chunk in chunks {
                match chunk {
                    ForeignChunk::Interpolation(inner) => {
                        resolve_defaults_in_expr(inner, default_handles, namer)
                    }
                    ForeignChunk::Statements(stmts) => {
                        resolve_defaults_in_stmts(stmts, default_handles, namer)
                    }
                    ForeignChunk::Static(_) => {}
                }
            }
        }
        _ => {}
    }
}

fn resolve_defaults_in_type(
    ty: &mut BaseType,
    default_handles: &HashSet<String>,
    namer: &dyn Fn(&BaseType) -> Option<String>,
) {
    match ty {
        BaseType::Array { base_type, size } => {
            resolve_defaults_in_type(base_type, default_handles, namer);
            if let Some(expr) = size.as_mut().as_mut() {
                resolve_defaults_in_expr(expr, default_handles, namer);
            }
        }
        BaseType::RawPointer(inner) | BaseType::Address(inner) | BaseType::Type(inner) => {
            resolve_defaults_in_type(inner, default_handles, namer)
        }
        BaseType::Struct { generics, .. } | BaseType::Blueprint { generics, .. } => {
            for generic in generics {
                resolve_defaults_in_type(generic, default_handles, namer);
            }
        }
        BaseType::Enum {
            generics,
            underlying_type,
            ..
        } => {
            for generic in generics {
                resolve_defaults_in_type(generic, default_handles, namer);
            }
            if let Some(inner) = underlying_type {
                resolve_defaults_in_type(inner, default_handles, namer);
            }
        }
        BaseType::Tuple(fields) => {
            for (_, field_ty) in fields {
                resolve_defaults_in_type(field_ty, default_handles, namer);
            }
        }
        BaseType::Generic(ts) => {
            for t in ts {
                resolve_defaults_in_type(t, default_handles, namer);
            }
        }
        BaseType::Method {
            params,
            return_type,
            ..
        }
        | BaseType::Fn {
            params,
            return_type,
            ..
        }
        | BaseType::Macro {
            params,
            return_type,
            ..
        }
        | BaseType::Lambda {
            params,
            return_type,
            ..
        } => {
            for p in params {
                resolve_defaults_in_type(p, default_handles, namer);
            }
            resolve_defaults_in_type(return_type, default_handles, namer);
        }
        _ => {}
    }
}

fn resolve_defaults_in_params(
    params: &mut [Param],
    default_handles: &HashSet<String>,
    namer: &dyn Fn(&BaseType) -> Option<String>,
) {
    for param in params {
        if let Some(default) = &mut param.default_value {
            resolve_defaults_in_expr(default, default_handles, namer);
        }
    }
}

fn resolve_defaults_either_block(
    block: &mut EitherBlock,
    default_handles: &HashSet<String>,
    namer: &dyn Fn(&BaseType) -> Option<String>,
) {
    if let EitherBlock::Inline(stmts) = block {
        resolve_defaults_in_stmts(stmts, default_handles, namer);
    } else if let EitherBlock::External(expr) = block {
        resolve_defaults_in_expr(expr, default_handles, namer);
    }
}

/// Resolves compile-time defaults throughout a statement list.
pub fn resolve_defaults_in_stmts(
    stmts: &mut [Stmt],
    default_handles: &HashSet<String>,
    namer: &dyn Fn(&BaseType) -> Option<String>,
) {
    for stmt in stmts {
        resolve_defaults_in_stmt(stmt, default_handles, namer);
    }
}

fn resolve_defaults_in_stmt(
    stmt: &mut Stmt,
    default_handles: &HashSet<String>,
    namer: &dyn Fn(&BaseType) -> Option<String>,
) {
    match stmt {
        Stmt::Declaration(decl) => resolve_defaults_in_decl(decl, default_handles, namer),
        Stmt::Splice(stmts) | Stmt::Block(stmts) | Stmt::ThisBlock(stmts) => {
            resolve_defaults_in_stmts(stmts, default_handles, namer)
        }
        Stmt::CompileValidation { body, args } => {
            resolve_defaults_in_stmts(body, default_handles, namer);
            for arg in args {
                resolve_defaults_in_expr(arg, default_handles, namer);
            }
        }
        Stmt::CaseStmt { option, set, body } => {
            resolve_defaults_in_expr(option, default_handles, namer);
            resolve_defaults_in_expr(set, default_handles, namer);
            resolve_defaults_in_stmts(body, default_handles, namer);
        }
        Stmt::SwitchStmt {
            condition, cases, ..
        } => {
            resolve_defaults_in_expr(condition, default_handles, namer);
            resolve_defaults_in_stmts(cases, default_handles, namer);
        }
        Stmt::ReturnStmt(Some(expr)) | Stmt::YieldStmt(Some(expr)) => {
            resolve_defaults_in_expr(expr, default_handles, namer)
        }
        Stmt::ForIn {
            item_decl,
            iterable,
            body,
        } => {
            resolve_defaults_in_stmt(item_decl, default_handles, namer);
            resolve_defaults_in_expr(iterable, default_handles, namer);
            resolve_defaults_in_stmts(body, default_handles, namer);
        }
        Stmt::CallStmt(expr) | Stmt::ExpressionStmt(expr) | Stmt::ThrowStmt(expr) => {
            resolve_defaults_in_expr(expr, default_handles, namer)
        }
        Stmt::TryCatchStmt { try_block, catches } => {
            resolve_defaults_in_stmts(try_block, default_handles, namer);
            for catch in catches {
                resolve_defaults_in_stmts(&mut catch.body, default_handles, namer);
            }
        }
        Stmt::ReassignStmt { target, value, .. } => {
            resolve_defaults_in_expr(target, default_handles, namer);
            resolve_defaults_in_expr(value, default_handles, namer);
        }
        Stmt::AddPropertyStmt { value, .. } | Stmt::GotoStmt(value) => {
            resolve_defaults_in_expr(value, default_handles, namer)
        }
        Stmt::IfStmt {
            condition,
            then_block,
            else_block,
        } => {
            resolve_defaults_in_expr(condition, default_handles, namer);
            resolve_defaults_in_stmts(then_block, default_handles, namer);
            if let Some(else_block) = else_block {
                resolve_defaults_in_stmts(else_block, default_handles, namer);
            }
        }
        Stmt::LoopStmt { count, body } => {
            if let Some(count) = count {
                resolve_defaults_in_expr(count, default_handles, namer);
            }
            resolve_defaults_either_block(body, default_handles, namer);
        }
        Stmt::WhileStmt { condition, body } => {
            resolve_defaults_in_expr(condition, default_handles, namer);
            resolve_defaults_either_block(body, default_handles, namer);
        }
        Stmt::DoWhileStmt { body, condition } => {
            resolve_defaults_either_block(body, default_handles, namer);
            resolve_defaults_in_expr(condition, default_handles, namer);
        }
        Stmt::ForStmt {
            init,
            condition,
            increment,
            body,
        } => {
            if let Some(init) = init {
                resolve_defaults_in_stmt(init, default_handles, namer);
            }
            if let Some(condition) = condition {
                resolve_defaults_in_expr(condition, default_handles, namer);
            }
            if let Some(increment) = increment {
                resolve_defaults_in_stmt(increment, default_handles, namer);
            }
            resolve_defaults_either_block(body, default_handles, namer);
        }
        Stmt::ForInStmt {
            item,
            iterable,
            body,
        } => {
            resolve_defaults_in_stmt(item, default_handles, namer);
            resolve_defaults_in_expr(iterable, default_handles, namer);
            resolve_defaults_either_block(body, default_handles, namer);
        }
        Stmt::DelStmt { target, .. } => resolve_defaults_in_expr(target, default_handles, namer),
        Stmt::BreakStmt
        | Stmt::ContinueStmt
        | Stmt::LeaveStmt
        | Stmt::UsingStmt(_)
        | Stmt::ReturnStmt(None)
        | Stmt::YieldStmt(None) => {}
    }
}

fn resolve_defaults_in_decl(
    decl: &mut Decl,
    default_handles: &HashSet<String>,
    namer: &dyn Fn(&BaseType) -> Option<String>,
) {
    match decl {
        Decl::VarDecl { value, .. } => resolve_defaults_in_expr(value, default_handles, namer),
        Decl::ArrayDecl { length, value, .. } => {
            resolve_defaults_in_expr(length, default_handles, namer);
            resolve_defaults_in_expr(value, default_handles, namer);
        }
        Decl::DestructureDecl { assignments, .. } => {
            for (_, _, value) in assignments {
                resolve_defaults_in_expr(value, default_handles, namer);
            }
        }
        Decl::ObjectDestructureDecl { rhs, .. } => {
            resolve_defaults_in_expr(rhs, default_handles, namer)
        }
        Decl::BlockDecl { statements, .. } => {
            resolve_defaults_in_stmts(statements, default_handles, namer)
        }
        Decl::FnDecl {
            params,
            body,
            labels,
            handle_block,
            ..
        } => {
            resolve_defaults_in_params(params, default_handles, namer);
            resolve_defaults_in_stmts(body, default_handles, namer);
            for label in labels {
                resolve_defaults_in_decl(label, default_handles, namer);
            }
            for decl in handle_block {
                resolve_defaults_in_decl(decl, default_handles, namer);
            }
        }
        Decl::LabelDecl { body, .. } => resolve_defaults_in_stmts(body, default_handles, namer),
        Decl::NamespaceDecl { decls, .. } => {
            for decl in decls {
                resolve_defaults_in_decl(decl, default_handles, namer);
            }
        }
        Decl::ImplDecl {
            methods,
            handle_block,
            static_block,
            ..
        } => {
            for decl in methods.iter_mut().chain(handle_block).chain(static_block) {
                resolve_defaults_in_decl(decl, default_handles, namer);
            }
        }
        Decl::StructDecl {
            public_block,
            private_block,
            protected_block,
            layout_fields,
            handle_block,
            static_block,
            ..
        } => {
            for decl in public_block
                .iter_mut()
                .chain(private_block)
                .chain(protected_block)
                .chain(layout_fields)
                .chain(handle_block)
                .chain(static_block)
            {
                resolve_defaults_in_decl(decl, default_handles, namer);
            }
        }
        Decl::EnumDecl {
            variants,
            handle_block,
            ..
        } => {
            for variant in variants {
                if let Some(discriminant) = &mut variant.discriminant {
                    resolve_defaults_in_expr(discriminant, default_handles, namer);
                }
            }
            for decl in handle_block {
                resolve_defaults_in_decl(decl, default_handles, namer);
            }
        }
        Decl::BlueprintDecl {
            definition: BlueprintDef::Explicit(fields),
            ..
        } => {
            for field in fields {
                if let Some(default) = &mut field.default_value {
                    resolve_defaults_in_expr(default, default_handles, namer);
                }
            }
        }
        Decl::ExternBlockDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
            for decl in decls {
                resolve_defaults_in_decl(decl, default_handles, namer);
            }
        }
        _ => {}
    }
}

/// Collects the set of type names declaring a `default` handle method.
pub fn collect_default_handle_types(
    main_ast: &[Stmt],
    modules: &[LoadedModule],
) -> HashSet<String> {
    let mut default_handles = HashSet::new();
    default_handle_types(main_ast, &mut default_handles);
    for module in modules {
        default_handle_types(&module.ast, &mut default_handles);
    }
    default_handles
}

/// Runs the compile-time default resolution over a whole program fragment
/// using the C99 (`__fl_*`) type naming.
pub fn resolve_program_defaults_c99(main_ast: &mut [Stmt], modules: &mut [LoadedModule]) {
    let default_handles = collect_default_handle_types(main_ast, modules);
    let namer = |ty: &BaseType| c99_default_type_name(ty);
    resolve_defaults_in_stmts(main_ast, &default_handles, &namer);
    for module in modules.iter_mut() {
        resolve_defaults_in_stmts(&mut module.ast, &default_handles, &namer);
    }
}

/// Runs the compile-time default resolution over a whole program fragment
/// using a caller-provided type naming (e.g. C++ `type_to_cpp` spellings).
pub fn resolve_program_defaults_with(
    main_ast: &mut [Stmt],
    modules: &mut [LoadedModule],
    namer: &dyn Fn(&BaseType) -> Option<String>,
) {
    let default_handles = collect_default_handle_types(main_ast, modules);
    resolve_defaults_in_stmts(main_ast, &default_handles, namer);
    for module in modules.iter_mut() {
        resolve_defaults_in_stmts(&mut module.ast, &default_handles, namer);
    }
}

// ---------------------------------------------------------------------------
// Template collection.
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct TypeTemplate {
    /// Mangled-independent key: last `::` segment of the declared name.
    key: String,
    /// Full declared name (used for `impl` target matching).
    name: String,
    generic_params: Vec<String>,
    generic_defaults: HashMap<String, BaseType>,
    /// `true` for enum templates, `false` for struct/blueprint templates.
    is_enum: bool,
    decl: Decl,
}

#[derive(Clone)]
struct ImplTemplate {
    /// Last `::` segment of the impl target type name.
    target_key: String,
    target_generics: Vec<BaseType>,
    methods: Vec<Decl>,
    handle_block: Vec<Decl>,
    static_block: Vec<Decl>,
}

#[derive(Default)]
struct Templates {
    /// Generic `struct`/`blueprint` templates keyed by last name segment.
    types: HashMap<String, TypeTemplate>,
    /// Generic `enum` templates keyed by last name segment.
    enums: HashMap<String, TypeTemplate>,
    impls: Vec<ImplTemplate>,
}

fn generic_param_names(generics: &[BaseType]) -> Vec<String> {
    generics
        .iter()
        .filter_map(|generic| match generic {
            BaseType::GenericParam(name) => Some(name.clone()),
            _ => None,
        })
        .collect()
}

fn defaults_map(defaults: &[(String, BaseType)]) -> HashMap<String, BaseType> {
    defaults.iter().cloned().collect()
}

fn collect_templates_from_stmts(stmts: &[Stmt], templates: &mut Templates) {
    for stmt in stmts {
        let Stmt::Declaration(decl) = stmt else {
            continue;
        };
        collect_templates_from_decl(decl, templates);
    }
}

fn collect_templates_from_decl(decl: &Decl, templates: &mut Templates) {
    match decl {
        Decl::StructDecl {
            name,
            generics,
            generic_defaults,
            ..
        } if !generics.is_empty() => {
            let key = name.rsplit("::").next().unwrap_or(name).to_string();
            templates.types.insert(
                key.clone(),
                TypeTemplate {
                    key,
                    name: name.clone(),
                    generic_params: generic_param_names(generics),
                    generic_defaults: defaults_map(generic_defaults),
                    is_enum: false,
                    decl: decl.clone(),
                },
            );
        }
        Decl::EnumDecl {
            name,
            generics,
            generic_defaults,
            ..
        } if !generics.is_empty() => {
            let key = name.rsplit("::").next().unwrap_or(name).to_string();
            templates.enums.insert(
                key.clone(),
                TypeTemplate {
                    key,
                    name: name.clone(),
                    generic_params: generic_param_names(generics),
                    generic_defaults: defaults_map(generic_defaults),
                    is_enum: true,
                    decl: decl.clone(),
                },
            );
        }
        Decl::BlueprintDecl {
            name,
            generics,
            generic_defaults,
            definition: BlueprintDef::Explicit(_),
            ..
        } if !generics.is_empty() => {
            let key = name.rsplit("::").next().unwrap_or(name).to_string();
            templates.types.insert(
                key.clone(),
                TypeTemplate {
                    key,
                    name: name.clone(),
                    generic_params: generic_param_names(generics),
                    generic_defaults: defaults_map(generic_defaults),
                    is_enum: false,
                    decl: decl.clone(),
                },
            );
        }
        Decl::ImplDecl {
            target,
            target_generics,
            methods,
            handle_block,
            static_block,
            ..
        } if !target_generics.is_empty() => {
            templates.impls.push(ImplTemplate {
                target_key: target.rsplit("::").next().unwrap_or(target).to_string(),
                target_generics: target_generics.clone(),
                methods: methods.clone(),
                handle_block: handle_block.clone(),
                static_block: static_block.clone(),
            });
        }
        Decl::NamespaceDecl { decls, .. } => {
            for decl in decls {
                collect_templates_from_decl(decl, templates);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Instantiation request scanning.
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct InstRequest {
    name: String,
    args: Vec<BaseType>,
}

impl InstRequest {
    fn key(&self) -> String {
        format!(
            "{}<{}>",
            self.name,
            self.args
                .iter()
                .map(|arg| arg.as_str())
                .collect::<Vec<_>>()
                .join(",")
        )
    }
}

/// Splits `Name<arg1,arg2>` spellings found in identifier positions.
fn note_spelling(name: &str, requests: &mut Vec<InstRequest>) {
    let Some(open) = name.find('<') else {
        return;
    };
    if !name.ends_with('>') {
        return;
    }
    let type_name = name[..open].trim();
    let inner = &name[open + 1..name.len() - 1];
    if type_name.is_empty() || inner.is_empty() {
        return;
    }
    let args = split_top_level_commas(inner);
    if args.is_empty() {
        return;
    }
    let parsed: Vec<BaseType> = args.iter().map(|arg| BaseType::from_str(arg)).collect();
    if parsed.iter().any(|arg| matches!(arg, BaseType::Unknown)) {
        return;
    }
    requests.push(InstRequest {
        name: type_name
            .rsplit("::")
            .next()
            .unwrap_or(type_name)
            .to_string(),
        args: parsed,
    });
}

/// Splits a generic argument list on top-level commas (respecting `<`, `>`,
/// `(`, `)`, `[`, `]` nesting).
fn split_top_level_commas(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for c in inner.chars() {
        match c {
            '(' | '<' | '[' => {
                depth += 1;
                cur.push(c);
            }
            ')' | '>' | ']' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                parts.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_string());
    }
    parts
}

fn note_type(ty: &BaseType, requests: &mut Vec<InstRequest>) {
    match ty {
        BaseType::Struct { name, generics, .. }
        | BaseType::Enum { name, generics, .. }
        | BaseType::Blueprint { name, generics, .. } => {
            if !generics.is_empty() {
                requests.push(InstRequest {
                    name: name.rsplit("::").next().unwrap_or(name).to_string(),
                    args: generics.clone(),
                });
            }
            for generic in generics {
                note_type(generic, requests);
            }
        }
        BaseType::Tuple(fields) => {
            for (_, field_ty) in fields {
                note_type(field_ty, requests);
            }
        }
        BaseType::RawPointer(inner) | BaseType::Address(inner) | BaseType::Type(inner) => {
            note_type(inner, requests)
        }
        BaseType::Array { base_type, .. } => {
            note_array_impl_elem(base_type);
            note_type(base_type, requests);
        }
        BaseType::Generic(ts) => {
            for t in ts {
                note_type(t, requests);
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
                note_type(p, requests);
            }
            note_type(return_type, requests);
        }
        _ => {}
    }
}

fn scan_expr_for_uses(expr: &Expr, requests: &mut Vec<InstRequest>) {
    match expr {
        Expr::Identifier(name) => note_spelling(name, requests),
        Expr::NamespaceAccess {
            namespace,
            property,
            ..
        } => {
            note_spelling(namespace, requests);
            scan_expr_for_uses(property, requests);
        }
        Expr::Instantiate { target, args } => {
            scan_expr_for_uses(target, requests);
            for arg in args {
                scan_expr_for_uses(arg, requests);
            }
        }
        Expr::ArrayAllocate {
            type_node,
            size,
            length,
        } => {
            // `type_node` is the element type for array `new`.
            note_array_impl_elem(type_node);
            note_type(type_node, requests);
            scan_expr_for_uses(size, requests);
            if let Some(length) = length {
                scan_expr_for_uses(length, requests);
            }
        }
        Expr::New { type_node, target } => {
            note_type(type_node, requests);
            scan_expr_for_uses(target, requests);
        }
        Expr::UnaryOp { operand, .. } | Expr::QuestionMark(operand) => {
            scan_expr_for_uses(operand, requests)
        }
        Expr::Spread { operand, .. } => scan_expr_for_uses(operand, requests),
        Expr::Default(Some(inner)) => note_type(inner, requests),
        Expr::Cast {
            expr: inner,
            target_type,
        } => {
            note_type(target_type, requests);
            scan_expr_for_uses(inner, requests);
        }
        Expr::IndexAccess { object, indices } => {
            scan_expr_for_uses(object, requests);
            for index in indices {
                scan_expr_for_uses(index, requests);
            }
        }
        Expr::Call {
            callee,
            generics,
            args,
        } => {
            for generic in generics {
                note_type(generic, requests);
            }
            // `Name<Args>(...)` constructor calls carry the generic
            // arguments on the call; register the type instantiation too.
            if !generics.is_empty()
                && let Some(base) = callee_base_name(callee)
            {
                requests.push(InstRequest {
                    name: base,
                    args: generics.clone(),
                });
            }
            scan_expr_for_uses(callee, requests);
            for arg in args {
                scan_expr_for_uses(arg, requests);
            }
        }
        Expr::MacroCall { callee, args } => {
            scan_expr_for_uses(callee, requests);
            for arg in args {
                scan_expr_for_uses(arg, requests);
            }
        }
        Expr::PropertyAccess { object, .. } => scan_expr_for_uses(object, requests),
        Expr::HandleCall { object, args, .. } => {
            scan_expr_for_uses(object, requests);
            for arg in args {
                scan_expr_for_uses(arg, requests);
            }
        }
        Expr::BinaryOp { left, right, .. } => {
            scan_expr_for_uses(left, requests);
            scan_expr_for_uses(right, requests);
        }
        Expr::PrefixUpdate { right, .. } => scan_expr_for_uses(right, requests),
        Expr::PostfixUpdate { left, .. } => scan_expr_for_uses(left, requests),
        Expr::Lambda {
            params,
            return_type,
            body,
        } => {
            for param in params {
                note_type(&param.type_node, requests);
            }
            if let Some(ret) = return_type {
                note_type(ret, requests);
            }
            scan_stmts_for_uses(body, requests);
        }
        Expr::IfExpr {
            condition,
            then_branch,
            else_branch,
        } => {
            scan_expr_for_uses(condition, requests);
            scan_expr_for_uses(then_branch, requests);
            scan_expr_for_uses(else_branch, requests);
        }
        Expr::BlockExpr {
            statements,
            final_expr,
        } => {
            scan_stmts_for_uses(statements, requests);
            if let Some(final_expr) = final_expr {
                scan_expr_for_uses(final_expr, requests);
            }
        }
        Expr::ObjectLiteral(stmts) | Expr::InPlaceBlock { body: stmts } => {
            scan_stmts_for_uses(stmts, requests)
        }
        Expr::ForeignBlock { chunks, .. } => {
            for chunk in chunks {
                match chunk {
                    ForeignChunk::Interpolation(inner) => scan_expr_for_uses(inner, requests),
                    ForeignChunk::Statements(stmts) => scan_stmts_for_uses(stmts, requests),
                    ForeignChunk::Static(_) => {}
                }
            }
        }
        _ => {}
    }
}

/// Base name of a call callee for `Name<Args>(...)` constructor detection.
fn callee_base_name(callee: &Expr) -> Option<String> {
    match callee {
        Expr::Identifier(name) => Some(name.rsplit("::").next().unwrap_or(name).to_string()),
        Expr::NamespaceAccess { namespace, .. } => Some(
            namespace
                .rsplit("::")
                .next()
                .unwrap_or(namespace)
                .to_string(),
        ),
        _ => None,
    }
}

fn scan_stmts_for_uses(stmts: &[Stmt], requests: &mut Vec<InstRequest>) {
    for stmt in stmts {
        scan_stmt_for_uses(stmt, requests);
    }
}

fn scan_stmt_for_uses(stmt: &Stmt, requests: &mut Vec<InstRequest>) {
    match stmt {
        Stmt::Declaration(decl) => scan_decl_for_uses(decl, requests),
        Stmt::Splice(stmts) | Stmt::Block(stmts) | Stmt::ThisBlock(stmts) => {
            scan_stmts_for_uses(stmts, requests)
        }
        Stmt::CompileValidation { body, args } => {
            scan_stmts_for_uses(body, requests);
            for arg in args {
                scan_expr_for_uses(arg, requests);
            }
        }
        Stmt::CaseStmt { option, set, body } => {
            scan_expr_for_uses(option, requests);
            scan_expr_for_uses(set, requests);
            scan_stmts_for_uses(body, requests);
        }
        Stmt::SwitchStmt {
            condition, cases, ..
        } => {
            scan_expr_for_uses(condition, requests);
            scan_stmts_for_uses(cases, requests);
        }
        Stmt::ReturnStmt(Some(expr)) | Stmt::YieldStmt(Some(expr)) => {
            scan_expr_for_uses(expr, requests)
        }
        Stmt::ForIn {
            item_decl,
            iterable,
            body,
        } => {
            scan_stmt_for_uses(item_decl, requests);
            scan_expr_for_uses(iterable, requests);
            scan_stmts_for_uses(body, requests);
        }
        Stmt::CallStmt(expr) | Stmt::ExpressionStmt(expr) | Stmt::ThrowStmt(expr) => {
            scan_expr_for_uses(expr, requests)
        }
        Stmt::TryCatchStmt { try_block, catches } => {
            scan_stmts_for_uses(try_block, requests);
            for catch in catches {
                if let Some(param_type) = &catch.param_type {
                    note_type(param_type, requests);
                }
                scan_stmts_for_uses(&catch.body, requests);
            }
        }
        Stmt::ReassignStmt { target, value, .. } => {
            scan_expr_for_uses(target, requests);
            scan_expr_for_uses(value, requests);
        }
        Stmt::AddPropertyStmt { value, .. } | Stmt::GotoStmt(value) => {
            scan_expr_for_uses(value, requests)
        }
        Stmt::IfStmt {
            condition,
            then_block,
            else_block,
        } => {
            scan_expr_for_uses(condition, requests);
            scan_stmts_for_uses(then_block, requests);
            if let Some(else_block) = else_block {
                scan_stmts_for_uses(else_block, requests);
            }
        }
        Stmt::LoopStmt { count, body } => {
            if let Some(count) = count {
                scan_expr_for_uses(count, requests);
            }
            match body {
                EitherBlock::Inline(stmts) => scan_stmts_for_uses(stmts, requests),
                EitherBlock::External(expr) => scan_expr_for_uses(expr, requests),
            }
        }
        Stmt::WhileStmt { condition, body } => {
            scan_expr_for_uses(condition, requests);
            match body {
                EitherBlock::Inline(stmts) => scan_stmts_for_uses(stmts, requests),
                EitherBlock::External(expr) => scan_expr_for_uses(expr, requests),
            }
        }
        Stmt::DoWhileStmt { body, condition } => {
            match body {
                EitherBlock::Inline(stmts) => scan_stmts_for_uses(stmts, requests),
                EitherBlock::External(expr) => scan_expr_for_uses(expr, requests),
            }
            scan_expr_for_uses(condition, requests);
        }
        Stmt::ForStmt {
            init,
            condition,
            increment,
            body,
        } => {
            if let Some(init) = init {
                scan_stmt_for_uses(init, requests);
            }
            if let Some(condition) = condition {
                scan_expr_for_uses(condition, requests);
            }
            if let Some(increment) = increment {
                scan_stmt_for_uses(increment, requests);
            }
            match body {
                EitherBlock::Inline(stmts) => scan_stmts_for_uses(stmts, requests),
                EitherBlock::External(expr) => scan_expr_for_uses(expr, requests),
            }
        }
        Stmt::ForInStmt {
            item,
            iterable,
            body,
        } => {
            scan_stmt_for_uses(item, requests);
            scan_expr_for_uses(iterable, requests);
            match body {
                EitherBlock::Inline(stmts) => scan_stmts_for_uses(stmts, requests),
                EitherBlock::External(expr) => scan_expr_for_uses(expr, requests),
            }
        }
        Stmt::DelStmt { target, .. } => scan_expr_for_uses(target, requests),
        Stmt::BreakStmt
        | Stmt::ContinueStmt
        | Stmt::LeaveStmt
        | Stmt::UsingStmt(_)
        | Stmt::ReturnStmt(None)
        | Stmt::YieldStmt(None) => {}
    }
}

fn scan_decl_for_uses(decl: &Decl, requests: &mut Vec<InstRequest>) {
    match decl {
        Decl::VarDecl {
            type_node, value, ..
        } => {
            note_type(type_node, requests);
            scan_expr_for_uses(value, requests);
        }
        Decl::ArrayDecl {
            type_node,
            length,
            value,
            ..
        } => {
            // `type_node` is the element type; the decl itself is an array.
            note_array_impl_elem(type_node);
            note_type(type_node, requests);
            scan_expr_for_uses(length, requests);
            scan_expr_for_uses(value, requests);
        }
        Decl::DestructureDecl {
            type_node,
            assignments,
            ..
        } => {
            note_type(type_node, requests);
            for (_, explicit, value) in assignments {
                if let Some(explicit) = explicit {
                    note_type(explicit, requests);
                }
                scan_expr_for_uses(value, requests);
            }
        }
        Decl::ObjectDestructureDecl { fields, rhs, .. } => {
            for (field_type, _) in fields {
                note_type(field_type, requests);
            }
            scan_expr_for_uses(rhs, requests);
        }
        Decl::BlockDecl {
            return_type,
            statements,
            ..
        } => {
            if let Some(ret) = return_type {
                note_type(ret, requests);
            }
            scan_stmts_for_uses(statements, requests);
        }
        Decl::FnDecl {
            params,
            return_type,
            body,
            labels,
            handle_block,
            ..
        } => {
            for param in params {
                note_type(&param.type_node, requests);
                if let Some(default) = &param.default_value {
                    scan_expr_for_uses(default, requests);
                }
            }
            note_type(return_type, requests);
            scan_stmts_for_uses(body, requests);
            for label in labels {
                scan_decl_for_uses(label, requests);
            }
            for decl in handle_block {
                scan_decl_for_uses(decl, requests);
            }
        }
        Decl::LabelDecl { body, .. } => scan_stmts_for_uses(body, requests),
        Decl::NamespaceDecl { decls, .. } => {
            for decl in decls {
                scan_decl_for_uses(decl, requests);
            }
        }
        Decl::ImplDecl {
            target,
            target_generics,
            methods,
            handle_block,
            static_block,
            ..
        } => {
            note_spelling(target, requests);
            for generic in target_generics {
                note_type(generic, requests);
            }
            for decl in methods.iter().chain(handle_block).chain(static_block) {
                scan_decl_for_uses(decl, requests);
            }
        }
        Decl::StructDecl {
            generics,
            generic_defaults,
            public_block,
            private_block,
            protected_block,
            layout_fields,
            handle_block,
            static_block,
            ..
        } => {
            for generic in generics {
                note_type(generic, requests);
            }
            for (_, default) in generic_defaults {
                note_type(default, requests);
            }
            for decl in public_block
                .iter()
                .chain(private_block)
                .chain(protected_block)
                .chain(layout_fields)
                .chain(handle_block)
                .chain(static_block)
            {
                scan_decl_for_uses(decl, requests);
            }
        }
        Decl::EnumDecl {
            generics,
            generic_defaults,
            variants,
            handle_block,
            ..
        } => {
            for generic in generics {
                note_type(generic, requests);
            }
            for (_, default) in generic_defaults {
                note_type(default, requests);
            }
            for variant in variants {
                match &variant.payload {
                    EnumVariantPayload::Tuple(types) => {
                        for ty in types {
                            note_type(ty, requests);
                        }
                    }
                    EnumVariantPayload::Struct(fields) => {
                        for field in fields {
                            note_type(&field.type_node, requests);
                        }
                    }
                    EnumVariantPayload::None => {}
                }
                if let Some(discriminant) = &variant.discriminant {
                    scan_expr_for_uses(discriminant, requests);
                }
            }
            for decl in handle_block {
                scan_decl_for_uses(decl, requests);
            }
        }
        Decl::BlueprintDecl {
            generics,
            generic_defaults,
            definition,
            ..
        } => {
            for generic in generics {
                note_type(generic, requests);
            }
            for (_, default) in generic_defaults {
                note_type(default, requests);
            }
            if let BlueprintDef::Explicit(fields) = definition {
                for field in fields {
                    note_type(&field.type_node, requests);
                    if let Some(default) = &field.default_value {
                        scan_expr_for_uses(default, requests);
                    }
                }
            }
        }
        Decl::ExternFnDecl {
            params,
            return_type,
            ..
        } => {
            for param in params {
                note_type(&param.type_node, requests);
            }
            note_type(return_type, requests);
        }
        Decl::ExternBlockDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
            for decl in decls {
                scan_decl_for_uses(decl, requests);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Instantiation.
// ---------------------------------------------------------------------------

/// Fills in defaulted generic arguments and builds the parameter->type
/// substitution map (ported from the C99 backend).
fn resolve_generic_args(
    template_name: &str,
    generic_params: &[String],
    generic_defaults: &HashMap<String, BaseType>,
    provided_args: &[BaseType],
) -> Result<(Vec<BaseType>, HashMap<String, BaseType>), String> {
    let mut concrete_args = provided_args.to_vec();
    let mut substitutions = HashMap::new();
    for (index, param) in generic_params.iter().enumerate() {
        if index >= concrete_args.len() {
            let Some(default) = generic_defaults.get(param) else {
                return Err(format!(
                    "generic type `{}` requires a type argument for `{}`",
                    template_name, param
                ));
            };
            concrete_args.push(default.substitute_generics(&substitutions));
        }
        substitutions.insert(param.clone(), concrete_args[index].clone());
        if let Some(stripped) = param.strip_prefix("...") {
            substitutions.insert(stripped.to_string(), concrete_args[index].clone());
        }
    }
    if concrete_args.len() != generic_params.len() {
        return Err(format!(
            "generic type `{}` expects {} type arguments, got {}",
            template_name,
            generic_params.len(),
            concrete_args.len()
        ));
    }
    Ok((concrete_args, substitutions))
}

/// Collects `fn` declarations from a struct/enum body block (recursing into
/// namespace blocks) for monomorphized method lowering.
fn collect_method_decls(decls: &[Decl], out: &mut Vec<Decl>) {
    for decl in decls {
        match decl {
            Decl::FnDecl { .. } => out.push(decl.clone()),
            Decl::NamespaceDecl { decls, .. } => collect_method_decls(decls, out),
            _ => {}
        }
    }
}

fn collect_method_decls_vec(decls: &[Decl]) -> Vec<Decl> {
    let mut out = Vec::new();
    collect_method_decls(decls, &mut out);
    out
}

/// Removes `fn` declarations (and namespaces that only hold them) from a
/// struct body block, keeping field declarations.
fn strip_method_decls(decls: &mut Vec<Decl>) {
    decls.retain(|decl| !matches!(decl, Decl::FnDecl { .. }));
    for decl in decls.iter_mut() {
        if let Decl::NamespaceDecl { decls: inner, .. } = decl {
            strip_method_decls(inner);
        }
    }
}

/// Which `ImplDecl` bucket a collected method belongs to. Backends rely on
/// the split: C++ synthesizes operator overloads and `fastlang_handle_*`
/// members only for `handle_block` declarations.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MethodBucket {
    Methods,
    HandleBlock,
    StaticBlock,
}

/// Builds the monomorphized method lists for `template_name` instantiated
/// with `concrete_args`: methods declared in the type body plus every
/// matching `impl Name<P...>` template. Returns
/// `(methods, handle_block, static_block)` preserving each declaration's
/// origin bucket.
fn collect_mono_methods(
    template: Option<&TypeTemplate>,
    template_name: &str,
    concrete_args: &[BaseType],
    substitutions: &HashMap<String, BaseType>,
    impls: &[ImplTemplate],
) -> (Vec<Decl>, Vec<Decl>, Vec<Decl>) {
    let mut method_decls: Vec<(Decl, HashMap<String, BaseType>, MethodBucket)> = Vec::new();
    if let Some(template) = template {
        if let Decl::StructDecl {
            public_block,
            private_block,
            protected_block,
            handle_block,
            static_block,
            ..
        } = &template.decl
        {
            for block in [public_block, private_block, protected_block] {
                for decl in collect_method_decls_vec(block) {
                    method_decls.push((decl, substitutions.clone(), MethodBucket::Methods));
                }
            }
            for decl in collect_method_decls_vec(handle_block) {
                method_decls.push((decl, substitutions.clone(), MethodBucket::HandleBlock));
            }
            for decl in collect_method_decls_vec(static_block) {
                method_decls.push((decl, substitutions.clone(), MethodBucket::StaticBlock));
            }
        } else if let Decl::EnumDecl { handle_block, .. } = &template.decl {
            for decl in collect_method_decls_vec(handle_block) {
                method_decls.push((decl, substitutions.clone(), MethodBucket::HandleBlock));
            }
        }
    }
    for impl_template in impls {
        if impl_template.target_key != template_name {
            continue;
        }
        let mut impl_substitutions = substitutions.clone();
        let mut applies = true;
        for (index, target_generic) in impl_template.target_generics.iter().enumerate() {
            let Some(concrete) = concrete_args.get(index) else {
                break;
            };
            match target_generic {
                BaseType::GenericParam(param) => {
                    impl_substitutions.insert(param.clone(), concrete.clone());
                    if let Some(stripped) = param.strip_prefix("...") {
                        impl_substitutions.insert(stripped.to_string(), concrete.clone());
                    }
                }
                other => {
                    let bound = other.substitute_generics(&impl_substitutions);
                    if bound.as_str() != concrete.as_str() {
                        applies = false;
                        break;
                    }
                }
            }
        }
        if !applies {
            continue;
        }
        for (decls, bucket) in [
            (&impl_template.methods, MethodBucket::Methods),
            (&impl_template.handle_block, MethodBucket::HandleBlock),
            (&impl_template.static_block, MethodBucket::StaticBlock),
        ] {
            method_decls.extend(
                decls
                    .iter()
                    .cloned()
                    .map(|decl| (decl, impl_substitutions.clone(), bucket)),
            );
        }
    }

    // Substitute and deduplicate by method name (first definition wins,
    // matching the previous backend behavior).
    let mut seen = HashSet::new();
    let mut methods = Vec::new();
    let mut handle_block = Vec::new();
    let mut static_block = Vec::new();
    for (mut decl, map, bucket) in method_decls {
        let name = match &decl {
            Decl::FnDecl {
                name,
                is_prototype,
                generics,
                ..
            } if !*is_prototype && generics.is_empty() => name.clone(),
            _ => continue,
        };
        if !seen.insert(name) {
            continue;
        }
        subst_decl(&mut decl, &map);
        match bucket {
            MethodBucket::Methods => methods.push(decl),
            MethodBucket::HandleBlock => handle_block.push(decl),
            MethodBucket::StaticBlock => static_block.push(decl),
        }
    }
    (methods, handle_block, static_block)
}

/// Returns true when `name` looks like a generic type parameter rather than
/// a concrete type name (single uppercase letter, or `.`/`...` prefixed
/// variadic parameter spellings).
pub fn looks_like_generic_param_name(name: &str) -> bool {
    let trimmed = name.trim_start_matches('.');
    trimmed.len() == 1 && trimmed.chars().next().is_some_and(|c| c.is_uppercase())
}

/// Returns true when `ty` is or contains a `GenericParam` anywhere
/// (including nested generic arguments). Bare named types whose name looks
/// like a generic parameter (`T`, `.T`, ...) also count, since the parser
/// represents them as `Blueprint { name: "T" }` rather than `GenericParam`.
pub fn type_mentions_generic_param(ty: &BaseType) -> bool {
    match ty {
        BaseType::GenericParam(_) => true,
        BaseType::Type(inner) | BaseType::RawPointer(inner) | BaseType::Address(inner) => {
            type_mentions_generic_param(inner)
        }
        BaseType::Array { base_type, .. } => type_mentions_generic_param(base_type),
        BaseType::Struct { name, generics, .. }
        | BaseType::Enum { name, generics, .. }
        | BaseType::Blueprint { name, generics, .. } => {
            looks_like_generic_param_name(name) && generics.is_empty()
                || generics.iter().any(type_mentions_generic_param)
        }
        BaseType::Tuple(fields) => fields.iter().any(|(_, f)| type_mentions_generic_param(f)),
        BaseType::Generic(ts) => ts.iter().any(type_mentions_generic_param),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Generic function monomorphization.
// ---------------------------------------------------------------------------
//
// Standalone generic `fn` declarations (`fn f<T>(...)`) cannot be emitted by
// the C99 backend (it only expands the `fn f<...T>(pack)` variadic-template
// shape). This pass specializes every *called* generic function into a
// concrete `Decl::FnDecl` named `__fl_fn_<path>__<args>`, inserted into the
// same module AST (and namespace nesting) as its template so ordinary
// prototype/header/call-edge machinery applies unchanged. Call sites are
// rewritten to the mangled name with explicit generics cleared, so both
// `id(5)` (inferred) and `id<int32>(5)` (explicit) lower identically.

/// A standalone generic `fn` template eligible for compile-time
/// specialization. `...T` variadic packs and variadic *parameters* are left
/// to the C99 backend's existing instance machinery.
#[derive(Clone)]
struct FnTemplate {
    /// `::` joined module path + namespace segments + fn name.
    path: String,
    /// Last `::` segment of `path`.
    key: String,
    /// `None` = main_ast, `Some(i)` = modules[i].
    home: Option<usize>,
    /// Namespace declaration names from the home AST root to the fn.
    ns_path: Vec<String>,
    generic_params: Vec<String>,
    generic_defaults: HashMap<String, BaseType>,
    params: Vec<Param>,
    return_type: BaseType,
    decl: Decl,
}

/// Collects generic `fn` templates from one AST. `module_path` is the
/// `::`-joined module name (`""` for the main file); `ns_path` tracks
/// enclosing `namespace` declarations.
fn collect_fn_templates_from_stmts(
    stmts: &[Stmt],
    home: Option<usize>,
    module_path: &str,
    ns_path: &mut Vec<String>,
    out: &mut Vec<FnTemplate>,
    non_generic_names: &mut HashSet<String>,
) {
    for stmt in stmts {
        let Stmt::Declaration(decl) = stmt else {
            continue;
        };
        collect_fn_templates_from_decl(decl, home, module_path, ns_path, out, non_generic_names);
    }
}

fn collect_fn_templates_from_decl(
    decl: &Decl,
    home: Option<usize>,
    module_path: &str,
    ns_path: &mut Vec<String>,
    out: &mut Vec<FnTemplate>,
    non_generic_names: &mut HashSet<String>,
) {
    match decl {
        Decl::FnDecl {
            name,
            generics,
            generic_defaults,
            params,
            return_type,
            is_prototype,
            is_abstract,
            ..
        } => {
            let key = name.rsplit("::").next().unwrap_or(name).to_string();
            if generics.is_empty() {
                non_generic_names.insert(key);
                return;
            }
            if *is_prototype
                || *is_abstract
                || name.starts_with("@compile::")
                || name.starts_with('$')
                || params.iter().any(|p| p.is_variadic)
                || generics.iter().any(|g| g.as_str().contains("..."))
            {
                return;
            }
            let mut path = String::new();
            if !module_path.is_empty() {
                path.push_str(module_path);
                path.push_str("::");
            }
            for ns in ns_path.iter() {
                path.push_str(ns);
                path.push_str("::");
            }
            path.push_str(&key);
            out.push(FnTemplate {
                path: path.clone(),
                key,
                home,
                ns_path: ns_path.clone(),
                generic_params: generic_param_names(generics),
                generic_defaults: defaults_map(generic_defaults),
                params: params.clone(),
                return_type: return_type.clone(),
                decl: decl.clone(),
            });
        }
        Decl::NamespaceDecl { name, decls, .. } => {
            ns_path.push(name.clone());
            for decl in decls {
                collect_fn_templates_from_decl(
                    decl,
                    home,
                    module_path,
                    ns_path,
                    out,
                    non_generic_names,
                );
            }
            ns_path.pop();
        }
        _ => {}
    }
}

/// `::`-joined call path for a callee expression (`a::b::f`, `f`).
fn fn_call_path(callee: &Expr) -> Option<String> {
    match callee {
        Expr::Identifier(name) => Some(name.clone()),
        Expr::NamespaceAccess {
            namespace,
            property,
        } => {
            if let Expr::Identifier(prop) = property.as_ref() {
                Some(format!("{}::{}", namespace, prop))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Read-only context for generic-fn call resolution and type inference.
struct FnMonoCx {
    templates: Vec<FnTemplate>,
    /// Last-segment names of non-generic functions (shadow guard).
    non_generic: HashSet<String>,
    /// Last-segment names of generic *type* templates (ctor guard).
    type_keys: HashSet<String>,
    /// Struct/blueprint name -> field name -> field type.
    struct_fields: HashMap<String, HashMap<String, BaseType>>,
    /// Function base name -> (param count, return type) for non-generic and
    /// already-specialized functions.
    fn_returns: HashMap<String, Vec<(usize, BaseType)>>,
    /// Function base name -> parameter type lists for non-generic
    /// functions, used to decide whether a concrete overload shadows a
    /// same-named generic template for a given call.
    fn_sigs: HashMap<String, Vec<Vec<BaseType>>>,
}

/// Loose argument/parameter compatibility for the concrete-overload shadow
/// check: exact type equality, an unconstrained parameter type, or two
/// numeric types (C++-style arithmetic conversions).
fn mono_shadow_type_compatible(param: &BaseType, arg: &BaseType) -> bool {
    if param == arg {
        return true;
    }
    match param {
        BaseType::Unknown | BaseType::Auto | BaseType::Type(_) => true,
        _ => param.is_numeric() && arg.is_numeric(),
    }
}

/// True when a non-generic overload with `path`'s name accepts the call's
/// argument types — in which case it shadows the generic template
/// (`describe_val(555)` binds `describe_val(int32)`, while
/// `describe_val("s")` still reaches `describe_val<T>`).
fn non_generic_sig_matches(cx: &FnMonoCx, path: &str, arg_types: &[Option<BaseType>]) -> bool {
    let key = path.rsplit("::").next().unwrap_or(path);
    let Some(sigs) = cx.fn_sigs.get(key) else {
        return true;
    };
    sigs.iter().any(|sig| {
        sig.len() == arg_types.len()
            && sig.iter().zip(arg_types.iter()).all(|(param, arg)| {
                arg.as_ref()
                    .is_none_or(|arg| mono_shadow_type_compatible(param, arg))
            })
    })
}

/// Resolves which template a call path refers to: exact path, then path
/// suffix (`math::pow` -> `std::math::pow`), then bare key when unambiguous.
fn find_fn_template(
    cx: &FnMonoCx,
    path: &str,
    arg_types: &[Option<BaseType>],
) -> Option<usize> {
    // A non-generic function with the same name shadows the generic
    // template only when its signature accepts the call's arguments.
    if cx.non_generic.contains(path) && non_generic_sig_matches(cx, path, arg_types) {
        return None;
    }
    for (i, template) in cx.templates.iter().enumerate() {
        if template.path == path {
            return Some(i);
        }
    }
    if path.contains("::") {
        for (i, template) in cx.templates.iter().enumerate() {
            if template.path.ends_with(&format!("::{}", path)) {
                return Some(i);
            }
        }
        return None;
    }
    // Bare name: the non-generic shadow guard already ran above.
    let mut found = None;
    for (i, template) in cx.templates.iter().enumerate() {
        if template.key == path {
            if found.is_some() {
                // Ambiguous bare name across modules; keep the first
                // (main-AST templates are collected first).
                return found;
            }
            found = Some(i);
        }
    }
    found
}

/// Binds generic parameters by matching a parameter type pattern against a
/// concrete argument type.
fn infer_pat_bindings(
    pat: &BaseType,
    act: &BaseType,
    params: &HashSet<String>,
    out: &mut HashMap<String, BaseType>,
) {
    match pat {
        BaseType::GenericParam(name) => {
            let name = name.trim_start_matches('.').to_string();
            out.entry(name).or_insert_with(|| act.clone());
        }
        BaseType::Blueprint { name, generics, .. }
            if generics.is_empty() && params.contains(name) =>
        {
            out.entry(name.clone()).or_insert_with(|| act.clone());
        }
        BaseType::Struct {
            name: pname,
            generics: pgen,
            ..
        }
        | BaseType::Enum {
            name: pname,
            generics: pgen,
            ..
        }
        | BaseType::Blueprint {
            name: pname,
            generics: pgen,
            ..
        } => {
            let (aname, agen) = match act {
                BaseType::Struct { name, generics, .. }
                | BaseType::Enum { name, generics, .. }
                | BaseType::Blueprint { name, generics, .. } => {
                    (name.as_str(), generics.as_slice())
                }
                _ => ("", &[][..]),
            };
            if pname == aname {
                for (p, a) in pgen.iter().zip(agen.iter()) {
                    infer_pat_bindings(p, a, params, out);
                }
            }
        }
        BaseType::Array { base_type: pb, .. } => {
            if let BaseType::Array { base_type: ab, .. } = act {
                infer_pat_bindings(pb, ab, params, out);
            }
        }
        BaseType::RawPointer(pi) | BaseType::Address(pi) | BaseType::Type(pi) => {
            let inner = match act {
                BaseType::RawPointer(ai) | BaseType::Address(ai) | BaseType::Type(ai) => {
                    ai.as_ref()
                }
                other => other,
            };
            infer_pat_bindings(pi, inner, params, out);
        }
        BaseType::Tuple(pfields) => {
            if let BaseType::Tuple(afields) = act {
                for ((_, pt), (_, at)) in pfields.iter().zip(afields.iter()) {
                    infer_pat_bindings(pt, at, params, out);
                }
            }
        }
        _ => {}
    }
}

/// A resolved generic-function instantiation.
struct FnInst {
    /// Index into `FnMonoCx::templates`.
    template: usize,
    /// Concrete arguments aligned with `generic_params`.
    args: Vec<BaseType>,
    substitutions: HashMap<String, BaseType>,
    /// Dedupe key (`template|args`).
    key: String,
    /// Mangled decl name (`__fl_fn_...`).
    mangled: String,
}

/// Resolves a call to a generic fn template into concrete type arguments:
/// explicit call generics first, then inference from argument types, then
/// declared generic defaults. Returns `None` when any parameter stays
/// unbound or non-concrete.
fn resolve_fn_inst(
    cx: &FnMonoCx,
    template_idx: usize,
    call_generics: &[BaseType],
    arg_types: &[Option<BaseType>],
    name_for: &dyn Fn(&str) -> String,
) -> Option<FnInst> {
    let template = &cx.templates[template_idx];
    let param_set: HashSet<String> = template.generic_params.iter().cloned().collect();
    let mut resolved: HashMap<String, BaseType> = HashMap::new();
    for (i, g) in call_generics.iter().enumerate() {
        if let Some(param) = template.generic_params.get(i) {
            resolved.insert(param.clone(), g.clone());
        }
    }
    for (i, param) in template.params.iter().enumerate() {
        if let Some(Some(arg_ty)) = arg_types.get(i) {
            infer_pat_bindings(&param.type_node, arg_ty, &param_set, &mut resolved);
        }
    }
    for param in &template.generic_params {
        if !resolved.contains_key(param)
            && let Some(default) = template.generic_defaults.get(param)
        {
            resolved.insert(param.clone(), default.clone());
        }
    }
    let mut args = Vec::with_capacity(template.generic_params.len());
    for param in &template.generic_params {
        let arg = resolved.get(param)?.clone();
        if type_mentions_generic_param(&arg) {
            return None;
        }
        args.push(arg);
    }
    let key = format!(
        "{}|{}",
        template_idx,
        args.iter()
            .map(|a| a.as_str())
            .collect::<Vec<_>>()
            .join(",")
    );
    Some(FnInst {
        template: template_idx,
        substitutions: resolved,
        mangled: name_for(&key),
        args,
        key,
    })
}

/// Best-effort expression type for generic inference. Mirrors the C99
/// backend's `expr_type` for the cases that matter at call sites; returns
/// `None` whenever the type cannot be proven concrete.
fn mono_expr_type(expr: &Expr, env: &HashMap<String, BaseType>, cx: &FnMonoCx) -> Option<BaseType> {
    match expr {
        Expr::LiteralInt(_) => Some(BaseType::Int(Size::S32)),
        Expr::LiteralUInt(_) => Some(BaseType::UInt(Size::S32)),
        Expr::LiteralFloat(_) => Some(BaseType::Float(Size::S64)),
        Expr::LiteralString(_) | Expr::LiteralUString(_) => Some(BaseType::Str),
        Expr::LiteralBool(_) => Some(BaseType::Bool),
        Expr::LiteralChar(_) => Some(BaseType::Char),
        Expr::LiteralUChar(_) => Some(BaseType::UChar),
        Expr::Identifier(name) => env.get(name).cloned(),
        Expr::Cast { target_type, .. } => Some(target_type.clone()),
        Expr::UnaryOp { operator, operand } => match operator.as_str() {
            "!" => Some(BaseType::Bool),
            "*" => match mono_expr_type(operand, env, cx) {
                Some(BaseType::RawPointer(inner) | BaseType::Address(inner)) => Some(*inner),
                other => other,
            },
            _ => mono_expr_type(operand, env, cx),
        },
        Expr::QuestionMark(operand) => mono_expr_type(operand, env, cx),
        Expr::Spread { operand, .. } => mono_expr_type(operand, env, cx),
        Expr::BinaryOp {
            operator,
            left,
            right,
            ..
        } => {
            if matches!(
                operator.as_str(),
                "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||"
            ) {
                return Some(BaseType::Bool);
            }
            let lt = mono_expr_type(left, env, cx);
            let rt = mono_expr_type(right, env, cx);
            let numeric = |t: &Option<BaseType>| t.as_ref().is_some_and(BaseType::is_numeric);
            if lt.as_ref().is_some_and(BaseType::is_string)
                || rt.as_ref().is_some_and(BaseType::is_string)
            {
                return Some(BaseType::Str);
            }
            if lt.as_ref().is_some_and(BaseType::is_float)
                || rt.as_ref().is_some_and(BaseType::is_float)
            {
                return Some(BaseType::Float(Size::S64));
            }
            if numeric(&lt) && numeric(&rt) {
                let wide = lt.iter().chain(rt.iter()).any(|t| {
                    matches!(
                        t,
                        BaseType::Int(Size::S64)
                            | BaseType::UInt(Size::S64)
                            | BaseType::ISize
                            | BaseType::USize
                    )
                });
                return Some(if wide {
                    BaseType::Int(Size::S64)
                } else {
                    BaseType::Int(Size::S32)
                });
            }
            lt.or(rt)
        }
        Expr::Call {
            callee,
            generics,
            args,
            ..
        } => {
            let path = fn_call_path(callee)?;
            let arg_types: Vec<Option<BaseType>> =
                args.iter().map(|a| mono_expr_type(a, env, cx)).collect();
            if let Some(tidx) = find_fn_template(cx, &path, &arg_types) {
                // Skip generic *type* constructors (`Box<int32>(...)`).
                let base = path.rsplit("::").next().unwrap_or(&path);
                if !generics.is_empty() && cx.type_keys.contains(base) {
                    return None;
                }
                let name_for = |_key: &str| String::new();
                let inst = resolve_fn_inst(cx, tidx, generics, &arg_types, &name_for)?;
                return Some(
                    cx.templates[tidx]
                        .return_type
                        .clone()
                        .substitute_generics(&inst.substitutions),
                );
            }
            let key = path.rsplit("::").next().unwrap_or(&path).to_string();
            let candidates = cx.fn_returns.get(&key)?;
            let mut best: Option<&BaseType> = None;
            for (count, ret) in candidates {
                if *count == args.len() {
                    best = Some(ret);
                    break;
                }
                if best.is_none() {
                    best = Some(ret);
                }
            }
            best.cloned()
        }
        Expr::PropertyAccess { object, property } => {
            let obj_ty = mono_expr_type(object, env, cx)?;
            let name = match &obj_ty {
                BaseType::Struct { name, generics, .. }
                | BaseType::Enum { name, generics, .. }
                | BaseType::Blueprint { name, generics, .. } => {
                    if generics.is_empty() {
                        name.clone()
                    } else {
                        lookup_generic_type_alias(name, generics)
                            .unwrap_or_else(|| name.rsplit("::").next().unwrap_or(name).to_string())
                    }
                }
                _ => return None,
            };
            let fields = cx.struct_fields.get(&name)?;
            if property == "ptr" || property == "counter" {
                // Pointer-wrapper fields collapse to the pointee in C99.
                return fields.get(property).cloned();
            }
            fields.get(property.as_str()).cloned()
        }
        Expr::IndexAccess { object, .. } => match mono_expr_type(object, env, cx)? {
            BaseType::Array { base_type, .. } => Some(*base_type),
            other => Some(other),
        },
        Expr::Instantiate { target, args } => {
            if let Expr::Identifier(name) = &**target {
                let generics: Vec<BaseType> = args
                    .iter()
                    .filter_map(|a| match a {
                        Expr::Identifier(n) => Some(BaseType::from_str(n)),
                        _ => None,
                    })
                    .collect();
                if generics.is_empty() {
                    return Some(BaseType::Struct {
                        name: name.clone(),
                        fields: Box::default(),
                        methods: Box::default(),
                        generics: Vec::new(),
                    });
                }
                let resolved =
                    lookup_generic_type_alias(name, &generics).unwrap_or_else(|| name.clone());
                return Some(BaseType::Struct {
                    name: resolved,
                    fields: Box::default(),
                    methods: Box::default(),
                    generics,
                });
            }
            None
        }
        Expr::New { type_node, .. } => Some(BaseType::RawPointer(Box::new(type_node.clone()))),
        Expr::IfExpr {
            then_branch,
            else_branch,
            ..
        } => mono_expr_type(then_branch, env, cx).or_else(|| mono_expr_type(else_branch, env, cx)),
        Expr::BlockExpr { final_expr, .. } => {
            final_expr.as_ref().and_then(|e| mono_expr_type(e, env, cx))
        }
        _ => None,
    }
}

/// Inserts `decl` into `decls`, descending through `ns_path` namespace
/// declarations so the specialized fn lands in the template's namespace.
fn push_fn_decl_at(ns_path: &[String], decls: &mut Vec<Decl>, decl: Decl) {
    if ns_path.is_empty() {
        decls.push(decl);
        return;
    }
    for d in decls.iter_mut() {
        if let Decl::NamespaceDecl {
            name, decls: inner, ..
        } = d
            && name == &ns_path[0]
        {
            push_fn_decl_at(&ns_path[1..], inner, decl);
            return;
        }
    }
    // Namespace not found (should not happen); append at this level.
    decls.push(decl);
}

/// `Stmt`-level wrapper for `push_fn_decl_at` used for top-level ASTs.
fn push_fn_decl_into_ast(ns_path: &[String], ast: &mut Vec<Stmt>, decl: Decl) {
    if ns_path.is_empty() {
        ast.push(Stmt::Declaration(decl));
        return;
    }
    for stmt in ast.iter_mut() {
        if let Stmt::Declaration(Decl::NamespaceDecl { name, decls, .. }) = stmt
            && name == &ns_path[0]
        {
            push_fn_decl_at(&ns_path[1..], decls, decl);
            return;
        }
    }
    ast.push(Stmt::Declaration(decl));
}

/// Rebuilds `struct_fields` and `fn_returns` from the current ASTs
/// (including already-appended monomorphized declarations).
fn rebuild_fn_mono_tables(cx: &mut FnMonoCx, main_ast: &[Stmt], modules: &[LoadedModule]) {
    cx.struct_fields.clear();
    cx.fn_returns.clear();
    cx.fn_sigs.clear();
    // Closure borrow workaround: run in two passes.
    fn walk_stmts(
        stmts: &[Stmt],
        fields: &mut HashMap<String, HashMap<String, BaseType>>,
        fns: &mut HashMap<String, Vec<(usize, BaseType)>>,
        sigs: &mut HashMap<String, Vec<Vec<BaseType>>>,
    ) {
        for stmt in stmts {
            if let Stmt::Declaration(decl) = stmt {
                walk_decl(decl, fields, fns, sigs);
            }
        }
    }
    fn walk_decl(
        decl: &Decl,
        fields: &mut HashMap<String, HashMap<String, BaseType>>,
        fns: &mut HashMap<String, Vec<(usize, BaseType)>>,
        sigs: &mut HashMap<String, Vec<Vec<BaseType>>>,
    ) {
        match decl {
            Decl::StructDecl {
                name,
                public_block,
                private_block,
                protected_block,
                layout_fields,
                handle_block,
                static_block,
                ..
            } => {
                let entry = fields.entry(name.clone()).or_default();
                for block in [public_block, private_block, protected_block, layout_fields] {
                    for d in block {
                        if let Decl::VarDecl {
                            name: fname,
                            type_node,
                            ..
                        } = d
                        {
                            entry.insert(fname.clone(), type_node.clone());
                        }
                    }
                }
                for d in handle_block.iter().chain(static_block) {
                    walk_decl(d, fields, fns, sigs);
                }
                for block in [public_block, private_block, protected_block] {
                    for d in block {
                        if matches!(d, Decl::FnDecl { .. }) {
                            walk_decl(d, fields, fns, sigs);
                        }
                    }
                }
            }
            Decl::BlueprintDecl {
                name,
                definition: BlueprintDef::Explicit(fields_def),
                ..
            } => {
                let entry = fields.entry(name.clone()).or_default();
                for f in fields_def {
                    entry.insert(f.name.clone(), f.type_node.clone());
                }
            }
            Decl::NamespaceDecl { decls, .. } => {
                for d in decls {
                    walk_decl(d, fields, fns, sigs);
                }
            }
            Decl::FnDecl {
                name,
                generics,
                params,
                return_type,
                is_prototype,
                ..
            } => {
                if !generics.is_empty() || *is_prototype {
                    return;
                }
                let key = name.rsplit("::").next().unwrap_or(name).to_string();
                fns.entry(key.clone())
                    .or_default()
                    .push((params.len(), return_type.clone()));
                sigs.entry(key).or_default().push(
                    params.iter().map(|p| p.type_node.clone()).collect(),
                );
            }
            Decl::ImplDecl {
                methods,
                handle_block,
                static_block,
                ..
            } => {
                for d in methods.iter().chain(handle_block).chain(static_block) {
                    walk_decl(d, fields, fns, sigs);
                }
            }
            Decl::BlockDecl { statements, .. }
            | Decl::LabelDecl {
                body: statements, ..
            } => {
                walk_stmts(statements, fields, fns, sigs);
            }
            _ => {}
        }
    }
    let mut fields = std::mem::take(&mut cx.struct_fields);
    let mut fns = std::mem::take(&mut cx.fn_returns);
    let mut sigs = std::mem::take(&mut cx.fn_sigs);
    walk_stmts(main_ast, &mut fields, &mut fns, &mut sigs);
    for module in modules {
        walk_stmts(&module.ast, &mut fields, &mut fns, &mut sigs);
    }
    cx.struct_fields = fields;
    cx.fn_returns = fns;
    cx.fn_sigs = sigs;
}

/// Builds the mangled `__fl_fn_*` name for an instantiation, deduplicated
/// through `used_c_names`.
fn mono_fn_mangled_name(
    template: &FnTemplate,
    args: &[BaseType],
    used_c_names: &mut HashSet<String>,
) -> String {
    let path_part: String = template
        .path
        .split("::")
        .map(sanitize_mono_spelling)
        .collect::<Vec<_>>()
        .join("_");
    let args_part: String = args
        .iter()
        .map(|a| sanitize_mono_spelling(&a.as_str()))
        .collect::<Vec<_>>()
        .join("__");
    let base = if args_part.is_empty() {
        format!("__fl_fn_{}", path_part)
    } else {
        format!("__fl_fn_{}__{}", path_part, args_part)
    };
    if used_c_names.insert(base.clone()) {
        return base;
    }
    let mut i = 2;
    loop {
        let candidate = format!("{}_{}", base, i);
        if used_c_names.insert(candidate.clone()) {
            return candidate;
        }
        i += 1;
    }
}

/// Specializes one resolved instantiation into a concrete `FnDecl` appended
/// to the template's home AST.
fn emit_fn_instantiation(
    cx: &FnMonoCx,
    inst: &FnInst,
    main_ast: &mut Vec<Stmt>,
    modules: &mut [LoadedModule],
) {
    let template = &cx.templates[inst.template];
    let mut decl = template.decl.clone();
    if let Decl::FnDecl {
        name,
        generics,
        generic_defaults,
        visibility,
        extern_name,
        ..
    } = &mut decl
    {
        *name = inst.mangled.clone();
        generics.clear();
        generic_defaults.clear();
        *visibility = Visibility::Public;
        *extern_name = None;
    }
    subst_decl(&mut decl, &inst.substitutions);
    match template.home {
        None => push_fn_decl_into_ast(&template.ns_path, main_ast, decl),
        Some(i) => push_fn_decl_into_ast(&template.ns_path, &mut modules[i].ast, decl),
    }
}

/// Runs generic-function monomorphization over `main_ast` and `modules`:
/// discovers calls to generic `fn` templates, specializes each unique
/// instantiation into the template's home AST, and rewrites call sites to
/// the mangled name. Iterates to a fixpoint so nested generic calls inside
/// specialized bodies are handled.
fn monomorphize_generic_fns(
    main_ast: &mut Vec<Stmt>,
    modules: &mut [LoadedModule],
    type_templates: &Templates,
) {
    let mut fn_templates = Vec::new();
    let mut non_generic_names = HashSet::new();
    let mut ns_path = Vec::new();
    collect_fn_templates_from_stmts(
        main_ast,
        None,
        "",
        &mut ns_path,
        &mut fn_templates,
        &mut non_generic_names,
    );
    for (i, module) in modules.iter().enumerate() {
        let module_path = module.name.replace('/', "::");
        ns_path.clear();
        collect_fn_templates_from_stmts(
            &module.ast,
            Some(i),
            &module_path,
            &mut ns_path,
            &mut fn_templates,
            &mut non_generic_names,
        );
    }
    if fn_templates.is_empty() {
        return;
    }

    let mut cx = FnMonoCx {
        templates: fn_templates,
        non_generic: non_generic_names,
        type_keys: type_templates
            .types
            .keys()
            .chain(type_templates.enums.keys())
            .cloned()
            .collect(),
        struct_fields: HashMap::new(),
        fn_returns: HashMap::new(),
        fn_sigs: HashMap::new(),
    };

    // inst_key -> mangled name, shared across rounds so repeated calls to
    // the same instantiation rewrite to the same symbol.
    let mut known: HashMap<String, String> = HashMap::new();
    let mut used_c_names: HashSet<String> = HashSet::new();
    let mut rounds = 0usize;
    loop {
        rounds += 1;
        if rounds > 64 {
            break;
        }
        rebuild_fn_mono_tables(&mut cx, main_ast, modules);
        let mut pending: Vec<FnInst> = Vec::new();
        mono_scan_round(
            main_ast,
            modules,
            &cx,
            &mut pending,
            &mut known,
            &mut used_c_names,
        );
        if pending.is_empty() {
            break;
        }
        for inst in &pending {
            emit_fn_instantiation(&cx, inst, main_ast, modules);
        }
    }
}

/// One scan round over all ASTs. Resolves generic-fn calls; already-known
/// instantiations are rewritten immediately, new ones are queued in
/// `pending` (with mangled names pre-assigned) for `emit_fn_instantiation`.
fn mono_scan_round(
    main_ast: &mut [Stmt],
    modules: &mut [LoadedModule],
    cx: &FnMonoCx,
    pending: &mut Vec<FnInst>,
    known: &mut HashMap<String, String>,
    used_c_names: &mut HashSet<String>,
) {
    // Local env per AST root.
    let mut env = HashMap::new();
    mono_scan_stmts_ctx(main_ast, &mut env, cx, pending, known, used_c_names);
    for module in modules.iter_mut() {
        env.clear();
        mono_scan_stmts_ctx(&mut module.ast, &mut env, cx, pending, known, used_c_names);
    }
}

/// Context threading `used_c_names` through the scan so fresh instantiation
/// names are assigned exactly once per inst key.
fn mono_scan_stmts_ctx(
    stmts: &mut [Stmt],
    env: &mut HashMap<String, BaseType>,
    cx: &FnMonoCx,
    pending: &mut Vec<FnInst>,
    known: &mut HashMap<String, String>,
    used_c_names: &mut HashSet<String>,
) {
    for stmt in stmts {
        mono_scan_stmt_ctx(stmt, env, cx, pending, known, used_c_names);
    }
}

fn mono_scan_stmt_ctx(
    stmt: &mut Stmt,
    env: &mut HashMap<String, BaseType>,
    cx: &FnMonoCx,
    pending: &mut Vec<FnInst>,
    known: &mut HashMap<String, String>,
    used_c_names: &mut HashSet<String>,
) {
    match stmt {
        Stmt::Declaration(decl) => mono_scan_decl_ctx(decl, env, cx, pending, known, used_c_names),
        Stmt::Splice(stmts) | Stmt::Block(stmts) | Stmt::ThisBlock(stmts) => {
            mono_scan_stmts_ctx(stmts, env, cx, pending, known, used_c_names)
        }
        Stmt::CompileValidation { body, args } => {
            mono_scan_stmts_ctx(body, env, cx, pending, known, used_c_names);
            for arg in args {
                mono_scan_expr_ctx(arg, env, cx, pending, known, used_c_names);
            }
        }
        Stmt::CaseStmt { option, set, body } => {
            mono_scan_expr_ctx(option, env, cx, pending, known, used_c_names);
            mono_scan_expr_ctx(set, env, cx, pending, known, used_c_names);
            mono_scan_stmts_ctx(body, env, cx, pending, known, used_c_names);
        }
        Stmt::SwitchStmt {
            condition, cases, ..
        } => {
            mono_scan_expr_ctx(condition, env, cx, pending, known, used_c_names);
            mono_scan_stmts_ctx(cases, env, cx, pending, known, used_c_names);
        }
        Stmt::ReturnStmt(Some(expr)) | Stmt::YieldStmt(Some(expr)) => {
            mono_scan_expr_ctx(expr, env, cx, pending, known, used_c_names)
        }
        Stmt::ForIn {
            item_decl,
            iterable,
            body,
        } => {
            mono_scan_stmt_ctx(item_decl, env, cx, pending, known, used_c_names);
            mono_scan_expr_ctx(iterable, env, cx, pending, known, used_c_names);
            mono_scan_stmts_ctx(body, env, cx, pending, known, used_c_names);
        }
        Stmt::CallStmt(expr) | Stmt::ExpressionStmt(expr) | Stmt::ThrowStmt(expr) => {
            mono_scan_expr_ctx(expr, env, cx, pending, known, used_c_names)
        }
        Stmt::TryCatchStmt { try_block, catches } => {
            mono_scan_stmts_ctx(try_block, env, cx, pending, known, used_c_names);
            for catch in catches {
                mono_scan_stmts_ctx(&mut catch.body, env, cx, pending, known, used_c_names);
            }
        }
        Stmt::ReassignStmt { target, value, .. } => {
            mono_scan_expr_ctx(target, env, cx, pending, known, used_c_names);
            mono_scan_expr_ctx(value, env, cx, pending, known, used_c_names);
            if let Expr::Identifier(name) = &*target
                && let Some(ty) = mono_expr_type(value, env, cx)
            {
                env.insert(name.clone(), ty);
            }
        }
        Stmt::AddPropertyStmt { value, .. } | Stmt::GotoStmt(value) => {
            mono_scan_expr_ctx(value, env, cx, pending, known, used_c_names)
        }
        Stmt::IfStmt {
            condition,
            then_block,
            else_block,
        } => {
            mono_scan_expr_ctx(condition, env, cx, pending, known, used_c_names);
            mono_scan_stmts_ctx(then_block, env, cx, pending, known, used_c_names);
            if let Some(else_block) = else_block {
                mono_scan_stmts_ctx(else_block, env, cx, pending, known, used_c_names);
            }
        }
        Stmt::LoopStmt { count, body } => {
            if let Some(count) = count {
                mono_scan_expr_ctx(count, env, cx, pending, known, used_c_names);
            }
            match body {
                EitherBlock::Inline(stmts) => {
                    mono_scan_stmts_ctx(stmts, env, cx, pending, known, used_c_names)
                }
                EitherBlock::External(expr) => {
                    mono_scan_expr_ctx(expr, env, cx, pending, known, used_c_names)
                }
            }
        }
        Stmt::WhileStmt { condition, body } => {
            mono_scan_expr_ctx(condition, env, cx, pending, known, used_c_names);
            match body {
                EitherBlock::Inline(stmts) => {
                    mono_scan_stmts_ctx(stmts, env, cx, pending, known, used_c_names)
                }
                EitherBlock::External(expr) => {
                    mono_scan_expr_ctx(expr, env, cx, pending, known, used_c_names)
                }
            }
        }
        Stmt::DoWhileStmt { body, condition } => {
            match body {
                EitherBlock::Inline(stmts) => {
                    mono_scan_stmts_ctx(stmts, env, cx, pending, known, used_c_names)
                }
                EitherBlock::External(expr) => {
                    mono_scan_expr_ctx(expr, env, cx, pending, known, used_c_names)
                }
            }
            mono_scan_expr_ctx(condition, env, cx, pending, known, used_c_names);
        }
        Stmt::ForStmt {
            init,
            condition,
            increment,
            body,
        } => {
            if let Some(init) = init {
                mono_scan_stmt_ctx(init, env, cx, pending, known, used_c_names);
            }
            if let Some(condition) = condition {
                mono_scan_expr_ctx(condition, env, cx, pending, known, used_c_names);
            }
            if let Some(increment) = increment {
                mono_scan_stmt_ctx(increment, env, cx, pending, known, used_c_names);
            }
            match body {
                EitherBlock::Inline(stmts) => {
                    mono_scan_stmts_ctx(stmts, env, cx, pending, known, used_c_names)
                }
                EitherBlock::External(expr) => {
                    mono_scan_expr_ctx(expr, env, cx, pending, known, used_c_names)
                }
            }
        }
        Stmt::ForInStmt {
            item,
            iterable,
            body,
        } => {
            mono_scan_stmt_ctx(item, env, cx, pending, known, used_c_names);
            mono_scan_expr_ctx(iterable, env, cx, pending, known, used_c_names);
            match body {
                EitherBlock::Inline(stmts) => {
                    mono_scan_stmts_ctx(stmts, env, cx, pending, known, used_c_names)
                }
                EitherBlock::External(expr) => {
                    mono_scan_expr_ctx(expr, env, cx, pending, known, used_c_names)
                }
            }
        }
        Stmt::DelStmt { target, .. } => {
            mono_scan_expr_ctx(target, env, cx, pending, known, used_c_names)
        }
        Stmt::BreakStmt
        | Stmt::ContinueStmt
        | Stmt::LeaveStmt
        | Stmt::UsingStmt(_)
        | Stmt::ReturnStmt(None)
        | Stmt::YieldStmt(None) => {}
    }
}

fn mono_scan_decl_ctx(
    decl: &mut Decl,
    env: &mut HashMap<String, BaseType>,
    cx: &FnMonoCx,
    pending: &mut Vec<FnInst>,
    known: &mut HashMap<String, String>,
    used_c_names: &mut HashSet<String>,
) {
    match decl {
        Decl::VarDecl {
            type_node,
            name,
            value,
            ..
        } => {
            mono_scan_expr_ctx(value, env, cx, pending, known, used_c_names);
            let ty = if type_mentions_generic_param(type_node)
                || matches!(type_node, BaseType::Auto | BaseType::Unknown)
            {
                mono_expr_type(value, env, cx).unwrap_or_else(|| type_node.clone())
            } else {
                type_node.clone()
            };
            env.insert(name.clone(), ty);
        }
        Decl::ArrayDecl {
            type_node, name, ..
        } => {
            env.insert(name.clone(), type_node.clone());
        }
        Decl::DestructureDecl { assignments, .. } => {
            for (_, _, value) in assignments.iter_mut() {
                mono_scan_expr_ctx(value, env, cx, pending, known, used_c_names);
            }
        }
        Decl::ObjectDestructureDecl { rhs, .. } => {
            mono_scan_expr_ctx(rhs, env, cx, pending, known, used_c_names);
        }
        Decl::FnDecl {
            name,
            generics,
            params,
            body,
            labels,
            handle_block,
            ..
        } => {
            if !generics.is_empty() || name.starts_with("@compile::") {
                return;
            }
            let mut fn_env = env.clone();
            for param in params.iter() {
                fn_env.insert(param.name.clone(), param.type_node.clone());
            }
            mono_scan_stmts_ctx(body, &mut fn_env, cx, pending, known, used_c_names);
            for label in labels.iter_mut() {
                mono_scan_decl_ctx(label, env, cx, pending, known, used_c_names);
            }
            for d in handle_block.iter_mut() {
                mono_scan_decl_ctx(d, env, cx, pending, known, used_c_names);
            }
        }
        Decl::NamespaceDecl { decls, .. } => {
            for d in decls.iter_mut() {
                mono_scan_decl_ctx(d, env, cx, pending, known, used_c_names);
            }
        }
        Decl::ImplDecl {
            target,
            methods,
            handle_block,
            static_block,
            ..
        } => {
            for method in methods.iter_mut().chain(handle_block).chain(static_block) {
                if let Decl::FnDecl {
                    name,
                    generics,
                    params,
                    body,
                    labels,
                    handle_block: m_handle,
                    ..
                } = method
                {
                    if !generics.is_empty() || name.starts_with("@compile::") {
                        continue;
                    }
                    let mut fn_env = env.clone();
                    fn_env.insert(
                        "this".to_string(),
                        BaseType::Struct {
                            name: target.clone(),
                            fields: Box::default(),
                            methods: Box::default(),
                            generics: Vec::new(),
                        },
                    );
                    for param in params.iter() {
                        fn_env.insert(param.name.clone(), param.type_node.clone());
                    }
                    mono_scan_stmts_ctx(body, &mut fn_env, cx, pending, known, used_c_names);
                    for label in labels.iter_mut() {
                        mono_scan_decl_ctx(label, env, cx, pending, known, used_c_names);
                    }
                    for d in m_handle.iter_mut() {
                        mono_scan_decl_ctx(d, env, cx, pending, known, used_c_names);
                    }
                }
            }
        }
        Decl::StructDecl {
            public_block,
            private_block,
            protected_block,
            layout_fields,
            handle_block,
            static_block,
            ..
        } => {
            for block in [
                public_block,
                private_block,
                protected_block,
                layout_fields,
                handle_block,
                static_block,
            ] {
                for d in block.iter_mut() {
                    mono_scan_decl_ctx(d, env, cx, pending, known, used_c_names);
                }
            }
        }
        Decl::EnumDecl { handle_block, .. } => {
            for d in handle_block.iter_mut() {
                mono_scan_decl_ctx(d, env, cx, pending, known, used_c_names);
            }
        }
        Decl::BlockDecl { statements, .. }
        | Decl::LabelDecl {
            body: statements, ..
        } => {
            mono_scan_stmts_ctx(statements, env, cx, pending, known, used_c_names);
        }
        Decl::BlueprintDecl {
            definition: BlueprintDef::Explicit(fields),
            ..
        } => {
            for f in fields.iter_mut() {
                if let Some(default) = &mut f.default_value {
                    mono_scan_expr_ctx(default, env, cx, pending, known, used_c_names);
                }
            }
        }
        Decl::ExternBlockDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
            for d in decls.iter_mut() {
                mono_scan_decl_ctx(d, env, cx, pending, known, used_c_names);
            }
        }
        _ => {}
    }
}

fn mono_scan_expr_ctx(
    expr: &mut Expr,
    env: &mut HashMap<String, BaseType>,
    cx: &FnMonoCx,
    pending: &mut Vec<FnInst>,
    known: &mut HashMap<String, String>,
    used_c_names: &mut HashSet<String>,
) {
    // Generic fn call: resolve and rewrite the callee to the mangled name.
    if let Expr::Call {
        callee,
        generics,
        args,
        ..
    } = expr
        && let Some(path) = fn_call_path(callee)
    {
        let base = path.rsplit("::").next().unwrap_or(&path).to_string();
        let is_ctor = !generics.is_empty() && cx.type_keys.contains(&base);
        let arg_types: Vec<Option<BaseType>> =
            args.iter().map(|a| mono_expr_type(a, env, cx)).collect();
        if !is_ctor && let Some(tidx) = find_fn_template(cx, &path, &arg_types) {
            // Resolve without a name first (the mangled name is assigned
            // after dedupe against `known`).
            let probe = resolve_fn_inst(cx, tidx, generics, &arg_types, &|k| k.to_string());
            if let Some(inst) = probe {
                let mangled = if let Some(name) = known.get(&inst.key) {
                    name.clone()
                } else {
                    // Assign now so the rewrite is stable across rounds.
                    let template = &cx.templates[inst.template];
                    let name = mono_fn_mangled_name(template, &inst.args, used_c_names);
                    known.insert(inst.key.clone(), name.clone());
                    pending.push(FnInst {
                        template: inst.template,
                        args: inst.args.clone(),
                        substitutions: inst.substitutions.clone(),
                        key: inst.key.clone(),
                        mangled: name.clone(),
                    });
                    name
                };
                **callee = Expr::Identifier(mangled);
                generics.clear();
            }
        }
    }
    match expr {
        Expr::Call { args, .. } | Expr::MacroCall { args, .. } => {
            for arg in args.iter_mut() {
                mono_scan_expr_ctx(arg, env, cx, pending, known, used_c_names);
            }
        }
        Expr::Identifier(_)
        | Expr::LiteralInt(_)
        | Expr::LiteralUInt(_)
        | Expr::LiteralFloat(_)
        | Expr::LiteralString(_)
        | Expr::LiteralUString(_)
        | Expr::LiteralBool(_)
        | Expr::LiteralChar(_)
        | Expr::LiteralUChar(_)
        | Expr::This
        | Expr::Default(_) => {}
        Expr::Instantiate { target, args } => {
            mono_scan_expr_ctx(target, env, cx, pending, known, used_c_names);
            for arg in args.iter_mut() {
                mono_scan_expr_ctx(arg, env, cx, pending, known, used_c_names);
            }
        }
        Expr::ArrayAllocate { size, length, .. } => {
            mono_scan_expr_ctx(size, env, cx, pending, known, used_c_names);
            if let Some(length) = length {
                mono_scan_expr_ctx(length, env, cx, pending, known, used_c_names);
            }
        }
        Expr::New { target, .. } => {
            mono_scan_expr_ctx(target, env, cx, pending, known, used_c_names)
        }
        Expr::UnaryOp { operand, .. } | Expr::QuestionMark(operand) => {
            mono_scan_expr_ctx(operand, env, cx, pending, known, used_c_names)
        }
        Expr::Spread { operand, .. } => {
            mono_scan_expr_ctx(operand, env, cx, pending, known, used_c_names)
        }
        Expr::Cast { expr: inner, .. } => {
            mono_scan_expr_ctx(inner, env, cx, pending, known, used_c_names)
        }
        Expr::IndexAccess { object, indices } => {
            mono_scan_expr_ctx(object, env, cx, pending, known, used_c_names);
            for index in indices.iter_mut() {
                mono_scan_expr_ctx(index, env, cx, pending, known, used_c_names);
            }
        }
        Expr::PropertyAccess { object, .. } => {
            mono_scan_expr_ctx(object, env, cx, pending, known, used_c_names)
        }
        Expr::HandleCall { object, args, .. } => {
            mono_scan_expr_ctx(object, env, cx, pending, known, used_c_names);
            for arg in args.iter_mut() {
                mono_scan_expr_ctx(arg, env, cx, pending, known, used_c_names);
            }
        }
        Expr::NamespaceAccess { property, .. } => {
            mono_scan_expr_ctx(property, env, cx, pending, known, used_c_names)
        }
        Expr::BinaryOp { left, right, .. } => {
            mono_scan_expr_ctx(left, env, cx, pending, known, used_c_names);
            mono_scan_expr_ctx(right, env, cx, pending, known, used_c_names);
        }
        Expr::PrefixUpdate { right, .. } => {
            mono_scan_expr_ctx(right, env, cx, pending, known, used_c_names)
        }
        Expr::PostfixUpdate { left, .. } => {
            mono_scan_expr_ctx(left, env, cx, pending, known, used_c_names)
        }
        Expr::Lambda { params, body, .. } => {
            let mut fn_env = env.clone();
            for param in params.iter() {
                fn_env.insert(param.name.clone(), param.type_node.clone());
            }
            mono_scan_stmts_ctx(body, &mut fn_env, cx, pending, known, used_c_names);
        }
        Expr::IfExpr {
            condition,
            then_branch,
            else_branch,
        } => {
            mono_scan_expr_ctx(condition, env, cx, pending, known, used_c_names);
            mono_scan_expr_ctx(then_branch, env, cx, pending, known, used_c_names);
            mono_scan_expr_ctx(else_branch, env, cx, pending, known, used_c_names);
        }
        Expr::BlockExpr {
            statements,
            final_expr,
        } => {
            mono_scan_stmts_ctx(statements, env, cx, pending, known, used_c_names);
            if let Some(final_expr) = final_expr {
                mono_scan_expr_ctx(final_expr, env, cx, pending, known, used_c_names);
            }
        }
        Expr::ObjectLiteral(stmts) | Expr::InPlaceBlock { body: stmts } => {
            mono_scan_stmts_ctx(stmts, env, cx, pending, known, used_c_names)
        }
        Expr::ForeignBlock { chunks, .. } => {
            for chunk in chunks {
                match chunk {
                    ForeignChunk::Interpolation(inner) => {
                        mono_scan_expr_ctx(inner, env, cx, pending, known, used_c_names)
                    }
                    ForeignChunk::Statements(stmts) => {
                        mono_scan_stmts_ctx(stmts, env, cx, pending, known, used_c_names)
                    }
                    ForeignChunk::Static(_) => {}
                }
            }
        }
        _ => {}
    }
}

/// Runs generic monomorphization over `main_ast` (where all concrete
/// declarations are appended) using templates collected from `main_ast` and
/// every module AST. Module ASTs are scanned for instantiation requests but
/// never mutated: concrete declarations always land in the main TU, and the
/// C99 backend replicates `__fl_*` type definitions into module headers.
pub fn monomorphize_program(
    main_ast: &mut Vec<Stmt>,
    modules: &mut [LoadedModule],
) -> Result<(), String> {
    let mut templates = Templates::default();
    collect_templates_from_stmts(main_ast, &mut templates);
    for module in modules.iter() {
        collect_templates_from_stmts(&module.ast, &mut templates);
    }
    let mut seen_requests: HashSet<String> = HashSet::new();
    let mut emitted: HashSet<String> = HashSet::new();
    if !(templates.types.is_empty() && templates.enums.is_empty()) {
        // Seed the request queue from every reachable declaration.
        let mut requests: Vec<InstRequest> = Vec::new();
        scan_stmts_for_uses(main_ast, &mut requests);
        for module in modules.iter() {
            scan_stmts_for_uses(&module.ast, &mut requests);
        }
        requests.retain(|request| seen_requests.insert(request.key()));

        let mut queue: std::collections::VecDeque<InstRequest> = requests.into();
        let mut appended: Vec<Stmt> = Vec::new();

        while let Some(request) = queue.pop_front() {
            // Requests that still mention generic parameters (e.g. `Box<T>`
            // inside the template declarations themselves) are not concrete
            // instantiations; skip them. Substituted declarations re-enqueue
            // their own fully-concrete uses.
            if request.args.iter().any(type_mentions_generic_param) {
                continue;
            }
            // Enum templates take precedence (matches the previous backend
            // lookup order), then struct/blueprint templates.
            let (template, is_enum) = if let Some(template) = templates.enums.get(&request.name) {
                (Some(template.clone()), true)
            } else if let Some(template) = templates.types.get(&request.name) {
                (Some(template.clone()), false)
            } else {
                (None, false)
            };
            let Some(template) = template else {
                continue;
            };
            let _ = is_enum;

            // `Result<T>` use sites pad `E = char[]` before naming; mirror that
            // so the emitted name matches `c_type`'s spelling.
            let naming_args = if template.is_enum {
                generic_enum_args(&template.key, &request.args)
            } else {
                request.args.clone()
            };
            let (concrete_args, substitutions) = resolve_generic_args(
                &template.key,
                &template.generic_params,
                &template.generic_defaults,
                &naming_args,
            )?;

            let c_name = if template.is_enum {
                mono_enum_name(&template.name, &concrete_args)
            } else {
                mono_struct_name(&template.name, &concrete_args)
            };
            // Register both the as-written and fully-applied spellings so every
            // use site resolves to the same mangled name.
            register_generic_type_alias(&template.name, &request.args, &c_name);
            register_generic_type_alias(&template.name, &naming_args, &c_name);
            register_generic_type_alias(&template.name, &concrete_args, &c_name);
            register_mono_source_name(
                &c_name,
                template.name.rsplit("::").next().unwrap_or(&template.name),
            );

            if emitted.insert(c_name.clone()) {
                let mut concrete_decl = template.decl.clone();
                match &mut concrete_decl {
                    Decl::StructDecl {
                        name,
                        generics,
                        generic_defaults,
                        ..
                    }
                    | Decl::EnumDecl {
                        name,
                        generics,
                        generic_defaults,
                        ..
                    }
                    | Decl::BlueprintDecl {
                        name,
                        generics,
                        generic_defaults,
                        ..
                    } => {
                        *name = c_name.clone();
                        generics.clear();
                        generic_defaults.clear();
                    }
                    _ => {}
                }
                subst_decl(&mut concrete_decl, &substitutions);

                // Methods are lowered through a synthesized `impl` block so
                // every method kind (body, handle, static) is emitted
                // uniformly; strip them from the type decl itself.
                match &mut concrete_decl {
                    Decl::StructDecl {
                        public_block,
                        private_block,
                        protected_block,
                        handle_block,
                        static_block,
                        ..
                    } => {
                        for block in [
                            public_block,
                            private_block,
                            protected_block,
                            handle_block,
                            static_block,
                        ]
                        .iter_mut()
                        {
                            strip_method_decls(block);
                        }
                        handle_block.clear();
                        static_block.clear();
                    }
                    Decl::EnumDecl { handle_block, .. } => {
                        handle_block.clear();
                    }
                    _ => {}
                }
                appended.push(Stmt::Declaration(concrete_decl));

                let (methods, handle_block, static_block) = collect_mono_methods(
                    Some(&template),
                    &template.key,
                    &concrete_args,
                    &substitutions,
                    &templates.impls,
                );
                if !methods.is_empty() || !handle_block.is_empty() || !static_block.is_empty() {
                    appended.push(Stmt::Declaration(Decl::ImplDecl {
                        attributes: Vec::new(),
                        target: c_name.clone(),
                        target_generics: Vec::new(),
                        is_handle_impl: false,
                        methods,
                        handle_block,
                        static_block,
                    }));
                }

                // Scan the freshly built declarations for nested generic uses
                // (e.g. `Option<mutRef<node<T>>>` fields) and enqueue them.
                let mut nested = Vec::new();
                for stmt in &appended {
                    scan_stmt_for_uses(stmt, &mut nested);
                }
                for request in nested {
                    if seen_requests.insert(request.key()) {
                        queue.push_back(request);
                    }
                }
            }
        }

        if !appended.is_empty() {
            main_ast.extend(appended);
        }
    }

    // Generic function specialization runs last so type monomorphization
    // aliases (`Box<int32>` -> `__fl_struct_Box_int32`) are already
    // registered for argument-type inference inside call bodies.
    monomorphize_generic_fns(main_ast, modules, &templates);

    // `impl array<T>` blocks are not tied to a named generic type template,
    // so they cannot ride the InstRequest queue above. Instead, every
    // concrete array element type recorded during use-scanning gets its own
    // `__fl_array_impl_*` ImplDecl. This runs after generic-function
    // specialization so array types appearing inside instantiated generic
    // bodies are covered too; the loop repeats because freshly emitted
    // impls can themselves reference further generic types.
    let mut requests: Vec<InstRequest> = Vec::new();
    scan_stmts_for_uses(main_ast, &mut requests);
    for module in modules.iter() {
        scan_stmts_for_uses(&module.ast, &mut requests);
    }
    requests.retain(|request| seen_requests.insert(request.key()));
    let mut queue: std::collections::VecDeque<InstRequest> = requests.into();
    let mut emitted_array_targets: HashSet<String> = HashSet::new();
    loop {
        while let Some(request) = queue.pop_front() {
            if request.args.iter().any(type_mentions_generic_param) {
                continue;
            }
            let (template, is_enum) = if let Some(template) = templates.enums.get(&request.name) {
                (Some(template.clone()), true)
            } else if let Some(template) = templates.types.get(&request.name) {
                (Some(template.clone()), false)
            } else {
                (None, false)
            };
            let Some(template) = template else {
                continue;
            };
            let _ = is_enum;
            let naming_args = if template.is_enum {
                generic_enum_args(&template.key, &request.args)
            } else {
                request.args.clone()
            };
            let (concrete_args, substitutions) = resolve_generic_args(
                &template.key,
                &template.generic_params,
                &template.generic_defaults,
                &naming_args,
            )?;
            let c_name = if template.is_enum {
                mono_enum_name(&template.name, &concrete_args)
            } else {
                mono_struct_name(&template.name, &concrete_args)
            };
            register_generic_type_alias(&template.name, &request.args, &c_name);
            register_generic_type_alias(&template.name, &naming_args, &c_name);
            register_generic_type_alias(&template.name, &concrete_args, &c_name);
            register_mono_source_name(
                &c_name,
                template.name.rsplit("::").next().unwrap_or(&template.name),
            );
            if !emitted.insert(c_name.clone()) {
                continue;
            }
            let mut concrete_decl = template.decl.clone();
            match &mut concrete_decl {
                Decl::StructDecl {
                    name,
                    generics,
                    generic_defaults,
                    ..
                }
                | Decl::EnumDecl {
                    name,
                    generics,
                    generic_defaults,
                    ..
                }
                | Decl::BlueprintDecl {
                    name,
                    generics,
                    generic_defaults,
                    ..
                } => {
                    *name = c_name.clone();
                    generics.clear();
                    generic_defaults.clear();
                }
                _ => {}
            }
            subst_decl(&mut concrete_decl, &substitutions);
            match &mut concrete_decl {
                Decl::StructDecl {
                    public_block,
                    private_block,
                    protected_block,
                    handle_block,
                    static_block,
                    ..
                } => {
                    for block in [
                        public_block,
                        private_block,
                        protected_block,
                        handle_block,
                        static_block,
                    ]
                    .iter_mut()
                    {
                        strip_method_decls(block);
                    }
                    handle_block.clear();
                    static_block.clear();
                }
                Decl::EnumDecl { handle_block, .. } => {
                    handle_block.clear();
                }
                _ => {}
            }
            let mut stmts = vec![Stmt::Declaration(concrete_decl)];
            let (methods, handle_block, static_block) = collect_mono_methods(
                Some(&template),
                &template.key,
                &concrete_args,
                &substitutions,
                &templates.impls,
            );
            if !methods.is_empty() || !handle_block.is_empty() || !static_block.is_empty() {
                stmts.push(Stmt::Declaration(Decl::ImplDecl {
                    attributes: Vec::new(),
                    target: c_name.clone(),
                    target_generics: Vec::new(),
                    is_handle_impl: false,
                    methods,
                    handle_block,
                    static_block,
                }));
            }
            let mut nested = Vec::new();
            for stmt in &stmts {
                scan_stmt_for_uses(stmt, &mut nested);
            }
            for request in nested {
                if seen_requests.insert(request.key()) {
                    queue.push_back(request);
                }
            }
            main_ast.extend(stmts);
        }

        let mut progress = false;
        for elem in take_array_impl_elems() {
            let target = array_impl_target_name(&elem);
            if !emitted_array_targets.insert(target.clone()) {
                continue;
            }
            register_array_impl_target(&target, &elem);
            let mut substitutions = HashMap::new();
            substitutions.insert("T".to_string(), elem.clone());
            let (methods, handle_block, static_block) = collect_mono_methods(
                None,
                "array",
                std::slice::from_ref(&elem),
                &substitutions,
                &templates.impls,
            );
            if methods.is_empty() && handle_block.is_empty() && static_block.is_empty() {
                continue;
            }
            let decl = Decl::ImplDecl {
                attributes: Vec::new(),
                target,
                target_generics: Vec::new(),
                is_handle_impl: false,
                methods,
                handle_block,
                static_block,
            };
            let mut nested = Vec::new();
            scan_decl_for_uses(&decl, &mut nested);
            for request in nested {
                if seen_requests.insert(request.key()) {
                    queue.push_back(request);
                }
            }
            main_ast.push(Stmt::Declaration(decl));
            progress = true;
        }
        if queue.is_empty() && !progress {
            break;
        }
    }
    Ok(())
}
