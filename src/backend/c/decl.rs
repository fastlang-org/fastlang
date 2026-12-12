//! Declaration collection and emission for the C99 backend.

use crate::backend::c::generator::{
    C99Generator, EnumDef, EnumVariantDef, FnSig, GenericEnumDef, StructDef,
};
use crate::backend::c::types;
use crate::frontend::parser::ast::*;

fn unsupported(feature: &str) -> String {
    format!("not supported by C99 backend yet: {}", feature)
}

/// Returns true when the type name is a FastLang primitive type that maps
/// directly to a C type (no methods needed in C99).
pub(crate) fn is_primitive_type_name(name: &str) -> bool {
    matches!(
        name,
        "int8"
            | "int16"
            | "int32"
            | "int64"
            | "int128"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "uint128"
            | "isize"
            | "usize"
            | "float32"
            | "float64"
            | "char"
            | "uchar"
            | "bool"
            | "str"
            | "ustr"
            | "void"
    )
}

impl C99Generator {
    pub(crate) fn inferred_parameter_type(&self, param: &Param) -> BaseType {
        let inferred = types::parameter_type(param);
        if !matches!(inferred, BaseType::Unknown | BaseType::Auto) {
            return inferred;
        }
        let Some(Expr::Call { callee, args, .. }) = param.default_value.as_ref() else {
            return inferred;
        };
        let function_name = match &**callee {
            Expr::Identifier(name) => name.as_str(),
            Expr::NamespaceAccess { property, .. } => match &**property {
                Expr::Identifier(name) => name.as_str(),
                _ => return inferred,
            },
            _ => return inferred,
        };
        self.resolve_fn_sig(function_name, args.len())
            .map(|signature| signature.ret.clone())
            .unwrap_or(inferred)
    }

