use crate::frontend::parser::ast::{Decl, EitherBlock, Expr, Stmt};
use crate::middle_end::interpreter::error::{ControlFlow, InterpreterError};
use crate::middle_end::interpreter::program::ProgramTables;
use crate::middle_end::interpreter::value::{EnvFrame, Frame, FunctionValue, Value};
use indexmap::IndexMap;
use std::cell::RefCell;
use std::rc::Rc;

pub struct ValueInterpreter {
    pub tables: Rc<ProgramTables>,
    pub root: EnvFrame,
}

impl ValueInterpreter {
    pub fn new(main: &[Stmt], modules: &[Vec<Stmt>]) -> Self {
        Self {
            tables: ProgramTables::collect(main, modules),
            root: Rc::new(RefCell::new(Frame::default())),
        }
    }

    pub fn run(&mut self) -> Result<Value, InterpreterError> {
        if let Some(main) = self.tables.function("main", 0) {
            return match self.call_function(main, Vec::new())? {
                ControlFlow::Normal(value) | ControlFlow::Return(value) => Ok(value),
                ControlFlow::Throw(value) => Err(InterpreterError::new(format!("uncaught exception: {value}"))),
                ControlFlow::Break | ControlFlow::Continue => Err(InterpreterError::new("loop control escaped main")),
            };
        }
        Err(InterpreterError::new("interpreter backend could not find main()"))
    }

    fn call_function(&mut self, function: FunctionValue, args: Vec<Value>) -> Result<ControlFlow, InterpreterError> {
        let frame = function.closure_env.as_ref().map(Frame::child).unwrap_or_else(|| Frame::child(&self.root));
        for (index, param) in function.params.iter().enumerate() {
            let value = args.get(index).cloned().or_else(|| param.default_value.as_ref().and_then(Value::from_const_expr)).unwrap_or(Value::Undefined);
            Frame::define(&frame, &param.name, value);
        }
        self.eval_block(&function.body, frame)
    }

    fn eval_block(&mut self, body: &[Stmt], frame: EnvFrame) -> Result<ControlFlow, InterpreterError> {
        for statement in body {
            let flow = self.eval_stmt(statement, frame.clone())?;
            if !matches!(flow, ControlFlow::Normal(_)) {
                return Ok(flow);
            }
        }
        Ok(ControlFlow::Normal(Value::Void))
    }

