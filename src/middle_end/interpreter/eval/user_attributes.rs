use super::{Interpreter, hygienize_macro_template, substitute_stmt};
use crate::frontend::lexer::token::{Span, register_expansion};
use crate::frontend::parser::ast::{
    Attribute, BaseType, Decl, Expr, MacroKeyword, MacroPatternItem, Param, Stmt,
};
use std::collections::HashMap;

pub(crate) const USER_ATTRIBUTE_PREFIX: &str = "__fastlang_user_attribute__";
const ITEM_BINDING_MARKER: &str = "__fastlang_attribute_item__:";
const TARGET_MARKER: &str = "__fastlang_attribute_target__:";
const ATTRIBUTE_MARKER: &str = "attribute";

#[derive(Clone)]
struct UserAttribute {
    name: String,
    binding: String,
    targets: Vec<String>,
    params: Vec<Param>,
    body: Vec<Stmt>,
}

impl Interpreter {
    /// Run user-defined attributes over the complete program before built-in
    /// attributes are validated/lowered and before semantic analysis.
    pub fn expand_user_attributes(&mut self, asts: &mut [&mut Vec<Stmt>]) -> Result<(), String> {
        let mut definitions = HashMap::new();
        for ast in asts.iter() {
            collect_definitions(ast, &mut definitions)?;
        }
        if definitions.is_empty() {
            return Ok(());
        }

        for ast in asts.iter_mut() {
            remove_definitions(ast);
        }
        let mut next_item_id = 0u64;
        for ast in asts.iter_mut() {
            self.expand_stmt_list(ast, &definitions, "fn", &mut next_item_id)?;
        }
        Ok(())
    }

    fn expand_stmt_list(
        &mut self,
        stmts: &mut Vec<Stmt>,
        definitions: &HashMap<String, UserAttribute>,
        member_target: &str,
        next_item_id: &mut u64,
    ) -> Result<(), String> {
        let mut expanded = Vec::with_capacity(stmts.len());
        for stmt in std::mem::take(stmts) {
            match stmt {
                Stmt::Declaration(decl) => {
                    for decl in self.expand_decl(decl, definitions, member_target, next_item_id)? {
                        expanded.push(Stmt::Declaration(decl));
                    }
                }
                other => expanded.push(other),
            }
        }
        *stmts = expanded;
        Ok(())
    }

