use crate::frontend::parser::ast::{Attribute, BaseType, Decl, EnumVariantPayload, Expr, Stmt};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttributeKind {
    Extend,
    Instance,
    Abstract,
    Sealed,
    Override,
    AutoKey,
    DefaultType,
    Inline,
    Run,
    ReprC,
    Packed,
    ExternName,
    Deprecated,
    MustUse,
    Test,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeTarget {
    Struct,
    Impl,
    ImplFn,
    Fn,
    Enum,
    Macro,
    Define,
}

#[derive(Debug, Clone, Copy)]
struct Spec {
    kind: AttributeKind,
    name: &'static str,
    targets: &'static [AttributeTarget],
    min_args: usize,
    max_args: usize,
}

const STRUCT: &[AttributeTarget] = &[AttributeTarget::Struct];
const METHOD: &[AttributeTarget] = &[AttributeTarget::ImplFn];
const FN: &[AttributeTarget] = &[AttributeTarget::Fn, AttributeTarget::ImplFn];
const ENUM: &[AttributeTarget] = &[AttributeTarget::Enum];
const STRUCT_FN_ENUM: &[AttributeTarget] = &[
    AttributeTarget::Struct,
    AttributeTarget::Fn,
    AttributeTarget::Enum,
];
const SPECS: &[Spec] = &[
    Spec {
        kind: AttributeKind::Extend,
        name: "extend",
        targets: STRUCT,
        min_args: 1,
        max_args: usize::MAX,
    },
    Spec {
        kind: AttributeKind::Instance,
        name: "instance",
        targets: METHOD,
        min_args: 0,
        max_args: 0,
    },
    Spec {
        kind: AttributeKind::Abstract,
        name: "abstract",
        targets: METHOD,
        min_args: 0,
        max_args: 0,
    },
    Spec {
        kind: AttributeKind::Sealed,
        name: "sealed",
        targets: &[
            AttributeTarget::Struct,
            AttributeTarget::ImplFn,
            AttributeTarget::Macro,
        ],
        min_args: 0,
        max_args: 0,
    },
    Spec {
        kind: AttributeKind::Override,
        name: "override",
        targets: METHOD,
        min_args: 0,
        max_args: 0,
    },
    Spec {
        kind: AttributeKind::AutoKey,
        name: "auto_key",
        targets: ENUM,
        min_args: 0,
        max_args: 1,
    },
    Spec {
        kind: AttributeKind::DefaultType,
        name: "default_type",
        targets: ENUM,
        min_args: 1,
        max_args: 1,
    },
    Spec {
        kind: AttributeKind::Inline,
        name: "inline",
        targets: FN,
        min_args: 0,
        max_args: 0,
    },
    Spec {
        kind: AttributeKind::Run,
        name: "run",
        targets: FN,
        min_args: 1,
        max_args: 1,
    },
    Spec {
        kind: AttributeKind::ReprC,
        name: "repr",
        targets: STRUCT,
        min_args: 1,
        max_args: 1,
    },
    Spec {
        kind: AttributeKind::Packed,
        name: "packed",
        targets: STRUCT,
        min_args: 0,
        max_args: 0,
    },
    Spec {
        kind: AttributeKind::ExternName,
        name: "extern_name",
        targets: FN,
        min_args: 1,
        max_args: 1,
    },
    Spec {
        kind: AttributeKind::Deprecated,
        name: "deprecated",
        targets: STRUCT_FN_ENUM,
        min_args: 0,
        max_args: 1,
    },
    Spec {
        kind: AttributeKind::MustUse,
        name: "must_use",
        targets: &[AttributeTarget::Fn, AttributeTarget::Struct],
        min_args: 0,
        max_args: 0,
    },
    Spec {
        kind: AttributeKind::Test,
        name: "test",
        targets: FN,
        min_args: 0,
        max_args: 0,
    },
];

pub struct AttributeRegistry;

impl AttributeRegistry {
    pub fn resolve(name: &str) -> Option<AttributeKind> {
        SPECS.iter().find(|s| s.name == name).map(|s| s.kind)
    }
    pub fn name(kind: AttributeKind) -> &'static str {
        SPECS
            .iter()
            .find(|s| s.kind == kind)
            .map_or("unknown", |s| s.name)
    }
    pub fn has(attributes: &[Attribute], kind: AttributeKind) -> bool {
        attributes
            .iter()
            .any(|a| Self::resolve(&a.name) == Some(kind))
    }

    pub fn validate(attributes: &[Attribute], target: AttributeTarget) -> Result<(), String> {
        for a in attributes {
            let Some(spec) = SPECS.iter().find(|s| s.name == a.name) else {
                return Err(Self::diagnostic(
                    a,
                    format!("unknown attribute '#[{}]'", a.name),
                ));
            };
            if !spec.targets.contains(&target) {
                return Err(Self::diagnostic(
                    a,
                    format!("attribute '#[{}]' is not valid on {:?}", spec.name, target),
                ));
            }
            if a.args.len() < spec.min_args || a.args.len() > spec.max_args {
                return Err(Self::diagnostic(
                    a,
                    format!(
                        "attribute '#[{}]' expects {}..={} argument(s), got {}",
                        spec.name,
                        spec.min_args,
                        spec.max_args,
                        a.args.len()
                    ),
                ));
            }
            if spec.kind == AttributeKind::ReprC
                && !matches!(a.args.first(), Some(Expr::Identifier(v)) if v == "C")
            {
                return Err(Self::diagnostic(
                    a,
                    "#[repr] currently accepts only repr(C)".into(),
                ));
            }
            if spec.kind == AttributeKind::AutoKey
                && a.args.first().is_some_and(
                    |arg| !matches!(arg, Expr::Identifier(v) if v == "lower" || v == "upper"),
                )
            {
                return Err(Self::diagnostic(
                    a,
                    "#[auto_key] accepts only lower or upper".into(),
                ));
            }
            if spec.kind == AttributeKind::ExternName
                && !matches!(a.args.first(), Some(Expr::LiteralString(v)) if !v.is_empty())
            {
                return Err(Self::diagnostic(
                    a,
                    "#[extern_name] requires a non-empty string literal".into(),
                ));
            }
            if spec.kind == AttributeKind::Deprecated
                && a.args
                    .first()
                    .is_some_and(|arg| !matches!(arg, Expr::LiteralString(_)))
            {
                return Err(Self::diagnostic(
                    a,
                    "#[deprecated] requires an optional string literal".into(),
                ));
            }
        }
        Ok(())
    }
    pub fn run_target(a: &Attribute) -> Option<&str> {
        match Self::resolve(&a.name) {
            Some(AttributeKind::Run) => match a.args.first() {
                Some(Expr::Identifier(s) | Expr::LiteralString(s)) => Some(s),
                _ => None,
            },
            Some(AttributeKind::Test) => Some("test"),
            _ => None,
        }
    }
    pub fn validate_main(name: &str, attributes: &[Attribute]) -> Result<(), String> {
        if name == "main" {
            for a in attributes {
                if matches!(
                    Self::resolve(&a.name),
                    Some(
                        AttributeKind::Abstract
                            | AttributeKind::Override
                            | AttributeKind::Instance
                            | AttributeKind::Run
                            | AttributeKind::Test
                    )
                ) {
                    return Err(Self::diagnostic(
                        a,
                        format!("attribute '#[{}]' is forbidden on fn main", a.name),
                    ));
                }
            }
        }
        Ok(())
    }
    fn diagnostic(a: &Attribute, message: String) -> String {
        format!(
            "Semantic Error: {} (span {}..{})",
            message, a.span.lo, a.span.hi
        )
    }
}