    fn eval_stmt(&mut self, statement: &Stmt, frame: EnvFrame) -> Result<ControlFlow, InterpreterError> {
        match statement {
            Stmt::Splice(items) | Stmt::Block(items) | Stmt::ThisBlock(items) => self.eval_block(items, Frame::child(&frame)),
            Stmt::Declaration(Decl::FnDecl { .. }) => Ok(ControlFlow::Normal(Value::Void)),
            Stmt::Declaration(Decl::VarDecl { name, value, .. }) => {
                Frame::define(&frame, name, self.eval_expr(value, frame.clone())?);
                Ok(ControlFlow::Normal(Value::Void))
            }
            Stmt::Declaration(Decl::ArrayDecl { name, value, .. }) => {
                Frame::define(&frame, name, self.eval_expr(value, frame.clone())?);
                Ok(ControlFlow::Normal(Value::Void))
            }
            Stmt::Declaration(Decl::DestructureDecl { assignments, .. }) => {
                let values = assignments.iter().map(|(_, _, expr)| self.eval_expr(expr, frame.clone())).collect::<Result<Vec<_>, _>>()?;
                for ((name, _, _), value) in assignments.iter().zip(values) {
                    Frame::define(&frame, name, value);
                }
                Ok(ControlFlow::Normal(Value::Void))
            }
            Stmt::ReturnStmt(expr) => Ok(ControlFlow::Return(expr.as_ref().map(|e| self.eval_expr(e, frame.clone())).transpose()?.unwrap_or(Value::Void))),
            Stmt::BreakStmt => Ok(ControlFlow::Break),
            Stmt::ContinueStmt => Ok(ControlFlow::Continue),
            Stmt::CallStmt(expr) | Stmt::ExpressionStmt(expr) => {
                Ok(ControlFlow::Normal(self.eval_expr(expr, frame)?))
            }
            Stmt::ThrowStmt(expr) => Ok(ControlFlow::Throw(self.eval_expr(expr, frame)?)),
            Stmt::IfStmt { condition, then_block, else_block } => {
                if self.eval_expr(condition, frame.clone())?.truthy() {
                    self.eval_block(then_block, Frame::child(&frame))
                } else if let Some(block) = else_block {
                    self.eval_block(block, Frame::child(&frame))
                } else {
                    Ok(ControlFlow::Normal(Value::Void))
                }
            }
            Stmt::ReassignStmt { target: Expr::Identifier(name), op, value } => {
                let rhs = self.eval_expr(value, frame.clone())?;
                let assigned = if op == "=" { rhs } else {
                    let current = Frame::get(&frame, name).unwrap_or(Value::Undefined);
                    self.binary(op.trim_end_matches('='), current, rhs)?
                };
                if !Frame::assign(&frame, name, assigned) {
                    return Err(InterpreterError::new(format!("undefined variable '{name}'")));
                }
                Ok(ControlFlow::Normal(Value::Void))
            }
            Stmt::ReassignStmt { target: Expr::PropertyAccess { object, property }, op, value } => {
                let rhs = self.eval_expr(value, frame.clone())?;
                let object_value = self.eval_expr(object, frame)?;
                let Value::Struct { fields, .. } = object_value.deref() else {
                    return Err(InterpreterError::new("property assignment requires a struct value"));
                };
                let assigned = if op == "=" { rhs } else {
                    let current = fields.borrow().get(property).cloned().unwrap_or(Value::Undefined);
                    self.binary(op.trim_end_matches('='), current, rhs)?
                };
                fields.borrow_mut().insert(property.clone(), assigned);
                Ok(ControlFlow::Normal(Value::Void))
            }
            Stmt::WhileStmt { condition, body } => self.eval_while(condition, body, frame),
            Stmt::LoopStmt { count, body } => {
                let limit = count.as_ref().map(|expr| self.eval_expr(expr, frame.clone())).transpose()?.and_then(|v| match v { Value::Int(n) => usize::try_from(n).ok(), Value::UInt(n) => usize::try_from(n).ok(), _ => None });
                let mut done = 0usize;
                loop {
                    if limit.is_some_and(|limit| done >= limit) { break; }
                    done += 1;
                    match self.eval_either(body, frame.clone())? {
                        ControlFlow::Break => break,
                        ControlFlow::Continue | ControlFlow::Normal(_) => {}
                        flow => return Ok(flow),
                    }
                }
                Ok(ControlFlow::Normal(Value::Void))
            }
            Stmt::ForInStmt { item, iterable, body } => {
                let values = match self.eval_expr(iterable, frame.clone())?.deref() {
                    Value::Array(values) => values.borrow().clone(),
                    Value::Str(value) => value.chars().map(Value::Char).collect(),
                    _ => return Err(InterpreterError::new("for-in requires an array or string")),
                };
                for value in values {
                    self.bind_loop_item(item, value, frame.clone())?;
                    match self.eval_either(body, frame.clone())? {
                        ControlFlow::Break => break,
                        ControlFlow::Continue | ControlFlow::Normal(_) => {}
                        flow => return Ok(flow),
                    }
                }
                Ok(ControlFlow::Normal(Value::Void))
            }
            Stmt::ForIn { item_decl, iterable, body } => {
                let values = match self.eval_expr(iterable, frame.clone())?.deref() {
                    Value::Array(values) => values.borrow().clone(),
                    Value::Str(value) => value.chars().map(Value::Char).collect(),
                    _ => return Err(InterpreterError::new("for-in requires an array or string")),
                };
                for value in values {
                    self.bind_loop_item(item_decl, value, frame.clone())?;
                    match self.eval_block(body, Frame::child(&frame))? {
                        ControlFlow::Break => break,
                        ControlFlow::Continue | ControlFlow::Normal(_) => {}
                        flow => return Ok(flow),
                    }
                }
                Ok(ControlFlow::Normal(Value::Void))
            }
            Stmt::TryCatchStmt { try_block, .. } => self.eval_block(try_block, frame),
            Stmt::CompileValidation { .. } => Err(InterpreterError::new(
                "unexpanded compile-validation block reached runtime",
            )),
            _ => Ok(ControlFlow::Normal(Value::Void)),
        }
    }

    fn eval_while(&mut self, condition: &Expr, body: &EitherBlock, frame: EnvFrame) -> Result<ControlFlow, InterpreterError> {
        while self.eval_expr(condition, frame.clone())?.truthy() {
            match self.eval_either(body, frame.clone())? {
                ControlFlow::Break => break,
                ControlFlow::Continue | ControlFlow::Normal(_) => {}
                flow => return Ok(flow),
            }
        }
        Ok(ControlFlow::Normal(Value::Void))
    }

