use crate::frontend::parser::ast::{
    Attribute, BaseType, Decl, EitherBlock, EnumVariantPayload, Expr, Stmt,
};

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

const SPECS: &[Spec] = &[
    Spec {
        kind: AttributeKind::Extend,
        name: "extend",
        targets: STRUCT,
        min_args: 1,
        max_args: 1,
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
        targets: &[AttributeTarget::ImplFn, AttributeTarget::Macro],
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
        targets: &[
            AttributeTarget::Struct,
            AttributeTarget::Fn,
            AttributeTarget::ImplFn,
            AttributeTarget::Enum,
        ],
        min_args: 0,
        max_args: 1,
    },
    Spec {
        kind: AttributeKind::MustUse,
        name: "must_use",
        targets: &[
            AttributeTarget::Fn,
            AttributeTarget::ImplFn,
            AttributeTarget::Struct,
        ],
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

/// Resolve all declarations' built-in attributes before semantic analysis or code generation.
pub fn evaluate_program_attributes(asts: &mut [&mut Vec<Stmt>]) -> Result<(), String> {
    for ast in asts.iter_mut() {
        evaluate_attributes_local(ast.as_mut_slice())?;
    }
    let mut structs = std::collections::HashMap::new();
    for ast in asts.iter() {
        collect_struct_decls(ast.as_slice(), &mut structs);
    }
    let mut cache = std::collections::HashMap::new();
    for ast in asts.iter_mut() {
        flatten_structs(ast.as_mut_slice(), &structs, &mut cache)?;
    }
    lower_inherited_impls(asts, &structs)?;
    emit_attribute_usage_warnings(asts);
    for ast in asts.iter_mut() {
        clear_builtin_attributes(ast.as_mut_slice());
    }
    Ok(())
}

fn evaluate_attributes_local(ast: &mut [Stmt]) -> Result<(), String> {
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
            protected_block,
            handle_block,
            static_block,
            ..
        } => {
            expand_attribute_list(attributes, aliases, &mut visiting)?;
            for member in public_block
                .iter_mut()
                .chain(private_block)
                .chain(protected_block)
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
            parent,
            repr_c,
            is_packed,
            deprecated,
            must_use,
            public_block,
            private_block,
            protected_block,
            handle_block,
            static_block,
            ..
        } => {
            AttributeRegistry::validate(attributes, AttributeTarget::Struct)?;
            *parent = attributes
                .iter()
                .find(|attribute| {
                    AttributeRegistry::resolve(&attribute.name) == Some(AttributeKind::Extend)
                })
                .and_then(|attribute| attribute.args.first())
                .and_then(attribute_type_name);
            *repr_c = AttributeRegistry::has(attributes, AttributeKind::ReprC);
            *is_packed = AttributeRegistry::has(attributes, AttributeKind::Packed);
            *deprecated = deprecated_value(attributes);
            *must_use = AttributeRegistry::has(attributes, AttributeKind::MustUse);
            for member in public_block
                .iter_mut()
                .chain(private_block)
                .chain(protected_block)
                .chain(handle_block)
                .chain(static_block)
            {
                evaluate_decl(member, false)?;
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
            if AttributeRegistry::has(attributes, AttributeKind::Instance) {
                *is_instance = true;
            }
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

fn attribute_type_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Identifier(name) => Some(name.clone()),
        Expr::LiteralString(name) => Some(name.clone()),
        Expr::NamespaceAccess {
            namespace,
            property,
        } => match &**property {
            Expr::Identifier(name) => Some(format!("{}::{}", namespace, name)),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Clone, Default)]
struct FlatMembers {
    public: Vec<Decl>,
    private: Vec<Decl>,
    protected: Vec<Decl>,
    layout_fields: Vec<Decl>,
}

fn collect_struct_decls(stmts: &[Stmt], out: &mut std::collections::HashMap<String, Decl>) {
    for stmt in stmts {
        let Stmt::Declaration(decl) = stmt else {
            continue;
        };
        match decl {
            Decl::StructDecl { name, .. } => {
                out.insert(name.clone(), decl.clone());
            }
            Decl::NamespaceDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
                for nested in decls {
                    if let Decl::StructDecl { name, .. } = nested {
                        out.insert(name.clone(), nested.clone());
                    }
                }
            }
            _ => {}
        }
    }
}

fn field_names(members: &[Decl]) -> std::collections::HashSet<String> {
    members
        .iter()
        .filter_map(|member| match member {
            Decl::VarDecl { name, .. } | Decl::ArrayDecl { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

fn own_method_names(members: &[Decl]) -> std::collections::HashSet<String> {
    members
        .iter()
        .filter_map(|member| match member {
            Decl::FnDecl { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

fn inherited_members(parent: &[Decl], own: &[Decl]) -> Vec<Decl> {
    let own_methods = own_method_names(own);
    parent
        .iter()
        .filter(|member| match member {
            Decl::FnDecl { name, .. } => !own_methods.contains(name),
            _ => true,
        })
        .cloned()
        .collect()
}

fn resolve_flat_members(
    name: &str,
    structs: &std::collections::HashMap<String, Decl>,
    cache: &mut std::collections::HashMap<String, FlatMembers>,
    visiting: &mut std::collections::HashSet<String>,
) -> Result<FlatMembers, String> {
    if let Some(flat) = cache.get(name) {
        return Ok(flat.clone());
    }
    if !visiting.insert(name.to_string()) {
        return Err(format!(
            "Compile-time Error: cyclic #[extend] chain involving '{}'",
            name
        ));
    }
    let Some(Decl::StructDecl {
        parent,
        public_block,
        private_block,
        protected_block,
        layout_fields,
        ..
    }) = structs.get(name)
    else {
        return Err(format!(
            "Compile-time Error: #[extend] target '{}' is not a struct",
            name
        ));
    };
    let parent = if let Some(parent_name) = parent {
        Some(resolve_flat_members(parent_name, structs, cache, visiting)?)
    } else {
        None
    };
    let inherited = parent.unwrap_or_default();
    let inherited_fields = field_names(&inherited.public)
        .into_iter()
        .chain(field_names(&inherited.private))
        .chain(field_names(&inherited.protected))
        .collect::<std::collections::HashSet<_>>();
    let mut child_fields = field_names(public_block)
        .into_iter()
        .chain(field_names(private_block))
        .chain(field_names(protected_block));
    if let Some(collision) = child_fields.find(|field| inherited_fields.contains(field)) {
        return Err(format!(
            "Compile-time Error: field '{}' collides with an inherited field in '{}'",
            collision, name
        ));
    }
    let flat = FlatMembers {
        public: inherited_members(&inherited.public, public_block)
            .into_iter()
            .chain(public_block.iter().cloned())
            .collect(),
        private: inherited_members(&inherited.private, private_block)
            .into_iter()
            .chain(private_block.iter().cloned())
            .collect(),
        protected: inherited_members(&inherited.protected, protected_block)
            .into_iter()
            .chain(protected_block.iter().cloned())
            .collect(),
        layout_fields: inherited
            .layout_fields
            .iter()
            .cloned()
            .chain(layout_fields.iter().cloned())
            .collect(),
    };
    visiting.remove(name);
    cache.insert(name.to_string(), flat.clone());
    Ok(flat)
}

fn flatten_structs(
    stmts: &mut [Stmt],
    structs: &std::collections::HashMap<String, Decl>,
    cache: &mut std::collections::HashMap<String, FlatMembers>,
) -> Result<(), String> {
    for stmt in stmts {
        let Stmt::Declaration(decl) = stmt else {
            continue;
        };
        if let Decl::StructDecl {
            name,
            parent: Some(parent_name),
            public_block,
            private_block,
            protected_block,
            layout_fields,
            ..
        } = decl
        {
            resolve_flat_members(name, structs, cache, &mut std::collections::HashSet::new())?;
            let parent = resolve_flat_members(
                parent_name,
                structs,
                cache,
                &mut std::collections::HashSet::new(),
            )?;
            let own_public = public_block.clone();
            let own_private = private_block.clone();
            let own_protected = protected_block.clone();
            let own_layout = layout_fields.clone();
            *layout_fields = parent.layout_fields.into_iter().chain(own_layout).collect();
            *public_block = inherited_members(&parent.public, &own_public)
                .into_iter()
                .chain(own_public)
                .collect();
            *private_block = inherited_members(&parent.private, &own_private)
                .into_iter()
                .chain(own_private)
                .collect();
            *protected_block = inherited_members(&parent.protected, &own_protected)
                .into_iter()
                .chain(own_protected)
                .collect();
        }
    }
    Ok(())
}

fn collect_impl_methods(stmts: &[Stmt], out: &mut std::collections::HashMap<String, Vec<Decl>>) {
    for stmt in stmts {
        let Stmt::Declaration(decl) = stmt else {
            continue;
        };
        match decl {
            Decl::ImplDecl {
                target, methods, ..
            } => {
                out.entry(target.clone())
                    .or_default()
                    .extend(methods.iter().cloned());
            }
            Decl::NamespaceDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
                let nested_stmts = decls
                    .iter()
                    .cloned()
                    .map(Stmt::Declaration)
                    .collect::<Vec<_>>();
                collect_impl_methods(&nested_stmts, out);
            }
            _ => {}
        }
    }
}

fn method_name(decl: &Decl) -> Option<&str> {
    match decl {
        Decl::FnDecl { name, .. } => Some(name),
        _ => None,
    }
}

fn method_attribute(decl: &Decl, kind: AttributeKind) -> bool {
    matches!(decl, Decl::FnDecl { attributes, .. } if AttributeRegistry::has(attributes, kind))
}

fn resolve_impl_methods(
    target: &str,
    structs: &std::collections::HashMap<String, Decl>,
    own_methods: &std::collections::HashMap<String, Vec<Decl>>,
    cache: &mut std::collections::HashMap<String, Vec<Decl>>,
    visiting: &mut std::collections::HashSet<String>,
) -> Result<Vec<Decl>, String> {
    if let Some(methods) = cache.get(target) {
        return Ok(methods.clone());
    }
    if !visiting.insert(target.to_string()) {
        return Err(format!(
            "Compile-time Error: cyclic #[extend] chain involving '{}'",
            target
        ));
    }
    let Some(Decl::StructDecl { parent, .. }) = structs.get(target) else {
        return Err(format!(
            "Compile-time Error: #[extend] target '{}' is not a struct",
            target
        ));
    };
    let mut inherited = if let Some(parent) = parent {
        resolve_impl_methods(parent, structs, own_methods, cache, visiting)?
    } else {
        Vec::new()
    }
    .into_iter()
    .filter(|method| method_name(method) != Some("init"))
    .collect::<Vec<_>>();
    let own = own_methods.get(target).cloned().unwrap_or_default();
    for method in &own {
        let Some(name) = method_name(method) else {
            continue;
        };
        if name == "init" {
            continue;
        }
        let inherited_index = inherited
            .iter()
            .position(|candidate| method_name(candidate) == Some(name));
        let has_override = method_attribute(method, AttributeKind::Override);
        if let Some(index) = inherited_index {
            if !has_override {
                return Err(format!(
                    "Compile-time Error: method '{}' overrides an inherited method and requires #[override]",
                    name
                ));
            }
            if method_attribute(&inherited[index], AttributeKind::Sealed) {
                return Err(format!(
                    "Compile-time Error: method '{}' is sealed and cannot be overridden",
                    name
                ));
            }
            inherited.remove(index);
        } else if has_override {
            return Err(format!(
                "Compile-time Error: method '{}' has #[override] but no inherited method exists",
                name
            ));
        }
    }
    if let Some(abstract_method) = inherited.iter().find(|method| {
        matches!(
            method,
            Decl::FnDecl {
                is_abstract: true,
                ..
            }
        )
    }) {
        let name = method_name(abstract_method).unwrap_or("<unknown>");
        return Err(format!(
            "Compile-time Error: struct '{}' must implement abstract method '{}'",
            target, name
        ));
    }
    inherited.extend(own);
    visiting.remove(target);
    cache.insert(target.to_string(), inherited.clone());
    Ok(inherited)
}

fn append_inherited_methods(stmts: &mut Vec<Stmt>, target: &str, methods: Vec<Decl>) {
    if methods.is_empty() {
        return;
    }
    for stmt in stmts.iter_mut() {
        if let Stmt::Declaration(Decl::ImplDecl {
            target: impl_target,
            methods: impl_methods,
            ..
        }) = stmt
            && impl_target == target
        {
            impl_methods.extend(methods);
            return;
        }
    }
    stmts.push(Stmt::Declaration(Decl::ImplDecl {
        attributes: Vec::new(),
        target: target.to_string(),
        target_generics: Vec::new(),
        is_handle_impl: false,
        methods,
        handle_block: Vec::new(),
        static_block: Vec::new(),
    }));
}

fn rewrite_super_calls(
    expr: &mut Expr,
    parent: &str,
    helper_names: &std::collections::HashMap<String, String>,
) {
    match expr {
        Expr::Call { callee, args, .. } => {
            if let Expr::NamespaceAccess {
                namespace,
                property,
            } = &**callee
                && namespace == parent
                && let Expr::Identifier(method) = &**property
                && let Some(helper) = helper_names.get(method)
            {
                **callee = Expr::PropertyAccess {
                    object: Box::new(Expr::This),
                    property: helper.clone(),
                };
                if args.first().is_some_and(|arg| {
                    matches!(arg, Expr::This)
                        || matches!(arg, Expr::Identifier(name) if name == "this")
                }) {
                    args.remove(0);
                }
            } else {
                rewrite_super_calls(callee, parent, helper_names);
            }
            for arg in args {
                rewrite_super_calls(arg, parent, helper_names);
            }
        }
        Expr::BinaryOp { left, right, .. } => {
            rewrite_super_calls(left, parent, helper_names);
            rewrite_super_calls(right, parent, helper_names);
        }
        Expr::PropertyAccess { object, .. }
        | Expr::UnaryOp {
            operand: object, ..
        } => rewrite_super_calls(object, parent, helper_names),
        Expr::NamespaceAccess { property, .. } => {
            rewrite_super_calls(property, parent, helper_names)
        }
        Expr::ArrayLiteral(items) => {
            for item in items {
                rewrite_super_calls(item, parent, helper_names);
            }
        }
        _ => {}
    }
}

fn rewrite_super_stmt(
    stmt: &mut Stmt,
    parent: &str,
    helpers: &std::collections::HashMap<String, String>,
) {
    match stmt {
        Stmt::ReturnStmt(Some(expr))
        | Stmt::CallStmt(expr)
        | Stmt::ExpressionStmt(expr)
        | Stmt::ThrowStmt(expr) => rewrite_super_calls(expr, parent, helpers),
        Stmt::ReassignStmt { target, value, .. } => {
            rewrite_super_calls(target, parent, helpers);
            rewrite_super_calls(value, parent, helpers);
        }
        Stmt::Declaration(Decl::VarDecl { value, .. }) => {
            rewrite_super_calls(value, parent, helpers)
        }
        Stmt::Block(items) | Stmt::ThisBlock(items) | Stmt::Splice(items) => {
            for item in items {
                rewrite_super_stmt(item, parent, helpers);
            }
        }
        Stmt::IfStmt {
            condition,
            then_block,
            else_block,
        } => {
            rewrite_super_calls(condition, parent, helpers);
            for item in then_block {
                rewrite_super_stmt(item, parent, helpers);
            }
            if let Some(items) = else_block {
                for item in items {
                    rewrite_super_stmt(item, parent, helpers);
                }
            }
        }
        _ => {}
    }
}

fn lower_inherited_impls(
    asts: &mut [&mut Vec<Stmt>],
    structs: &std::collections::HashMap<String, Decl>,
) -> Result<(), String> {
    let mut own_methods = std::collections::HashMap::new();
    for ast in asts.iter() {
        collect_impl_methods(ast.as_slice(), &mut own_methods);
    }
    let mut cache = std::collections::HashMap::new();
    let targets = structs.keys().cloned().collect::<Vec<_>>();
    let mut inherited_by_target = std::collections::HashMap::new();
    let mut super_helpers_by_target = std::collections::HashMap::new();
    for target in targets {
        let Some(Decl::StructDecl {
            parent: Some(parent),
            ..
        }) = structs.get(&target)
        else {
            continue;
        };
        let parent_methods = resolve_impl_methods(
            parent,
            structs,
            &own_methods,
            &mut cache,
            &mut std::collections::HashSet::new(),
        )?;
        resolve_impl_methods(
            &target,
            structs,
            &own_methods,
            &mut cache,
            &mut std::collections::HashSet::new(),
        )?;
        let own_names = own_methods
            .get(&target)
            .into_iter()
            .flatten()
            .filter_map(method_name)
            .collect::<std::collections::HashSet<_>>();
        let mut inherited = parent_methods
            .iter()
            .filter(|method| {
                method_name(method).is_some_and(|name| name != "init" && !own_names.contains(name))
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut super_helpers = std::collections::HashMap::new();
        for own in own_methods.get(&target).into_iter().flatten() {
            let Some(method_ident) = method_name(own) else {
                continue;
            };
            if method_ident == "init" {
                continue;
            }
            if !method_attribute(own, AttributeKind::Override) {
                continue;
            }
            let Some(base_method) = parent_methods
                .iter()
                .find(|candidate| method_name(candidate) == Some(method_ident))
            else {
                continue;
            };
            let helper_name = format!(
                "fastlang_base_{}_{}",
                parent.replace("::", "_"),
                method_ident
            );
            let mut helper = base_method.clone();
            if let Decl::FnDecl { name, .. } = &mut helper {
                *name = helper_name.clone();
            }
            super_helpers.insert(method_ident.to_string(), helper_name);
            inherited.push(helper);
        }
        if !inherited.is_empty() {
            inherited_by_target.insert(target.clone(), inherited);
        }
        if !super_helpers.is_empty() {
            super_helpers_by_target.insert(target, (parent.clone(), super_helpers));
        }
    }
    for ast in asts.iter_mut() {
        for (target, methods) in &inherited_by_target {
            if ast.iter().any(|stmt| matches!(stmt, Stmt::Declaration(Decl::StructDecl { name, .. }) if name == target)) {
                append_inherited_methods(ast, target, methods.clone());
            }
        }
        for (target, (parent, helpers)) in &super_helpers_by_target {
            for stmt in ast.iter_mut() {
                if let Stmt::Declaration(Decl::ImplDecl {
                    target: impl_target,
                    methods,
                    ..
                }) = stmt
                    && impl_target == target
                {
                    for method in methods {
                        if let Decl::FnDecl { body, .. } = method {
                            for statement in body {
                                rewrite_super_stmt(statement, parent, helpers);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn collect_attribute_symbols(
    stmts: &[Stmt],
    deprecated: &mut std::collections::HashMap<String, Option<String>>,
    must_use: &mut std::collections::HashSet<String>,
) {
    for stmt in stmts {
        let Stmt::Declaration(decl) = stmt else {
            continue;
        };
        match decl {
            Decl::FnDecl {
                name,
                deprecated: reason,
                must_use: needs_use,
                ..
            } => {
                if let Some(reason) = reason {
                    deprecated.insert(name.clone(), reason.clone());
                }
                if *needs_use {
                    must_use.insert(name.clone());
                }
            }
            Decl::StructDecl {
                name,
                deprecated: reason,
                must_use: needs_use,
                ..
            } => {
                if let Some(reason) = reason {
                    deprecated.insert(name.clone(), reason.clone());
                }
                if *needs_use {
                    must_use.insert(name.clone());
                }
            }
            Decl::EnumDecl {
                name,
                deprecated: Some(reason),
                ..
            } => {
                deprecated.insert(name.clone(), reason.clone());
            }
            Decl::ImplDecl {
                target, methods, ..
            } => {
                for method in methods {
                    if let Decl::FnDecl {
                        name,
                        deprecated: reason,
                        must_use: needs_use,
                        ..
                    } = method
                    {
                        let key = format!("{}::{}", target, name);
                        if let Some(reason) = reason {
                            deprecated.insert(key.clone(), reason.clone());
                        }
                        if *needs_use {
                            must_use.insert(key);
                            must_use.insert(name.clone());
                        }
                    }
                }
            }
            Decl::NamespaceDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
                let nested = decls
                    .iter()
                    .cloned()
                    .map(Stmt::Declaration)
                    .collect::<Vec<_>>();
                collect_attribute_symbols(&nested, deprecated, must_use);
            }
            _ => {}
        }
    }
}

fn callee_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Identifier(name) => Some(name.clone()),
        Expr::NamespaceAccess {
            namespace,
            property,
        } => match &**property {
            Expr::Identifier(name) => Some(format!("{}::{}", namespace, name)),
            _ => None,
        },
        Expr::PropertyAccess { property, .. } => Some(property.clone()),
        _ => None,
    }
}

fn matches_attribute_name(symbols: &std::collections::HashSet<String>, name: &str) -> bool {
    symbols
        .iter()
        .any(|symbol| symbol == name || symbol.ends_with(&format!("::{}", name)))
}

fn warn_expr_calls(expr: &Expr, deprecated: &std::collections::HashMap<String, Option<String>>) {
    match expr {
        Expr::Call { callee, args, .. } => {
            if let Some(name) = callee_name(callee)
                && let Some((symbol, reason)) = deprecated.iter().find(|(symbol, _)| {
                    *symbol == &name || symbol.ends_with(&format!("::{}", name))
                })
            {
                let suffix = reason
                    .as_ref()
                    .map(|reason| format!(": {}", reason))
                    .unwrap_or_default();
                eprintln!("warning: use of deprecated '{}{}'", symbol, suffix);
            }
            warn_expr_calls(callee, deprecated);
            for arg in args {
                warn_expr_calls(arg, deprecated);
            }
        }
        Expr::ArrayLiteral(items) | Expr::HandleCall { args: items, .. } => {
            for item in items {
                warn_expr_calls(item, deprecated);
            }
            if let Expr::HandleCall { object, .. } = expr {
                warn_expr_calls(object, deprecated);
            }
        }
        Expr::ObjectLiteral(statements) | Expr::InPlaceBlock { body: statements } => {
            for statement in statements {
                warn_stmt_calls(statement, deprecated, &std::collections::HashSet::new());
            }
        }
        Expr::Instantiate { target, args } => {
            warn_expr_calls(target, deprecated);
            for arg in args {
                warn_expr_calls(arg, deprecated);
            }
        }
        Expr::ArrayAllocate { size, length, .. } => {
            warn_expr_calls(size, deprecated);
            if let Some(length) = length {
                warn_expr_calls(length, deprecated);
            }
        }
        Expr::New { target, .. }
        | Expr::UnaryOp {
            operand: target, ..
        }
        | Expr::QuestionMark(target)
        | Expr::Cast { expr: target, .. } => warn_expr_calls(target, deprecated),
        Expr::Spread { operand, .. } => warn_expr_calls(operand, deprecated),
        Expr::IndexAccess { object, indices } => {
            warn_expr_calls(object, deprecated);
            for index in indices {
                warn_expr_calls(index, deprecated);
            }
        }
        Expr::MacroCall { callee, args } => {
            warn_expr_calls(callee, deprecated);
            for arg in args {
                warn_expr_calls(arg, deprecated);
            }
        }
        Expr::PropertyAccess { object, .. } => warn_expr_calls(object, deprecated),
        Expr::NamespaceAccess { property, .. } => warn_expr_calls(property, deprecated),
        Expr::BinaryOp { left, right, .. } => {
            warn_expr_calls(left, deprecated);
            warn_expr_calls(right, deprecated);
        }
        Expr::PrefixUpdate { right, .. } => warn_expr_calls(right, deprecated),
        Expr::PostfixUpdate { left, .. } => warn_expr_calls(left, deprecated),
        Expr::Lambda { body, .. }
        | Expr::BlockExpr {
            statements: body, ..
        } => {
            for statement in body {
                warn_stmt_calls(statement, deprecated, &std::collections::HashSet::new());
            }
            if let Expr::BlockExpr {
                final_expr: Some(final_expr),
                ..
            } = expr
            {
                warn_expr_calls(final_expr, deprecated);
            }
        }
        Expr::IfExpr {
            condition,
            then_branch,
            else_branch,
        } => {
            warn_expr_calls(condition, deprecated);
            warn_expr_calls(then_branch, deprecated);
            warn_expr_calls(else_branch, deprecated);
        }
        _ => {}
    }
}

fn warn_stmt_calls(
    stmt: &Stmt,
    deprecated: &std::collections::HashMap<String, Option<String>>,
    must_use: &std::collections::HashSet<String>,
) {
    match stmt {
        Stmt::CallStmt(expr) | Stmt::ExpressionStmt(expr) => {
            if let Expr::Call { callee, .. } = expr
                && let Some(name) = callee_name(callee)
                && matches_attribute_name(must_use, &name)
            {
                eprintln!("warning: result of must-use '{}' is ignored", name);
            }
            warn_expr_calls(expr, deprecated);
        }
        Stmt::ReturnStmt(Some(expr)) | Stmt::ThrowStmt(expr) | Stmt::YieldStmt(Some(expr)) => {
            warn_expr_calls(expr, deprecated)
        }
        Stmt::ReassignStmt { target, value, .. } => {
            warn_expr_calls(target, deprecated);
            warn_expr_calls(value, deprecated);
        }
        Stmt::Declaration(Decl::VarDecl { value, .. }) => warn_expr_calls(value, deprecated),
        Stmt::Declaration(Decl::DestructureDecl { assignments, .. }) => {
            for (_, _, value) in assignments {
                warn_expr_calls(value, deprecated);
            }
        }
        Stmt::Declaration(Decl::ArrayDecl { length, value, .. }) => {
            warn_expr_calls(length, deprecated);
            warn_expr_calls(value, deprecated);
        }
        Stmt::Block(items) | Stmt::ThisBlock(items) | Stmt::Splice(items) => {
            for item in items {
                warn_stmt_calls(item, deprecated, must_use);
            }
        }
        Stmt::CompileValidation { body, args } => {
            for arg in args {
                warn_expr_calls(arg, deprecated);
            }
            for item in body {
                warn_stmt_calls(item, deprecated, must_use);
            }
        }
        Stmt::CaseStmt { option, set, body } => {
            warn_expr_calls(option, deprecated);
            warn_expr_calls(set, deprecated);
            for item in body {
                warn_stmt_calls(item, deprecated, must_use);
            }
        }
        Stmt::SwitchStmt {
            condition, cases, ..
        } => {
            warn_expr_calls(condition, deprecated);
            for item in cases {
                warn_stmt_calls(item, deprecated, must_use);
            }
        }
        Stmt::ForIn {
            item_decl,
            iterable,
            body,
        } => {
            warn_stmt_calls(item_decl, deprecated, must_use);
            warn_expr_calls(iterable, deprecated);
            for item in body {
                warn_stmt_calls(item, deprecated, must_use);
            }
        }
        Stmt::TryCatchStmt { try_block, catches } => {
            for item in try_block {
                warn_stmt_calls(item, deprecated, must_use);
            }
            for catch in catches {
                for item in &catch.body {
                    warn_stmt_calls(item, deprecated, must_use);
                }
            }
        }
        Stmt::IfStmt {
            condition,
            then_block,
            else_block,
        } => {
            warn_expr_calls(condition, deprecated);
            for item in then_block {
                warn_stmt_calls(item, deprecated, must_use);
            }
            if let Some(items) = else_block {
                for item in items {
                    warn_stmt_calls(item, deprecated, must_use);
                }
            }
        }
        Stmt::LoopStmt { count, body } => {
            if let Some(count) = count {
                warn_expr_calls(count, deprecated);
            }
            warn_either_block(body, deprecated, must_use);
        }
        Stmt::WhileStmt { condition, body } => {
            warn_expr_calls(condition, deprecated);
            warn_either_block(body, deprecated, must_use);
        }
        Stmt::DoWhileStmt { body, condition } => {
            warn_either_block(body, deprecated, must_use);
            warn_expr_calls(condition, deprecated);
        }
        Stmt::ForStmt {
            init,
            condition,
            increment,
            body,
        } => {
            if let Some(init) = init {
                warn_stmt_calls(init, deprecated, must_use);
            }
            if let Some(condition) = condition {
                warn_expr_calls(condition, deprecated);
            }
            if let Some(increment) = increment {
                warn_stmt_calls(increment, deprecated, must_use);
            }
            warn_either_block(body, deprecated, must_use);
        }
        Stmt::ForInStmt {
            item,
            iterable,
            body,
        } => {
            warn_stmt_calls(item, deprecated, must_use);
            warn_expr_calls(iterable, deprecated);
            warn_either_block(body, deprecated, must_use);
        }
        Stmt::DelStmt { target, .. }
        | Stmt::GotoStmt(target)
        | Stmt::AddPropertyStmt { value: target, .. } => {
            warn_expr_calls(target, deprecated);
        }
        Stmt::Declaration(Decl::BlockDecl { statements, .. }) => {
            for item in statements {
                warn_stmt_calls(item, deprecated, must_use);
            }
        }
        _ => {}
    }
}

fn warn_either_block(
    block: &EitherBlock,
    deprecated: &std::collections::HashMap<String, Option<String>>,
    must_use: &std::collections::HashSet<String>,
) {
    if let EitherBlock::Inline(statements) = block {
        for statement in statements {
            warn_stmt_calls(statement, deprecated, must_use);
        }
    }
}

fn warn_decl_calls(
    decl: &Decl,
    deprecated: &std::collections::HashMap<String, Option<String>>,
    must_use: &std::collections::HashSet<String>,
) {
    match decl {
        Decl::FnDecl {
            body,
            labels,
            handle_block,
            ..
        } => {
            for statement in body {
                warn_stmt_calls(statement, deprecated, must_use);
            }
            for label in labels {
                if let Decl::LabelDecl { body, .. } = label {
                    for statement in body {
                        warn_stmt_calls(statement, deprecated, must_use);
                    }
                }
            }
            for handler in handle_block {
                warn_decl_calls(handler, deprecated, must_use);
            }
        }
        Decl::ImplDecl {
            methods,
            handle_block,
            static_block,
            ..
        } => {
            for member in methods.iter().chain(handle_block).chain(static_block) {
                warn_decl_calls(member, deprecated, must_use);
            }
        }
        Decl::StructDecl {
            public_block,
            private_block,
            protected_block,
            handle_block,
            static_block,
            ..
        } => {
            for member in public_block
                .iter()
                .chain(private_block)
                .chain(protected_block)
                .chain(handle_block)
                .chain(static_block)
            {
                warn_decl_calls(member, deprecated, must_use);
            }
        }
        Decl::NamespaceDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
            for member in decls {
                warn_decl_calls(member, deprecated, must_use);
            }
        }
        _ => {}
    }
}

fn emit_attribute_usage_warnings(asts: &[&mut Vec<Stmt>]) {
    let mut deprecated = std::collections::HashMap::new();
    let mut must_use = std::collections::HashSet::new();
    for ast in asts {
        collect_attribute_symbols(ast, &mut deprecated, &mut must_use);
    }
    for ast in asts {
        for stmt in ast.iter() {
            if let Stmt::Declaration(decl) = stmt {
                warn_decl_calls(decl, &deprecated, &must_use);
            }
        }
    }
}

fn clear_builtin_attributes(stmts: &mut [Stmt]) {
    fn clear_decl(decl: &mut Decl) {
        match decl {
            Decl::StructDecl {
                attributes,
                public_block,
                private_block,
                protected_block,
                handle_block,
                static_block,
                ..
            } => {
                attributes.retain(|a| AttributeRegistry::resolve(&a.name).is_none());
                for member in public_block
                    .iter_mut()
                    .chain(private_block)
                    .chain(protected_block)
                    .chain(handle_block)
                    .chain(static_block)
                {
                    clear_decl(member);
                }
            }
            Decl::ImplDecl {
                attributes,
                methods,
                handle_block,
                static_block,
                ..
            } => {
                attributes.retain(|a| AttributeRegistry::resolve(&a.name).is_none());
                for member in methods.iter_mut().chain(handle_block).chain(static_block) {
                    clear_decl(member);
                }
            }
            Decl::FnDecl {
                attributes,
                handle_block,
                ..
            }
            | Decl::EnumDecl {
                attributes,
                handle_block,
                ..
            } => {
                attributes.retain(|a| AttributeRegistry::resolve(&a.name).is_none());
                for member in handle_block {
                    clear_decl(member);
                }
            }
            Decl::MacroDecl { attributes, .. } | Decl::DefineDecl { attributes, .. } => {
                attributes.retain(|a| AttributeRegistry::resolve(&a.name).is_none())
            }
            Decl::NamespaceDecl { decls, .. } | Decl::CompileDecl { decls, .. } => {
                for member in decls {
                    clear_decl(member);
                }
            }
            _ => {}
        }
    }
    for stmt in stmts {
        if let Stmt::Declaration(decl) = stmt {
            clear_decl(decl);
        }
    }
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