/// Resolve declaration attributes after parsing and before semantic analysis.
pub fn evaluate_attributes(ast: &mut [Stmt]) -> Result<(), String> {
    let mut aliases = std::collections::HashMap::new();
    for stmt in ast.iter() {
        if let Stmt::Declaration(decl) = stmt {
            collect_attribute_aliases(decl, &mut aliases);
        }
    }
    if !aliases.is_empty() {
        for stmt in ast.iter_mut() {
            if let Stmt::Declaration(decl) = stmt {
                expand_decl_aliases(decl, &aliases)?;
            }
        }
    }

    let mut sealed_macros = std::collections::HashMap::new();
    for stmt in ast.iter() {
        if let Stmt::Declaration(Decl::MacroDecl {
            name, attributes, ..
        }) = stmt
        {
            if let Some((_, sealed_span)) = sealed_macros.get(name) {
                let span = attributes
                    .iter()
                    .find(|a| AttributeRegistry::resolve(&a.name) == Some(AttributeKind::Sealed))
                    .map(|a| a.span)
                    .unwrap_or(*sealed_span);
                return Err(format!(
                    "Semantic Error: macro '{}' cannot overload a #[sealed] macro (span {}..{})",
                    name, span.lo, span.hi
                ));
            }
            if let Some(sealed) = attributes
                .iter()
                .find(|a| AttributeRegistry::resolve(&a.name) == Some(AttributeKind::Sealed))
            {
                sealed_macros.insert(name.clone(), ((), sealed.span));
            }
        }
    }
    for stmt in ast {
        if let Stmt::Declaration(decl) = stmt {
            evaluate_decl(decl, false)?;
        }
    }
    Ok(())
}