    /// Phase A: walks top-level declarations collecting structs, function
    /// signatures, and extern prototypes.
    pub(crate) fn collect_decls(&mut self, ast: &[Stmt]) -> Result<(), String> {
        for stmt in ast {
            match stmt {
                Stmt::Declaration(decl) => self.collect_decl(decl)?,
                Stmt::Splice(stmts) => self.collect_decls(stmts)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Registers synthetic struct definitions for tuple types appearing in
    /// a signature/local type (deduped by synthetic name).
    pub(crate) fn register_tuple_structs(&mut self, ty: &BaseType) {
        match ty {
            BaseType::Tuple(fields) => {
                let name = ty.tuple_struct_name().unwrap();
                if !self.structs.iter().any(|s| s.name == name) {
                    self.structs.push(StructDef {
                        name: name.clone(),
                        fields: fields
                            .iter()
                            .enumerate()
                            .map(|(i, (label, t))| {
                                (
                                    label.clone().unwrap_or_else(|| format!("_{}", i)),
                                    t.clone(),
                                )
                            })
                            .collect(),
                        repr_c: false,
                        is_packed: false,
                        module: self.current_module.clone(),
                    });
                }
                for (_, t) in fields {
                    self.register_tuple_structs(t);
                }
            }
            BaseType::Array { base_type, .. } => self.register_tuple_structs(base_type),
            BaseType::RawPointer(t) | BaseType::Address(t) | BaseType::Type(t) => {
                self.register_tuple_structs(t)
            }
            BaseType::Generic(ts) => {
                for t in ts {
                    self.register_tuple_structs(t);
                }
            }
            _ => {}
        }
    }

    fn collect_decl(&mut self, decl: &Decl) -> Result<(), String> {
        match decl {
            Decl::NamespaceDecl { name, decls, .. } => {
                let saved = self.ns_prefix.clone();
                self.ns_prefix = format!("{}{}__", saved, name);
                for d in decls {
                    self.collect_decl(d)?;
                }
                self.ns_prefix = saved;
            }
            Decl::StructDecl {
                name,
                repr_c,
                is_packed,
                public_block,
                private_block,
                protected_block,
                layout_fields,
                handle_block,
                ..
            } => {
                let mut fields = Vec::new();
                let field_decls: Vec<&Decl> = if layout_fields.is_empty() {
                    public_block
                        .iter()
                        .chain(private_block.iter())
                        .chain(protected_block.iter())
                        .collect()
                } else {
                    layout_fields.iter().collect()
                };
                for b in field_decls {
                    match b {
                        Decl::VarDecl {
                            name: fname,
                            type_node,
                            ..
                        } => fields.push((fname.clone(), type_node.clone())),
                        Decl::ArrayDecl {
                            name: fname,
                            type_node,
                            ..
                        } => fields.push((fname.clone(), type_node.clone())),
                        _ => {}
                    }
                }
                self.structs.push(StructDef {
                    name: name.clone(),
                    fields,
                    repr_c: *repr_c,
                    is_packed: *is_packed,
                    module: self.current_module.clone(),
                });
                // Operator-overload (`handle`) methods are instance methods on
                // the struct, lowered to `Name__handle(Name* this, ...)`.
                self.collect_methods(name, handle_block)?;
            }
            Decl::ImplDecl {
                target,
                target_generics,
                methods,
                handle_block,
                static_block,
                ..
            } => {
                // Skip impl blocks for unsupported types (enums, blueprints
                // with generics), generic impl blocks (not implemented yet,
                // needs monomorphization), and primitive types (C99 uses C
                // operators directly).
                if self.unsupported_types.contains(target)
                    || !target_generics.is_empty()
                    || is_primitive_type_name(target)
                {
                    return Ok(());
                }
                self.collect_methods(target, methods)?;
                self.collect_methods(target, handle_block)?;
                self.collect_methods(target, static_block)?;
            }
            Decl::FnDecl {
                name,
                params,
                return_type,
                is_prototype,
                generics,
                extern_name,
                is_inline,
                visibility,
                body,
                labels,
                handle_block,
                ..
            } => {
                if !generics.is_empty() {
                    if !*is_prototype
                        && params.len() == 1
                        && params[0].is_variadic
                        && matches!(params[0].type_node, BaseType::GenericParam(_))
                    {
                        let key = format!("{}{}", self.ns_prefix, name);
                        self.generic_variadic_templates.insert(
                            key.clone(),
                            crate::backend::c::generator::GenericVariadicTemplate {
                                c_name: key,
                                base_name: name.clone(),
                                ns: self.ns_prefix.clone(),
                                module: self.current_module.clone(),
                                return_type: return_type.clone(),
                                params: params.clone(),
                                body: body.clone(),
                                labels: labels.clone(),
                                handle_block: handle_block.clone(),
                                is_inline: *is_inline,
                                is_public: *visibility == Visibility::Public,
                            },
                        );
                    }
                    return Ok(());
                }
                if *is_prototype {
                    // Body-less prototypes are declarations only; still register
                    // so calls resolve, but they have no body to emit.
                }
                let sig_params: Vec<(String, BaseType)> = params
                    .iter()
                    .map(|p| {
                        let param_type = self.inferred_parameter_type(p);
                        let signature_type = if p.is_variadic {
                            BaseType::Array {
                                base_type: Box::new(param_type),
                                size: Box::new(None),
                            }
                        } else {
                            param_type
                        };
                        (p.name.clone(), signature_type)
                    })
                    .collect();
                let default_values = params
                    .iter()
                    .map(|param| param.default_value.clone())
                    .collect();
                self.register_tuple_structs(return_type);
                for p in params {
                    self.register_tuple_structs(&p.type_node);
                }
                let c_name = extern_name
                    .clone()
                    .unwrap_or_else(|| self.assign_c_name(name, None));
                self.fns.push(FnSig {
                    c_name,
                    base_name: name.clone(),
                    ns: self.ns_prefix.clone(),
                    ret: return_type.clone(),
                    params: sig_params,
                    variadic_index: params.iter().position(|param| param.is_variadic),
                    default_values,
                    is_method: false,
                    impl_target: None,
                    is_inline: *is_inline,
                    module: self.current_module.clone(),
                    is_public: *visibility == Visibility::Public,
                });
            }
            Decl::ExternFnDecl {
                name,
                params,
                return_type,
                alias,
                ..
            } => {
                let c_name = alias.clone().unwrap_or_else(|| name.clone());
                let ret = types::c_type(return_type)?;
                let param_strs: Vec<String> = params
                    .iter()
                    .map(|p| {
                        let ct = types::c_type(&p.type_node).unwrap_or_else(|_| "int".to_string());
                        if p.name.is_empty() {
                            ct
                        } else {
                            format!("{} {}", ct, p.name)
                        }
                    })
                    .collect();
                let param_str = if param_strs.is_empty() {
                    "void".to_string()
                } else {
                    param_strs.join(", ")
                };
                self.extern_protos.push((
                    self.current_module.clone(),
                    format!("{} {}({});", ret, c_name, param_str),
                ));
            }
            Decl::ExternBlockDecl { decls, .. } => {
                for d in decls {
                    self.collect_decl(d)?;
                }
            }
            Decl::VarDecl { type_node, .. } => {
                self.register_tuple_structs(type_node);
            }
            Decl::Import { .. }
            | Decl::DefineDecl { .. }
            | Decl::CompileDecl { .. }
            | Decl::MacroDecl { .. } => {}
            // Blueprint declarations are skipped during collection; if a
            // blueprint type is actually used in generated code, `c_type`
            // will emit a clean error. This allows unused blueprint
            // declarations (e.g. std prelude types) to be ignored.
            Decl::BlueprintDecl { name, generics, .. } => {
                // Track blueprints with generics as unsupported; non-generic
                // blueprints without share/type fields lower to plain structs.
                if !generics.is_empty() {
                    self.unsupported_types.insert(name.clone());
                }
            }
            Decl::EnumDecl {
                name,
                variants,
                generics,
                generic_defaults,
                ..
            } => {
                let mut next_tag = 0_i128;
                let enum_variants = variants
                    .iter()
                    .map(|variant| {
                        let tag = match variant.discriminant.as_ref() {
                            Some(Expr::LiteralInt(value)) => *value,
                            _ => next_tag,
                        };
                        next_tag = tag.saturating_add(1);
                        EnumVariantDef {
                            name: variant.name.clone(),
                            tag,
                            payload: variant.payload.clone(),
                        }
                    })
                    .collect();
                if generics.is_empty() {
                    self.enums.push(EnumDef {
                        name: name.clone(),
                        source_name: name.clone(),
                        generic_args: Vec::new(),
                        variants: enum_variants,
                        module: self.current_module.clone(),
                    });
                } else {
                    let generic_params = generics
                        .iter()
                        .filter_map(|generic| match generic {
                            BaseType::GenericParam(name) => Some(name.clone()),
                            _ => None,
                        })
                        .collect();
                    self.generic_enums.insert(
                        name.clone(),
                        GenericEnumDef {
                            name: name.clone(),
                            generic_params,
                            generic_defaults: generic_defaults.iter().cloned().collect(),
                            variants: enum_variants,
                            module: self.current_module.clone(),
                        },
                    );
                }
            }
            // All other declaration kinds are compile-time constructs or
            // outside the C99 subset; emit a clean error.
            _ => {
                return Err(unsupported(&format!("declaration {:?}", decl)));
            }
        }
        Ok(())
    }

    /// Collects method signatures (`impl` methods and struct `handle` operator
    /// methods) as `Target__method` functions, prepending a `this` pointer for
    /// instance methods.
    fn collect_methods(&mut self, target: &str, methods: &[Decl]) -> Result<(), String> {
        for m in methods {
            if let Decl::FnDecl {
                name,
                params,
                return_type,
                is_prototype,
                generics,
                is_inline,
                ..
            } = m
            {
                if *is_prototype || !generics.is_empty() {
                    continue;
                }
                let is_instance = m.is_instance_method();
                let mut sig_params: Vec<(String, BaseType)> = Vec::new();
                let mut default_values = Vec::new();
                if is_instance {
                    let struct_ty = BaseType::Struct {
                        name: target.to_string(),
                        fields: Box::default(),
                        methods: Box::default(),
                        generics: Vec::new(),
                    };
                    sig_params.push((
                        "this".to_string(),
                        BaseType::RawPointer(Box::new(struct_ty)),
                    ));
                    default_values.push(None);
                }
                for p in params {
                    let param_type = self.inferred_parameter_type(p);
                    let signature_type = if p.is_variadic {
                        BaseType::Array {
                            base_type: Box::new(param_type),
                            size: Box::new(None),
                        }
                    } else {
                        param_type
                    };
                    sig_params.push((p.name.clone(), signature_type));
                    default_values.push(p.default_value.clone());
                }
                self.register_tuple_structs(return_type);
                for p in params {
                    self.register_tuple_structs(&p.type_node);
                }
                let c_name = self.assign_c_name(name, Some(target));
                self.fns.push(FnSig {
                    c_name,
                    base_name: name.clone(),
                    ns: self.ns_prefix.clone(),
                    ret: return_type.clone(),
                    params: sig_params,
                    variadic_index: params
                        .iter()
                        .position(|param| param.is_variadic)
                        .map(|index| index + usize::from(is_instance)),
                    default_values,
                    is_method: true,
                    impl_target: Some(target.to_string()),
                    is_inline: *is_inline,
                    module: self.current_module.clone(),
                    is_public: true,
                });
            }
        }
        Ok(())
    }

    /// Assigns a unique mangled C name for a function, suffixing overloads.
    fn assign_c_name(&mut self, name: &str, impl_target: Option<&str>) -> String {
        let base = match impl_target {
            Some(t) => format!("{}__{}", t, name),
            None => format!("{}{}", self.ns_prefix, name),
        };
        // Avoid collisions with C keywords and common C library functions
        // (e.g. `sizeof`, `rand`, `malloc`) by prefixing with `__fast_`.
        let base = if is_c_fn_conflict(&base) {
            format!("__fast_{}", base)
        } else {
            base
        };
        // Count existing fns with the same base c_name stem.
        let stem = base.clone();
        let count = self
            .fns
            .iter()
            .filter(|f| f.c_name == stem || f.c_name.starts_with(&format!("{}__", stem)))
            .count();
        if count == 0 {
            base
        } else {
            format!("{}__{}", base, count)
        }
    }
}

/// Returns true when a function name collides with a C keyword or common C
/// library function, requiring a `__fast_` prefix to avoid linker/compile
/// conflicts.
fn is_c_fn_conflict(name: &str) -> bool {
    // Strip any namespace/method prefix to check the base identifier.
    let base = name.rsplit("__").next().unwrap_or(name);
    matches!(
        base,
        // C keywords that are also valid function-like identifiers in FastLang
        "sizeof" | "typeof" | "alignof" | "offsetof" | "static_assert"
            // Common C library functions
            | "malloc" | "calloc" | "realloc" | "free" | "rand" | "srand"
            | "printf" | "fprintf" | "sprintf" | "snprintf" | "scanf"
            | "memcpy" | "memmove" | "memset" | "memcmp" | "strlen" | "strcpy"
            | "strcmp" | "strncmp" | "strcat" | "strstr" | "strchr"
            | "exit" | "abort" | "atexit"
            | "open" | "close" | "read" | "write" | "lseek"
            | "time" | "clock" | "sleep" | "usleep"
    )
}