    fn expand_decl(
        &mut self,
        mut decl: Decl,
        definitions: &HashMap<String, UserAttribute>,
        member_target: &str,
        next_item_id: &mut u64,
    ) -> Result<Vec<Decl>, String> {
        if is_attribute_definition(&decl) {
            return Ok(Vec::new());
        }
        let target = match &decl {
            Decl::FnDecl { .. } => member_target,
            Decl::StructDecl { .. } => "struct",
            Decl::BlueprintDecl { .. } => "blueprint",
            Decl::EnumDecl { .. } => "enum",
            Decl::ImplDecl { .. } => "impl",
            Decl::MacroDecl { .. } => "macro",
            Decl::DefineDecl { .. } => "define",
            _ => "item",
        };

        let attributes = take_decl_attributes(&mut decl);
        let mut retained = Vec::new();
        let mut custom = Vec::new();
        let is_attribute_carrier = matches!(decl, Decl::MacroDecl { .. } | Decl::FnDecl { .. });
        for attr in attributes {
            // `#[attribute(item : ...)]` marks a macro/fn as an attribute
            // definition (Form B/C); it is consumed here, never forwarded to
            // built-in attribute validation.
            if attr.name == ATTRIBUTE_MARKER && is_attribute_carrier {
                continue;
            }
            if definitions.contains_key(&attr.name) {
                custom.push(attr);
            } else {
                retained.push(attr);
            }
        }
        set_decl_attributes(&mut decl, retained);
        let mut replacement: Option<Vec<Stmt>> = None;
        let mut emitted_before: Vec<Stmt> = Vec::new();
        let mut emitted_after: Vec<Stmt> = Vec::new();
        for attr in custom {
            if let Some(definition) = definitions.get(&attr.name) {
                if !target_matches(&definition.targets, target) {
                    return Err(format!(
                        "Semantic Error: user attribute '#[{}]' does not target '{}' (span {}..{})",
                        attr.name, target, attr.span.lo, attr.span.hi
                    ));
                }
                let required = definition.params.iter().filter(|p| !p.is_variadic).count();
                let variadic = definition.params.last().is_some_and(|p| p.is_variadic);
                if attr.args.len() < required || (!variadic && attr.args.len() != required) {
                    return Err(format!(
                        "Semantic Error: user attribute '#[{}]' expects {}{} argument(s), got {} (span {}..{})",
                        attr.name,
                        required,
                        if variadic { " or more" } else { "" },
                        attr.args.len(),
                        attr.span.lo,
                        attr.span.hi
                    ));
                }
                let item_id = format!("__fl_user_attribute_item_{}", *next_item_id);
                *next_item_id += 1;
                self.attribute_replacements.remove(&item_id);
                self.attribute_items.insert(item_id.clone(), decl.clone());
                let mut args = Vec::with_capacity(attr.args.len());
                for (index, arg) in attr.args.iter().enumerate() {
                    let param = definition.params.get(index).or_else(|| definition.params.last());
                    args.push(eval_attribute_arg(self, arg, param));
                }
                // `in { ... }` / `return in { ... }` positionally emit
                // sibling declarations; the remaining body still executes
                // for `item` mutations.
                let parts = partition_attribute_body(&definition.body);
                let param_map = self.build_micro_param_map(&definition.params, &args);
                // C99-safe `$var` hygiene: rename def-site template locals
                // under a fresh expansion id, then substitute caller args.
                let expansion = register_expansion(attr.span, Span::DUMMY);
                let substitute_emitted = |stmts: &[Stmt]| -> Vec<Stmt> {
                    hygienize_macro_template(stmts, &definition.params, expansion)
                        .iter()
                        .map(|s| substitute_stmt(s, &param_map))
                        .collect()
                };
                emitted_before.extend(substitute_emitted(&parts.pre_emit));
                emitted_after.extend(substitute_emitted(&parts.post_emit));
                let previous_compile = self.in_compile_block;
                self.in_compile_block = true;
                self.env.push_scope();
                if definition.binding != "_" {
                    self.env.define(
                        definition.binding.clone(),
                        Expr::LiteralString(format!("type<{}>", item_id)),
                    );
                }
                let execution =
                    self.eval_method(&parts.eval_body, &definition.params, &args);
                self.env.pop_scope();
                self.in_compile_block = previous_compile;
                let returned = execution.map_err(|error| {
                    format!(
                        "Compile Error: user attribute '#[{}]' failed: {} (span {}..{})",
                        attr.name, error, attr.span.lo, attr.span.hi
                    )
                })?;
                // A `TokenStream` (or `unknown` evaluating to one) returned
                // from the attribute body replaces the target item in-place.
                let returned_stream = returned.and_then(|value| match value {
                    Expr::TokenStream(ts) => Some(ts),
                    _ => None,
                });
                let check_decls = |stmts: &[Stmt], attr_name: &str| -> Result<(), String> {
                    if stmts.iter().any(|s| !matches!(s, Stmt::Declaration(_))) {
                        return Err(format!(
                            "Compile Error: user attribute '#[{}]' emission must contain declarations",
                            attr_name
                        ));
                    }
                    Ok(())
                };
                check_decls(&emitted_before, &attr.name)?;
                check_decls(&emitted_after, &attr.name)?;
                let mut emitted_replacement = if !parts.return_in.is_empty() {
                    Some(substitute_emitted(&parts.return_in))
                } else {
                    returned_stream
                        .map(|ts| self.tokenstream_to_stmts(&ts, true))
                        .transpose()?
                        .or_else(|| self.attribute_replacements.remove(&item_id))
                };
                if let Some(stmts) = emitted_replacement.take() {
                    check_decls(&stmts, &attr.name)?;
                    if replacement.is_some() {
                        return Err(format!(
                            "Compile Error: multiple user-attribute replacements on one declaration are ambiguous (attribute '#[{}]')",
                            attr.name
                        ));
                    }
                    replacement = Some(stmts);
                } else if self.attribute_items.contains_key(&item_id) {
                    decl = self.attribute_items.remove(&item_id).unwrap_or(decl);
                }
                self.attribute_items.remove(&item_id);
            }
        }
        self.expand_emitted_decls(&mut emitted_before, definitions, member_target, next_item_id)?;
        self.expand_emitted_decls(&mut emitted_after, definitions, member_target, next_item_id)?;

        let mut output = Vec::new();
        output.extend(emitted_before.into_iter().filter_map(|s| match s {
            Stmt::Declaration(d) => Some(d),
            _ => None,
        }));
        if let Some(replacement_stmts) = replacement {
            for stmt in replacement_stmts {
                if let Stmt::Declaration(replacement) = stmt {
                    output.extend(self.expand_decl(
                        replacement,
                        definitions,
                        member_target,
                        next_item_id,
                    )?);
                }
            }
        } else {
            match &mut decl {
                Decl::StructDecl {
                public_block,
                private_block,
                protected_block,
                handle_block,
                static_block,
                ..
            } => {
                for members in [public_block, private_block, protected_block, handle_block, static_block] {
                    self.expand_decl_list(members, definitions, "method", next_item_id)?;
                }
            }
            Decl::ImplDecl {
                methods,
                handle_block,
                static_block,
                ..
            } => {
                for members in [methods, handle_block, static_block] {
                    self.expand_decl_list(members, definitions, "method", next_item_id)?;
                }
            }
            Decl::EnumDecl { handle_block, .. } => {
                self.expand_decl_list(handle_block, definitions, "method", next_item_id)?;
            }
                Decl::NamespaceDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
                    self.expand_decl_list(decls, definitions, "fn", next_item_id)?;
                }
                _ => {}
            }
            output.push(decl);
        }
        output.extend(emitted_after.into_iter().filter_map(|s| match s {
            Stmt::Declaration(d) => Some(d),
            _ => None,
        }));
        Ok(output)
    }

    /// Recursively expand user attributes inside emitted sibling declarations.
    fn expand_emitted_decls(
        &mut self,
        stmts: &mut Vec<Stmt>,
        definitions: &HashMap<String, UserAttribute>,
        member_target: &str,
        next_item_id: &mut u64,
    ) -> Result<(), String> {
        let mut expanded = Vec::with_capacity(stmts.len());
        for stmt in std::mem::take(stmts) {
            match stmt {
                Stmt::Declaration(decl) => {
                    for decl in self.expand_decl(decl, definitions, member_target, next_item_id)? {
                        expanded.push(Stmt::Declaration(decl));
                    }
                }
                other => expanded.push(other),
            }
        }
        *stmts = expanded;
        Ok(())
    }

    fn expand_decl_list(
        &mut self,
        decls: &mut Vec<Decl>,
        definitions: &HashMap<String, UserAttribute>,
        member_target: &str,
        next_item_id: &mut u64,
    ) -> Result<(), String> {
        let mut expanded = Vec::with_capacity(decls.len());
        for decl in std::mem::take(decls) {
            expanded.extend(self.expand_decl(
                decl,
                definitions,
                member_target,
                next_item_id,
            )?);
        }
        *decls = expanded;
        Ok(())
    }
}