fn collect_attribute_aliases(
    decl: &Decl,
    aliases: &mut std::collections::HashMap<String, Vec<Attribute>>,
) {
    match decl {
        Decl::DefineDecl {
            name,
            attribute_alias,
            ..
        } if !attribute_alias.is_empty() => {
            aliases.insert(name.clone(), attribute_alias.clone());
        }
        Decl::NamespaceDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
            for item in decls {
                collect_attribute_aliases(item, aliases);
            }
        }
        _ => {}
    }
}

fn expand_attribute_list(
    attributes: &mut Vec<Attribute>,
    aliases: &std::collections::HashMap<String, Vec<Attribute>>,
    visiting: &mut std::collections::HashSet<String>,
) -> Result<(), String> {
    let original = std::mem::take(attributes);
    for attr in original {
        if attr.args.is_empty()
            && let Some(expanded) = aliases.get(&attr.name)
        {
            if !visiting.insert(attr.name.clone()) {
                return Err(format!(
                    "Semantic Error: cyclic attribute alias '{}' (span {}..{})",
                    attr.name, attr.span.lo, attr.span.hi
                ));
            }
            let mut nested = expanded.clone();
            expand_attribute_list(&mut nested, aliases, visiting)?;
            visiting.remove(&attr.name);
            attributes.extend(nested);
            continue;
        }
        attributes.push(attr);
    }
    Ok(())
}

