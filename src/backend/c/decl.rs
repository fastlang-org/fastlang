//! Declaration collection and emission for the C99 backend.

use crate::backend::c::generator::{C99Generator, FnSig, StructDef};
use crate::backend::c::types;
use crate::frontend::parser::ast::*;

fn unsupported(feature: &str) -> String {
    format!("not supported by C99 backend yet: {}", feature)
}

impl C99Generator {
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
                public_block,
                private_block,
                ..
            } => {
                let mut fields = Vec::new();
                for b in public_block.iter().chain(private_block.iter()) {
                    if let Decl::VarDecl {
                        name: fname,
                        type_node,
                        ..
                    } = b
                    {
                        fields.push((fname.clone(), type_node.clone()));
                    }
                }
                self.structs.push(StructDef {
                    name: name.clone(),
                    fields,
                });
            }
            Decl::ImplDecl {
                target,
                methods,
                ..
            } => {
                for m in methods {
                    if let Decl::FnDecl {
                        name,
                        params,
                        return_type,
                        body,
                        is_prototype,
                        ..
                    } = m
                    {
                        if *is_prototype {
                            continue;
                        }
                        let is_instance = self.method_uses_this(body);
                        let mut sig_params: Vec<(String, BaseType)> = Vec::new();
                        if is_instance {
                            let struct_ty = BaseType::Struct {
                                name: target.clone(),
                                fields: Box::default(),
                                methods: Box::default(),
                                generics: Vec::new(),
                            };
                            sig_params.push((
                                "this".to_string(),
                                BaseType::RawPointer(Box::new(struct_ty)),
                            ));
                        }
                        for p in params {
                            sig_params.push((p.name.clone(), p.type_node.clone()));
                        }
                        let c_name = self.assign_c_name(name, Some(target));
                        self.fns.push(FnSig {
                            c_name,
                            base_name: name.clone(),
                            ns: self.ns_prefix.clone(),
                            ret: return_type.clone(),
                            params: sig_params,
                            is_method: true,
                            impl_target: Some(target.clone()),
                        });
                    }
                }
            }
            Decl::FnDecl {
                name,
                params,
                return_type,
                is_prototype,
                ..
            } => {
                if *is_prototype {
                    // Body-less prototypes are declarations only; still register
                    // so calls resolve, but they have no body to emit.
                }
                let sig_params: Vec<(String, BaseType)> = params
                    .iter()
                    .map(|p| (p.name.clone(), p.type_node.clone()))
                    .collect();
                let c_name = self.assign_c_name(name, None);
                self.fns.push(FnSig {
                    c_name,
                    base_name: name.clone(),
                    ns: self.ns_prefix.clone(),
                    ret: return_type.clone(),
                    params: sig_params,
                    is_method: false,
                    impl_target: None,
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
                self.extern_protos.push(format!("{} {}({});", ret, c_name, param_str));
            }
            Decl::ExternBlockDecl { decls, .. } => {
                for d in decls {
                    self.collect_decl(d)?;
                }
            }
            Decl::Import { .. } | Decl::VarDecl { .. } | Decl::DefineDecl { .. } => {}
            Decl::MachineDecl { .. } => return Err(unsupported("machine")),
            Decl::ClassDecl { .. } => return Err(unsupported("class")),
            Decl::BlueprintDecl { .. } => return Err(unsupported("blueprint")),
            Decl::MacroDecl { .. } => return Err(unsupported("macro")),
            Decl::CompileDecl { .. } => return Err(unsupported("@compile")),
            Decl::EnumDecl { .. } => return Err(unsupported("enum")),
            Decl::LabelDecl { .. } => return Err(unsupported("label")),
            Decl::FnAliasDecl { .. } => return Err(unsupported("fn alias")),
            Decl::BlockDecl { .. } => return Err(unsupported("block declaration")),
            Decl::ObjectDecl { .. } => return Err(unsupported("object declaration")),
            Decl::DestructureDecl { .. } => return Err(unsupported("destructuring")),
            Decl::ObjectDestructureDecl { .. } => {
                return Err(unsupported("object destructuring"))
            }
            Decl::ArrayDecl { .. } => return Err(unsupported("array declaration")),
        }
        Ok(())
    }

    /// Assigns a unique mangled C name for a function, suffixing overloads.
    fn assign_c_name(&mut self, name: &str, impl_target: Option<&str>) -> String {
        let base = match impl_target {
            Some(t) => format!("{}__{}", t, name),
            None => format!("{}{}", self.ns_prefix, name),
        };
        // Count existing fns with the same base c_name stem.
        let stem = base.clone();
        let count = self
            .fns
            .iter()
            .filter(|f| {
                f.c_name == stem
                    || f.c_name.starts_with(&format!("{}__", stem))
            })
            .count();
        if count == 0 {
            base
        } else {
            format!("{}__{}", base, count)
        }
    }
}
