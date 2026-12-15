use crate::frontend::parser::ast::{Decl, Stmt};
use crate::middle_end::interpreter::value::FunctionValue;
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone, Default)]
pub struct ProgramTables {
    pub functions: HashMap<String, Vec<FunctionValue>>,
    pub methods: HashMap<String, Vec<FunctionValue>>,
    pub handles: HashMap<String, Vec<FunctionValue>>,
    pub structs: HashMap<String, Decl>,
    pub enums: HashMap<String, Decl>,
    pub blueprints: HashMap<String, Decl>,
    pub macros: HashMap<String, Vec<Decl>>,
    pub user_attributes: HashMap<String, Decl>,
    pub native_intrinsics: HashMap<String, String>,
}

impl ProgramTables {
    pub fn collect(main: &[Stmt], modules: &[Vec<Stmt>]) -> Rc<Self> {
        let mut tables = Self::default();
        for statements in modules.iter() {
            for statement in statements {
                if let Stmt::Declaration(decl) = statement {
                    tables.register(decl);
                }
            }
        }
        for statement in main {
            if let Stmt::Declaration(decl) = statement {
                tables.register(decl);
            }
        }
        Rc::new(tables)
    }

    fn register(&mut self, decl: &Decl) {
        match decl {
            Decl::FnDecl { name, generics, params, body, .. } => {
                self.functions.entry(name.clone()).or_default().push(FunctionValue {
                    name: name.clone(),
                    generics: generics.clone(),
                    params: params.clone(),
                    body: body.clone(),
                    closure_env: None,
                });
            }
            Decl::StructDecl { name, .. } => {
                self.structs.insert(name.clone(), decl.clone());
            }
            Decl::EnumDecl { name, .. } => {
                self.enums.insert(name.clone(), decl.clone());
            }
            Decl::BlueprintDecl { name, .. } => {
                self.blueprints.insert(name.clone(), decl.clone());
            }
            Decl::MacroDecl { name, .. } => {
                self.macros.entry(name.clone()).or_default().push(decl.clone());
            }
            _ => {}
        }
    }

    pub fn function(&self, name: &str, arity: usize) -> Option<FunctionValue> {
        self.functions.get(name)?.iter().find(|function| {
            let required = function
                .params
                .iter()
                .filter(|param| param.default_value.is_none() && !param.is_variadic)
                .count();
            (function.params.iter().any(|param| param.is_variadic) && arity >= required)
                || (arity >= required && arity <= function.params.len())
        }).cloned()
    }
}