fn eval_attribute_arg(interpreter: &mut Interpreter, arg: &Expr, param: Option<&Param>) -> Expr {
    if param.is_some_and(|p| matches!(&p.type_node, BaseType::Identifier))
        && let Expr::Identifier(name) = arg
    {
        return Expr::LiteralString(name.clone());
    }
    interpreter.eval_expr(arg).unwrap_or_else(|_| match arg {
        Expr::Identifier(name) => Expr::LiteralString(name.clone()),
        _ => arg.clone(),
    })
}

fn target_matches(allowed: &[String], target: &str) -> bool {
    allowed.iter().any(|candidate| {
        candidate == target
            || (candidate == "class" && target == "struct")
            || (candidate == "function" && target == "fn")
            || (candidate == "fn" && target == "method")
            || candidate == "item"
    })
}

fn take_decl_attributes(decl: &mut Decl) -> Vec<Attribute> {
    match decl {
        Decl::StructDecl { attributes, .. }
        | Decl::ImplDecl { attributes, .. }
        | Decl::EnumDecl { attributes, .. }
        | Decl::FnDecl { attributes, .. }
        | Decl::DefineDecl { attributes, .. }
        | Decl::MacroDecl { attributes, .. } => std::mem::take(attributes),
        _ => Vec::new(),
    }
}

