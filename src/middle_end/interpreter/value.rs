//! Runtime and compile-time values used by the production interpreter.

use crate::frontend::lexer::token::{TokenKind as TokenValue, TokenStream};
use crate::frontend::parser::ast::{BaseType, Decl, Param, Stmt};
use indexmap::IndexMap;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

pub type EnvFrame = Rc<RefCell<Frame>>;

#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub values: HashMap<String, Value>,
    pub parent: Option<EnvFrame>,
}

impl Frame {
    pub fn child(parent: &EnvFrame) -> EnvFrame {
        Rc::new(RefCell::new(Self {
            values: HashMap::new(),
            parent: Some(parent.clone()),
        }))
    }

    pub fn define(frame: &EnvFrame, name: impl Into<String>, value: Value) {
        frame.borrow_mut().values.insert(name.into(), value);
    }

    pub fn get(frame: &EnvFrame, name: &str) -> Option<Value> {
        let (value, parent) = {
            let borrowed = frame.borrow();
            (borrowed.values.get(name).cloned(), borrowed.parent.clone())
        };
        value.or_else(|| parent.and_then(|parent| Self::get(&parent, name)))
    }

    pub fn assign(frame: &EnvFrame, name: &str, value: Value) -> bool {
        let parent = {
            let mut borrowed = frame.borrow_mut();
            if borrowed.values.contains_key(name) {
                borrowed.values.insert(name.to_string(), value);
                return true;
            }
            borrowed.parent.clone()
        };
        parent.is_some_and(|parent| Self::assign(&parent, name, value))
    }
}

#[derive(Clone, Debug)]
pub struct FunctionValue {
    pub name: String,
    pub generics: Vec<BaseType>,
    pub params: Vec<Param>,
    pub body: Vec<Stmt>,
    pub closure_env: Option<EnvFrame>,
}

#[derive(Clone, Debug)]
pub enum Value {
    Int(i128),
    UInt(u128),
    Float(f64),
    Bool(bool),
    Char(char),
    Str(String),
    Void,
    Undefined,
    Array(Rc<RefCell<Vec<Value>>>),
    Tuple(Vec<Value>),
    Struct {
        type_name: String,
        fields: Rc<RefCell<IndexMap<String, Value>>>,
    },
    Enum {
        enum_name: String,
        variant: String,
        payload: Vec<Value>,
    },
    Function(FunctionValue),
    NativeFn(String),
    Ref {
        target: Rc<RefCell<Value>>,
        mutable: bool,
    },
    Type(BaseType),
    TokenStream(TokenStream),
    Token(TokenValue),
    TokenKind {
        variant: String,
        payload: Option<Box<Value>>,
    },
    AstItem(Rc<RefCell<Decl>>),
    TomlDoc(toml::Value),
}

impl Value {
    pub fn deref(&self) -> Value {
        match self {
            Self::Ref { target, .. } => target.borrow().deref(),
            value => value.clone(),
        }
    }

    pub fn truthy(&self) -> bool {
        match self.deref() {
            Self::Bool(value) => value,
            Self::Int(value) => value != 0,
            Self::UInt(value) => value != 0,
            Self::Float(value) => value != 0.0,
            Self::Str(value) => !value.is_empty(),
            Self::Array(value) => !value.borrow().is_empty(),
            Self::Void | Self::Undefined => false,
            _ => true,
        }
    }

    pub fn as_string(&self) -> String {
        match self.deref() {
            Self::Str(value) => value,
            Self::Char(value) => value.to_string(),
            Self::Bool(value) => value.to_string(),
            Self::Int(value) => value.to_string(),
            Self::UInt(value) => value.to_string(),
            Self::Float(value) => value.to_string(),
            Self::Void => String::new(),
            Self::Undefined => "undefined".to_string(),
            Self::Array(values) => values.borrow().iter().map(Self::as_string).collect::<Vec<_>>().join(", "),
            value => format!("{value:?}"),
        }
    }

    pub fn to_const_expr(&self) -> Option<crate::frontend::parser::ast::Expr> {
        use crate::frontend::parser::ast::Expr;
        match self.deref() {
            Self::Int(value) => Some(Expr::LiteralInt(value)),
            Self::UInt(value) => Some(Expr::LiteralUInt(value)),
            Self::Float(value) => Some(Expr::LiteralFloat(value)),
            Self::Bool(value) => Some(Expr::LiteralBool(value)),
            Self::Char(value) => Some(Expr::LiteralChar(value)),
            Self::Str(value) => Some(Expr::LiteralString(value)),
            Self::Void => Some(Expr::LiteralVoid),
            Self::Undefined => Some(Expr::LiteralUndefined),
            Self::Array(values) => Some(Expr::ArrayLiteral(values.borrow().iter().map(Self::to_const_expr).collect::<Option<Vec<_>>>()?)),
            Self::TokenStream(stream) => Some(Expr::TokenStream(stream)),
            _ => None,
        }
    }

    pub fn from_const_expr(expr: &crate::frontend::parser::ast::Expr) -> Option<Self> {
        use crate::frontend::parser::ast::Expr;
        match expr {
            Expr::LiteralInt(value) => Some(Self::Int(*value)),
            Expr::LiteralUInt(value) => Some(Self::UInt(*value)),
            Expr::LiteralFloat(value) => Some(Self::Float(*value)),
            Expr::LiteralBool(value) => Some(Self::Bool(*value)),
            Expr::LiteralChar(value) => Some(Self::Char(*value)),
            Expr::LiteralUChar(value) => char::from_u32(*value).map(Self::Char),
            Expr::LiteralString(value) | Expr::LiteralUString(value) => Some(Self::Str(value.clone())),
            Expr::LiteralVoid => Some(Self::Void),
            Expr::LiteralUndefined => Some(Self::Undefined),
            Expr::ArrayLiteral(values) => Some(Self::Array(Rc::new(RefCell::new(values.iter().map(Self::from_const_expr).collect::<Option<Vec<_>>>()?)))),
            Expr::TokenStream(stream) => Some(Self::TokenStream(stream.clone())),
            _ => None,
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self.deref(), other.deref()) {
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::UInt(a), Self::UInt(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Char(a), Self::Char(b)) => a == b,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Void, Self::Void) | (Self::Undefined, Self::Undefined) => true,
            (Self::Array(a), Self::Array(b)) => *a.borrow() == *b.borrow(),
            (Self::Tuple(a), Self::Tuple(b)) => a == b,
            (Self::Enum { enum_name: ae, variant: av, payload: ap }, Self::Enum { enum_name: be, variant: bv, payload: bp }) => ae == be && av == bv && ap == bp,
            _ => false,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.as_string())
    }
}