    fn eval_either(&mut self, body: &EitherBlock, frame: EnvFrame) -> Result<ControlFlow, InterpreterError> {
        match body {
            EitherBlock::Inline(items) => self.eval_block(items, Frame::child(&frame)),
            EitherBlock::External(expr) => { self.eval_expr(expr, frame)?; Ok(ControlFlow::Normal(Value::Void)) }
        }
    }

    fn bind_loop_item(&mut self, item: &Stmt, value: Value, frame: EnvFrame) -> Result<(), InterpreterError> {
        match item {
            Stmt::Declaration(Decl::VarDecl { name, .. }) => Frame::define(&frame, name, value),
            Stmt::Declaration(Decl::DestructureDecl { assignments, .. }) if assignments.len() == 1 => Frame::define(&frame, &assignments[0].0, value),
            _ => return Err(InterpreterError::new("unsupported for-in binding")),
        }
        Ok(())
    }

    fn eval_expr(&mut self, expr: &Expr, frame: EnvFrame) -> Result<Value, InterpreterError> {
        match expr {
            Expr::LiteralInt(value) => Ok(Value::Int(*value)),
            Expr::LiteralUInt(value) => Ok(Value::UInt(*value)),
            Expr::LiteralFloat(value) => Ok(Value::Float(*value)),
            Expr::LiteralBool(value) => Ok(Value::Bool(*value)),
            Expr::LiteralChar(value) => Ok(Value::Char(*value)),
            Expr::LiteralUChar(value) => Ok(Value::Char(char::from_u32(*value).unwrap_or('\0'))),
            Expr::LiteralString(value) | Expr::LiteralUString(value) => Ok(Value::Str(value.clone())),
            Expr::LiteralVoid => Ok(Value::Void),
            Expr::LiteralUndefined => Ok(Value::Undefined),
            Expr::ArrayLiteral(values) => Ok(Value::Array(Rc::new(RefCell::new(values.iter().map(|e| self.eval_expr(e, frame.clone())).collect::<Result<Vec<_>, _>>()?)))),
            Expr::Identifier(name) => Frame::get(&frame, name).or_else(|| self.tables.function(name, 0).map(Value::Function)).ok_or_else(|| InterpreterError::new(format!("undefined name '{name}'"))),
            Expr::NamespaceAccess { namespace, property } => Ok(Value::Enum {
                enum_name: namespace.clone(),
                variant: property.as_str(),
                payload: Vec::new(),
            }),
            Expr::PropertyAccess { object, property } => {
                let object_value = self.eval_expr(object, frame)?;
                match object_value.deref() {
                    Value::Struct { fields, .. } => Ok(fields.borrow().get(property).cloned().unwrap_or(Value::Undefined)),
                    Value::Array(values) if property == "len" => Ok(Value::Int(values.borrow().len() as i128)),
                    Value::Str(value) if property == "len" => Ok(Value::Int(value.chars().count() as i128)),
                    _ => Err(InterpreterError::new(format!("unknown property '{property}'"))),
                }
            }
            Expr::BinaryOp { left, operator, right } => {
                let left_value = self.eval_expr(left, frame.clone())?;
                let right_value = self.eval_expr(right, frame)?;
                self.binary(operator, left_value, right_value)
            }
            Expr::UnaryOp { operator, operand } => {
                let value = self.eval_expr(operand, frame)?;
                match (operator.as_str(), value.deref()) {
                    ("-", Value::Int(n)) => Ok(Value::Int(-n)),
                    ("-", Value::Float(n)) => Ok(Value::Float(-n)),
                    ("!", value) => Ok(Value::Bool(!value.truthy())),
                    _ => Err(InterpreterError::new(format!("unsupported unary operator '{operator}'"))),
                }
            }
            Expr::IfExpr { condition, then_branch, else_branch } => {
                let condition_value = self.eval_expr(condition, frame.clone())?;
                let selected = if condition_value.truthy() { then_branch } else { else_branch };
                self.eval_expr(selected, frame)
            }
            Expr::Call { callee, args, .. } => {
                let name = match &**callee {
                    Expr::Identifier(name) => name.clone(),
                    Expr::NamespaceAccess { namespace, property } => format!("{namespace}::{}", property.as_str()),
                    _ => return Err(InterpreterError::new("interpreter only supports named calls currently")),
                };
                let mut values = Vec::new();
                for arg in args {
                    if let Expr::Spread { operand, .. } = arg {
                        match self.eval_expr(operand, frame.clone())?.deref() {
                            Value::Array(items) => values.extend(items.borrow().iter().cloned()),
                            other => values.push(other),
                        }
                    } else {
                        values.push(self.eval_expr(arg, frame.clone())?);
                    }
                }
                self.call_named(&name, values)
            }
            Expr::Lambda { params, body, .. } => Ok(Value::Function(FunctionValue { name: "<lambda>".to_string(), generics: Vec::new(), params: params.clone(), body: body.clone(), closure_env: Some(frame) })),
            Expr::Cast { expr, .. } => self.eval_expr(expr, frame),
            Expr::TokenStream(stream) => Ok(Value::TokenStream(stream.clone())),
            Expr::Instantiate { target, args } => {
                let type_name = target.as_str();
                self.construct_struct(&type_name, args, frame)
            }
            Expr::New { target, .. } => {
                let empty_args: &[Expr] = &[];
                let (type_name, args) = match &**target {
                    Expr::Call { callee, args, .. } => (callee.as_str(), args.as_slice()),
                    other => (other.as_str(), empty_args),
                };
                self.construct_struct(&type_name, args, frame)
            }
            _ => Err(InterpreterError::unsupported(format!("unsupported interpreter expression: {}", expr.as_str()))),
        }
    }