fn set_decl_attributes(decl: &mut Decl, attributes: Vec<Attribute>) {
    match decl {
        Decl::StructDecl { attributes: slot, .. }
        | Decl::ImplDecl { attributes: slot, .. }
        | Decl::EnumDecl { attributes: slot, .. }
        | Decl::FnDecl { attributes: slot, .. }
        | Decl::DefineDecl { attributes: slot, .. }
        | Decl::MacroDecl { attributes: slot, .. } => *slot = attributes,
        _ => {}
    }
}

/// Partition an attribute body into compile-time statements, positional
/// `in { ... }` emissions, and the `return in { ... }` replacement.
/// `in { ... }` before `return in` emits before the item, `return in`
/// replaces it, and `in { ... }` after emits after it. Without a
/// `return in`, all `in { ... }` blocks emit before the (retained) item.
fn partition_attribute_body(body: &[Stmt]) -> AttributeBodyParts {
    let mut parts = AttributeBodyParts::default();
    let mut seen_return_in = false;
    for stmt in body {
        match stmt {
            Stmt::Splice(inner) => {
                if seen_return_in {
                    parts.post_emit.extend(inner.iter().cloned());
                } else {
                    parts.pre_emit.extend(inner.iter().cloned());
                }
            }
            Stmt::ReturnStmt(Some(Expr::BlockExpr {
                statements,
                final_expr: None,
            })) => {
                seen_return_in = true;
                parts.return_in.extend(statements.iter().cloned());
            }
            other => parts.eval_body.push(other.clone()),
        }
    }
    parts
}

#[derive(Default)]
struct AttributeBodyParts {
    eval_body: Vec<Stmt>,
    pre_emit: Vec<Stmt>,
    return_in: Vec<Stmt>,
    post_emit: Vec<Stmt>,
}

fn attribute_marker_attr(decl: &Decl) -> Option<&Attribute> {
    let attributes = match decl {
        Decl::FnDecl { attributes, .. } | Decl::MacroDecl { attributes, .. } => attributes,
        _ => return None,
    };
    attributes.iter().find(|a| a.name == ATTRIBUTE_MARKER)
}

/// Form B (`#[attribute(item : fn)] macro name ...`) and Form C
/// (`#[attribute(item : fn)] fn name(...)`) definitions: the marker
/// attribute supplies the item binding and target list; the macro/fn supplies
/// parameters and body.
fn definition_from_marked_decl(decl: &Decl) -> Option<Result<UserAttribute, String>> {
    let marker = attribute_marker_attr(decl)?;
    let Some((binding, targets)) = marker.binding.clone() else {
        return Some(Err(
            "Syntax Error: '#[attribute]' requires a target binding like '#[attribute(item : fn)]'"
                .to_string(),
        ));
    };
    if targets.is_empty() {
        return Some(Err(
            "Syntax Error: '#[attribute]' must declare at least one target".to_string(),
        ));
    }
    let definition = match decl {
        Decl::MacroDecl {
            name,
            params,
            body,
            ..
        } => UserAttribute {
            name: name.trim_start_matches('$').to_string(),
            binding,
            targets,
            params: params.clone(),
            body: body.clone(),
        },
        Decl::FnDecl {
            name,
            params,
            body,
            ..
        } => UserAttribute {
            name: name.clone(),
            binding,
            targets,
            params: params.clone(),
            body: body.clone(),
        },
        _ => return None,
    };
    Some(Ok(definition))
}

fn definition_from_decl(decl: &Decl) -> Option<UserAttribute> {
    let Decl::MacroDecl {
        name,
        params,
        pattern,
        body,
        ..
    } = decl
    else {
        return None;
    };
    let name = name.strip_prefix(USER_ATTRIBUTE_PREFIX)?.to_string();
    let mut binding = "item".to_string();
    let mut targets = Vec::new();
    for item in pattern {
        let MacroPatternItem::Keyword(MacroKeyword::Custom(value)) = item else {
            continue;
        };
        if let Some(value) = value.strip_prefix(ITEM_BINDING_MARKER) {
            binding = value.to_string();
        } else if let Some(value) = value.strip_prefix(TARGET_MARKER) {
            targets.push(value.to_string());
        }
    }
    Some(UserAttribute {
        name,
        binding,
        targets,
        params: params.clone(),
        body: body.clone(),
    })
}