fn expand_decl_aliases(
    decl: &mut Decl,
    aliases: &std::collections::HashMap<String, Vec<Attribute>>,
) -> Result<(), String> {
    let mut visiting = std::collections::HashSet::new();
    match decl {
        Decl::StructDecl {
            attributes,
            public_block,
            private_block,
            handle_block,
            static_block,
            ..
        } => {
            expand_attribute_list(attributes, aliases, &mut visiting)?;
            for member in public_block
                .iter_mut()
                .chain(private_block)
                .chain(handle_block)
                .chain(static_block)
            {
                expand_decl_aliases(member, aliases)?;
            }
        }
        Decl::ImplDecl {
            attributes,
            methods,
            handle_block,
            static_block,
            ..
        } => {
            expand_attribute_list(attributes, aliases, &mut visiting)?;
            for member in methods.iter_mut().chain(handle_block).chain(static_block) {
                expand_decl_aliases(member, aliases)?;
            }
        }
        Decl::FnDecl { attributes, .. }
        | Decl::EnumDecl { attributes, .. }
        | Decl::MacroDecl { attributes, .. }
        | Decl::DefineDecl { attributes, .. } => {
            expand_attribute_list(attributes, aliases, &mut visiting)?;
        }
        Decl::NamespaceDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
            for item in decls {
                expand_decl_aliases(item, aliases)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn evaluate_decl(decl: &mut Decl, in_impl: bool) -> Result<(), String> {
    match decl {
        Decl::StructDecl {
            attributes,
            repr_c,
            is_packed,
            deprecated,
            must_use,
            public_block,
            private_block,
            handle_block,
            static_block,
            ..
        } => {
            AttributeRegistry::validate(attributes, AttributeTarget::Struct)?;
            *repr_c = AttributeRegistry::has(attributes, AttributeKind::ReprC);
            *is_packed = AttributeRegistry::has(attributes, AttributeKind::Packed);
            *deprecated = deprecated_value(attributes);
            *must_use = AttributeRegistry::has(attributes, AttributeKind::MustUse);
            for member in public_block
                .iter_mut()
                .chain(private_block)
                .chain(handle_block)
                .chain(static_block)
            {
                evaluate_decl(member, true)?;
            }
        }
        Decl::ImplDecl {
            attributes,
            methods,
            handle_block,
            static_block,
            ..
        } => {
            AttributeRegistry::validate(attributes, AttributeTarget::Impl)?;
            for member in methods.iter_mut().chain(handle_block).chain(static_block) {
                evaluate_decl(member, true)?;
            }
        }
        Decl::FnDecl {
            name,
            attributes,
            is_inline,
            is_instance,
            extern_name,
            deprecated,
            must_use,
            is_abstract,
            ..
        } => {
            let target = if in_impl {
                AttributeTarget::ImplFn
            } else {
                AttributeTarget::Fn
            };
            AttributeRegistry::validate(attributes, target)?;
            AttributeRegistry::validate_main(name, attributes)?;
            *is_inline = AttributeRegistry::has(attributes, AttributeKind::Inline);
            *is_instance = AttributeRegistry::has(attributes, AttributeKind::Instance);
            *extern_name = attributes
                .iter()
                .find(|a| AttributeRegistry::resolve(&a.name) == Some(AttributeKind::ExternName))
                .and_then(|a| match a.args.first() {
                    Some(Expr::LiteralString(s)) => Some(s.clone()),
                    _ => None,
                });
            *deprecated = deprecated_value(attributes);
            *must_use = AttributeRegistry::has(attributes, AttributeKind::MustUse);
            *is_abstract = AttributeRegistry::has(attributes, AttributeKind::Abstract);
        }
        Decl::EnumDecl {
            attributes,
            deprecated,
            variants,
            underlying_type,
            ..
        } => {
            AttributeRegistry::validate(attributes, AttributeTarget::Enum)?;
            *deprecated = deprecated_value(attributes);
            if let Some(a) = attributes
                .iter()
                .find(|a| AttributeRegistry::resolve(&a.name) == Some(AttributeKind::AutoKey))
            {
                if !matches!(underlying_type, Some(BaseType::Str)) {
                    return Err(diagnostic_placeholder(
                        a,
                        "#[auto_key] requires an enum with ': str' backing type",
                    ));
                }
                let mode = a.args.first().and_then(|arg| match arg {
                    Expr::Identifier(s) | Expr::LiteralString(s) => Some(s.as_str()),
                    _ => None,
                });
                for variant in variants.iter_mut() {
                    if !matches!(variant.discriminant, Some(Expr::LiteralString(_))) {
                        let key = match mode {
                            Some("lower") => variant.name.to_lowercase(),
                            Some("upper") => variant.name.to_uppercase(),
                            _ => variant.name.clone(),
                        };
                        variant.discriminant = Some(Expr::LiteralString(key));
                    }
                }
            }
            if let Some(a) = attributes
                .iter()
                .find(|a| AttributeRegistry::resolve(&a.name) == Some(AttributeKind::DefaultType))
            {
                let Some(arg) = a.args.first() else {
                    return Err(diagnostic_placeholder(a, "#[default_type] requires a type"));
                };
                let type_name = match arg {
                    Expr::Identifier(s) | Expr::LiteralString(s) => s,
                    _ => {
                        return Err(diagnostic_placeholder(
                            a,
                            "#[default_type] argument must be a type name",
                        ));
                    }
                };
                let ty = BaseType::from_str(type_name);
                for variant in variants.iter_mut() {
                    if matches!(variant.payload, EnumVariantPayload::None) && !variant.is_default {
                        variant.payload = EnumVariantPayload::Tuple(vec![ty.clone()]);
                        variant.data_type = Some(ty.clone());
                    }
                }
            }
        }
        Decl::MacroDecl {
            attributes, sealed, ..
        } => {
            AttributeRegistry::validate(attributes, AttributeTarget::Macro)?;
            *sealed |= AttributeRegistry::has(attributes, AttributeKind::Sealed);
        }
        Decl::DefineDecl { attributes, .. } => {
            AttributeRegistry::validate(attributes, AttributeTarget::Define)?
        }
        Decl::NamespaceDecl { decls, .. } => {
            for item in decls {
                evaluate_decl(item, false)?;
            }
        }
        Decl::CompileDecl { decls, .. } => {
            for item in decls {
                evaluate_decl(item, false)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn deprecated_value(attributes: &[Attribute]) -> Option<Option<String>> {
    attributes
        .iter()
        .find(|a| AttributeRegistry::resolve(&a.name) == Some(AttributeKind::Deprecated))
        .map(|a| match a.args.first() {
            Some(Expr::LiteralString(reason)) => Some(reason.clone()),
            _ => None,
        })
}
fn diagnostic_placeholder(a: &Attribute, message: &str) -> String {
    format!(
        "Semantic Error: {} (span {}..{})",
        message, a.span.lo, a.span.hi
    )
}