    fn construct_struct(&mut self, type_name: &str, args: &[Expr], frame: EnvFrame) -> Result<Value, InterpreterError> {
        let clean_name = type_name
            .rsplit("::")
            .next()
            .unwrap_or(type_name)
            .trim_end_matches("()");
        let mut fields = IndexMap::new();
        if let Some(Decl::StructDecl { layout_fields, public_block, private_block, protected_block, .. }) = self.tables.structs.get(clean_name).cloned() {
            for field_decl in layout_fields.iter().chain(public_block.iter()).chain(private_block.iter()).chain(protected_block.iter()) {
                if let Decl::VarDecl { name, value, .. } = field_decl {
                    fields.insert(name.clone(), self.eval_expr(value, frame.clone())?);
                }
            }
        }
        for (index, arg) in args.iter().enumerate() {
            if let Some((name, _)) = fields.get_index(index) {
                let value = self.eval_expr(arg, frame.clone())?;
                fields.insert(name.clone(), value);
            }
        }
        Ok(Value::Struct { type_name: clean_name.to_string(), fields: Rc::new(RefCell::new(fields)) })
    }

    fn call_named(&mut self, name: &str, args: Vec<Value>) -> Result<Value, InterpreterError> {
        if name.starts_with("@compile::")
            && crate::middle_end::interpreter::resolve_native_intrinsic(name).is_none()
        {
            return Err(InterpreterError::unsupported(format!(
                "unexpanded compile-time call '{name}' reached runtime"
            )));
        }
        match crate::middle_end::interpreter::resolve_native_intrinsic(name) {
            Some(crate::middle_end::interpreter::NativeIntrinsic::Print | crate::middle_end::interpreter::NativeIntrinsic::Println) => {
                let text = args.iter().map(Value::as_string).collect::<Vec<_>>().join("");
                if matches!(crate::middle_end::interpreter::resolve_native_intrinsic(name), Some(crate::middle_end::interpreter::NativeIntrinsic::Println)) { println!("{text}"); } else { print!("{text}"); }
                return Ok(Value::Void);
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::StringLength) => {
                return Ok(Value::Int(args.first().map(|value| value.as_string().chars().count() as i128).unwrap_or(0)));
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::ArrayLength) => {
                return Ok(Value::Int(match args.first().map(Value::deref) { Some(Value::Array(values)) => values.borrow().len() as i128, _ => 0 }));
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::MathAbs) => {
                return match args.first().map(Value::deref) { Some(Value::Int(value)) => Ok(Value::Int(value.abs())), Some(Value::Float(value)) => Ok(Value::Float(value.abs())), _ => Err(InterpreterError::new("abs expects a numeric value")) };
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::MathSqrt) => {
                return match args.first().map(Value::deref) { Some(Value::Float(value)) => Ok(Value::Float(value.sqrt())), Some(Value::Int(value)) => Ok(Value::Float((value as f64).sqrt())), _ => Err(InterpreterError::new("sqrt expects a numeric value")) };
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::FsRead) => {
                let path = args.first().map(Value::as_string).unwrap_or_default();
                return std::fs::read_to_string(path).map(Value::Str).map_err(|error| InterpreterError::new(error.to_string()));
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::FsWrite) => {
                let path = args.first().map(Value::as_string).unwrap_or_default();
                let content = args.get(1).map(Value::as_string).unwrap_or_default();
                return std::fs::write(path, content).map(|_| Value::Void).map_err(|error| InterpreterError::new(error.to_string()));
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::FsAppend) => {
                use std::io::Write;
                let path = args.first().map(Value::as_string).unwrap_or_default();
                let content = args.get(1).map(Value::as_string).unwrap_or_default();
                let mut file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .map_err(|error| InterpreterError::new(error.to_string()))?;
                file.write_all(content.as_bytes())
                    .map(|_| Value::Void)
                    .map_err(|error| InterpreterError::new(error.to_string()))?;
                return Ok(Value::Void);
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::FsExists) => {
                return Ok(Value::Bool(std::path::Path::new(
                    &args.first().map(Value::as_string).unwrap_or_default(),
                )
                .exists()));
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::FsRemove) => {
                let path = args.first().map(Value::as_string).unwrap_or_default();
                let result = if std::path::Path::new(&path).is_dir() {
                    std::fs::remove_dir_all(path)
                } else {
                    std::fs::remove_file(path)
                };
                return result
                    .map(|_| Value::Void)
                    .map_err(|error| InterpreterError::new(error.to_string()));
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::FsMkdir) => {
                let path = args.first().map(Value::as_string).unwrap_or_default();
                return std::fs::create_dir_all(path)
                    .map(|_| Value::Void)
                    .map_err(|error| InterpreterError::new(error.to_string()));
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::FsListDir) => {
                let path = args.first().map(Value::as_string).unwrap_or_else(|| ".".into());
                let entries = std::fs::read_dir(path)
                    .map_err(|error| InterpreterError::new(error.to_string()))?
                    .filter_map(Result::ok)
                    .map(|entry| Value::Str(entry.file_name().to_string_lossy().into_owned()))
                    .collect();
                return Ok(Value::Array(Rc::new(RefCell::new(entries))));
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::TimeNowMs) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|error| InterpreterError::new(error.to_string()))?;
                return Ok(Value::UInt(now.as_millis() as u128));
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::TimeMonotonicNs) => {
                static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
                return Ok(Value::UInt(
                    START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u128,
                ));
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::TimeSleepMs) => {
                let ms = args.first().map(Value::as_string).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                std::thread::sleep(std::time::Duration::from_millis(ms));
                return Ok(Value::Void);
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::TomlParse) => {
                let source = args.first().map(Value::as_string).unwrap_or_default();
                let document = source.parse::<toml::Value>().map_err(|error| InterpreterError::new(error.to_string()))?;
                return Ok(Value::TomlDoc(document));
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::TomlGetString
                | crate::middle_end::interpreter::NativeIntrinsic::TomlGetInt
                | crate::middle_end::interpreter::NativeIntrinsic::TomlGetBool
                | crate::middle_end::interpreter::NativeIntrinsic::TomlGetArray) => {
                let doc = args.first().ok_or_else(|| InterpreterError::new("toml getter requires a document"))?;
                let key = args.get(1).map(Value::as_string).unwrap_or_default();
                let value = match doc.deref() {
                    Value::TomlDoc(document) => document.get(&key).cloned().unwrap_or(toml::Value::Boolean(false)),
                    _ => return Err(InterpreterError::new("toml getter requires a TomlDoc")),
                };
                let intrinsic = crate::middle_end::interpreter::resolve_native_intrinsic(name);
                return match (intrinsic, value) {
                    (Some(crate::middle_end::interpreter::NativeIntrinsic::TomlGetString), toml::Value::String(value)) => Ok(Value::Str(value)),
                    (Some(crate::middle_end::interpreter::NativeIntrinsic::TomlGetInt), toml::Value::Integer(value)) => Ok(Value::Int(value as i128)),
                    (Some(crate::middle_end::interpreter::NativeIntrinsic::TomlGetBool), toml::Value::Boolean(value)) => Ok(Value::Bool(value)),
                    (Some(crate::middle_end::interpreter::NativeIntrinsic::TomlGetArray), toml::Value::Array(values)) => Ok(Value::Array(Rc::new(RefCell::new(values.into_iter().map(|value| Value::Str(value.to_string())).collect())))),
                    _ => Ok(Value::Undefined),
                };
            }
            Some(crate::middle_end::interpreter::NativeIntrinsic::Input) => {
                use std::io::Read;
                let mut input = String::new();
                std::io::stdin().read_to_string(&mut input).map_err(|error| InterpreterError::new(error.to_string()))?;
                return Ok(Value::Str(input));
            }
            _ => {}
        }
        // Module-qualified calls are represented by the loader as a
        // namespace plus a function name, while the function declarations
        // themselves retain their local name.  Resolve the exact spelling
        // first, then use the final path component for imported module
        // functions (the semantic pass has already enforced visibility).
        let function = self
            .tables
            .function(name, args.len())
            .or_else(|| name.rsplit_once("::").and_then(|(_, local)| {
                self.tables.function(local, args.len())
            }))
            .ok_or_else(|| {
            InterpreterError::unsupported(format!("function '{name}' is not available in the interpreter"))
        })?;
        match self.call_function(function, args)? {
            ControlFlow::Normal(value) | ControlFlow::Return(value) => Ok(value),
            ControlFlow::Throw(value) => Err(InterpreterError::new(format!("uncaught exception: {value}"))),
            ControlFlow::Break | ControlFlow::Continue => Err(InterpreterError::new("loop control escaped function")),
        }
    }

    fn binary(&self, operator: &str, left: Value, right: Value) -> Result<Value, InterpreterError> {
        let (left, right) = (left.deref(), right.deref());
        match operator {
            "+" => match (left, right) {
                (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a + b)),
                (Value::UInt(a), Value::UInt(b)) => Ok(Value::UInt(a + b)),
                (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a + b)),
                (Value::Str(a), Value::Str(b)) => Ok(Value::Str(a + &b)),
                (a, b) => Ok(Value::Str(a.as_string() + &b.as_string())),
            },
            "-" | "*" | "/" | "%" | "<<" | ">>" | "&" | "|" | "^" => self.numeric(operator, left, right),
            "==" => Ok(Value::Bool(left == right)),
            "!=" => Ok(Value::Bool(left != right)),
            "&&" | "and" => Ok(Value::Bool(left.truthy() && right.truthy())),
            "||" | "or" => Ok(Value::Bool(left.truthy() || right.truthy())),
            "<" | "<=" | ">" | ">=" => self.compare(operator, left, right),
            _ => Err(InterpreterError::new(format!("unsupported binary operator '{operator}'"))),
        }
    }

    fn numeric(&self, operator: &str, left: Value, right: Value) -> Result<Value, InterpreterError> {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => Ok(Value::Int(match operator { "-" => a - b, "*" => a * b, "/" => a / b, "%" => a % b, "<<" => a << b, ">>" => a >> b, "&" => a & b, "|" => a | b, "^" => a ^ b, _ => unreachable!() })),
            (Value::UInt(a), Value::UInt(b)) => Ok(Value::UInt(match operator { "-" => a - b, "*" => a * b, "/" => a / b, "%" => a % b, "<<" => a << b, ">>" => a >> b, "&" => a & b, "|" => a | b, "^" => a ^ b, _ => unreachable!() })),
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(match operator { "-" => a - b, "*" => a * b, "/" => a / b, "%" => a % b, _ => unreachable!() })),
            _ => Err(InterpreterError::new("numeric operator requires matching numeric values")),
        }
    }

    fn compare(&self, operator: &str, left: Value, right: Value) -> Result<Value, InterpreterError> {
        let result = match (left, right) {
            (Value::Int(a), Value::Int(b)) => match operator { "<" => a < b, "<=" => a <= b, ">" => a > b, ">=" => a >= b, _ => false },
            (Value::UInt(a), Value::UInt(b)) => match operator { "<" => a < b, "<=" => a <= b, ">" => a > b, ">=" => a >= b, _ => false },
            (Value::Float(a), Value::Float(b)) => match operator { "<" => a < b, "<=" => a <= b, ">" => a > b, ">=" => a >= b, _ => false },
            _ => return Err(InterpreterError::new("comparison requires matching numeric values")),
        };
        Ok(Value::Bool(result))
    }
}