/// User attribute names live in the `#[...]` namespace alongside the
/// built-in attributes and the `#[attribute]` definition marker, so they
/// must not collide with either.
fn check_attribute_name(name: &str) -> Result<(), String> {
    if name == ATTRIBUTE_MARKER {
        return Err(format!(
            "Semantic Error: user attribute name '{}' collides with the '#[attribute]' definition marker",
            name
        ));
    }
    if crate::middle_end::interpreter::attributes::AttributeRegistry::resolve(name).is_some() {
        return Err(format!(
            "Semantic Error: user attribute name '{}' collides with a built-in attribute",
            name
        ));
    }
    Ok(())
}

fn is_attribute_definition(decl: &Decl) -> bool {
    if matches!(decl, Decl::MacroDecl { name, .. } if name.starts_with(USER_ATTRIBUTE_PREFIX)) {
        return true;
    }
    // Form C (`#[attribute(item : fn)] fn ...`) is compile-time only: remove
    // the fn decl so its `ident`/`item` body never reaches semantic analysis
    // or codegen. Form B macros stay — they remain usable as ordinary macros.
    matches!(decl, Decl::FnDecl { .. }) && attribute_marker_attr(decl).is_some()
}

fn collect_definitions(stmts: &[Stmt], out: &mut HashMap<String, UserAttribute>) -> Result<(), String> {
    for stmt in stmts {
        let Stmt::Declaration(decl) = stmt else {
            continue;
        };
        collect_definition_decl(decl, out)?;
    }
    Ok(())
}

fn collect_definition_decl(decl: &Decl, out: &mut HashMap<String, UserAttribute>) -> Result<(), String> {
    if let Some(marked) = definition_from_marked_decl(decl) {
        let definition = marked?;
        check_attribute_name(&definition.name)?;
        if out.insert(definition.name.clone(), definition.clone()).is_some() {
            return Err(format!("Semantic Error: duplicate user attribute declaration '{}'", definition.name));
        }
        return Ok(());
    }
    if let Some(definition) = definition_from_decl(decl) {
        if definition.targets.is_empty() {
            return Err(format!("Syntax Error: user attribute '{}' must declare at least one target", definition.name));
        }
        check_attribute_name(&definition.name)?;
        if out.insert(definition.name.clone(), definition.clone()).is_some() {
            return Err(format!("Semantic Error: duplicate user attribute declaration '{}'", definition.name));
        }
        return Ok(());
    }
    match decl {
        Decl::NamespaceDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
            for child in decls {
                collect_definition_decl(child, out)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn remove_definitions(stmts: &mut Vec<Stmt>) {
    let mut kept = Vec::with_capacity(stmts.len());
    for mut stmt in std::mem::take(stmts) {
        if let Stmt::Declaration(decl) = &mut stmt {
            if is_attribute_definition(decl) {
                continue;
            }
            remove_definition_children(decl);
        }
        kept.push(stmt);
    }
    *stmts = kept;
}

fn remove_definition_children(decl: &mut Decl) {
    match decl {
        Decl::NamespaceDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
            decls.retain(|child| !is_attribute_definition(child));
            for child in decls {
                remove_definition_children(child);
            }
        }
        _ => {}
    }
}

/// Internal marker constructor used by the parser. Keeping the declaration as
/// a macro-shaped compile-time node avoids a new reserved token or backend AST
/// variant; this node is removed before normal compiler passes.
pub(crate) fn encode_attribute_definition(
    name: String,
    binding: String,
    targets: Vec<String>,
    params: Vec<Param>,
    body: Vec<Stmt>,
) -> Decl {
    let mut pattern = vec![MacroPatternItem::Keyword(MacroKeyword::Custom(format!(
        "{}{}",
        ITEM_BINDING_MARKER, binding
    )))];
    pattern.extend(targets.into_iter().map(|target| {
        MacroPatternItem::Keyword(MacroKeyword::Custom(format!("{}{}", TARGET_MARKER, target)))
    }));
    Decl::MacroDecl {
        attributes: Vec::new(),
        visibility: crate::frontend::parser::ast::Visibility::Private,
        name: format!("{}{}", USER_ATTRIBUTE_PREFIX, name),
        generics: Vec::new(),
        params,
        pattern,
        body,
        sealed: false,
    }
}
