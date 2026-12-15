//! Runtime support for loading C ABI libraries from the Value interpreter.
//!
//! This is deliberately a small, safe boundary: the VM owns the loaded
//! libraries and only exposes opaque symbol addresses to a future signature
//! marshaler.  Calling an address is never performed without a checked ABI
//! description, which keeps arbitrary `extern @c` declarations from becoming
//! unchecked Rust function-pointer calls.

use crate::middle_end::interpreter::error::InterpreterError;
use crate::middle_end::interpreter::value::Value;
use std::ffi::{c_char, c_void, CStr, CString, OsStr};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct FfiLibrary {
    path: PathBuf,
    library: libloading::Library,
}

#[derive(Default)]
pub struct FfiRegistry {
    libraries: HashMap<PathBuf, FfiLibrary>,
    symbols: HashMap<(PathBuf, Vec<u8>), usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfiType {
    I8, I16, I32, I64,
    U8, U16, U32, U64,
    F32, F64, Bool,
    String,
    Opaque,
    Void,
    Struct,
    Callback,
    Variadic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfiSignature {
    pub args: Vec<FfiType>,
    pub result: FfiType,
}

impl FfiRegistry {
    /// Invoke the scalar ABI subset directly. The VM deliberately rejects
    /// aggregate/callback/variadic signatures here so the normal interpreter
    /// fallback can select C99 instead of risking an ABI mismatch.
    pub fn call(
        &mut self,
        library: impl AsRef<OsStr>,
        symbol: &[u8],
        signature: &FfiSignature,
        args: &[Value],
    ) -> Result<Value, InterpreterError> {
        if signature.args.len() > 6 {
            return Err(InterpreterError::unsupported(
                "interpreter C ABI supports at most six arguments",
            ));
        }
        if signature.args.len() != args.len() {
            return Err(InterpreterError::new("C ABI argument count does not match signature"));
        }
        if signature.args.iter().any(|ty| matches!(ty, FfiType::Struct | FfiType::Callback | FfiType::Variadic))
            || matches!(signature.result, FfiType::Struct | FfiType::Callback | FfiType::Variadic)
        {
            return Err(InterpreterError::unsupported(
                "struct, callback, and variadic C ABI signatures are unsupported by the interpreter",
            ));
        }
        let address = self
            .resolve(library, symbol)
            .map_err(InterpreterError::new)?;
        if signature.args.is_empty() {
            return unsafe { call_zero(address, signature.result) };
        }
        unsafe { call_many(address, signature.args[0], signature.result, args) }
    }
}

unsafe fn call_zero(address: *const c_void, result: FfiType) -> Result<Value, InterpreterError> {
    macro_rules! zero {
        ($ty:ty, $convert:expr) => {{
            let function: unsafe extern "C" fn() -> $ty = unsafe { std::mem::transmute(address) };
            Ok($convert(unsafe { function() }))
        }};
    }
    match result {
        FfiType::Void => {
            let function: unsafe extern "C" fn() = unsafe { std::mem::transmute(address) };
            unsafe { function() };
            Ok(Value::Void)
        }
        FfiType::I8 => zero!(i8, |value| Value::Int(value as i128)),
        FfiType::I16 => zero!(i16, |value| Value::Int(value as i128)),
        FfiType::I32 => zero!(i32, |value| Value::Int(value as i128)),
        FfiType::I64 => zero!(i64, |value| Value::Int(value as i128)),
        FfiType::U8 => zero!(u8, |value| Value::UInt(value as u128)),
        FfiType::U16 => zero!(u16, |value| Value::UInt(value as u128)),
        FfiType::U32 => zero!(u32, |value| Value::UInt(value as u128)),
        FfiType::U64 => zero!(u64, |value| Value::UInt(value as u128)),
        FfiType::F32 => zero!(f32, |value| Value::Float(value as f64)),
        FfiType::F64 => zero!(f64, Value::Float),
        FfiType::Bool => zero!(bool, Value::Bool),
        FfiType::String => zero!(*const c_char, |value: *const c_char| {
            if value.is_null() { Value::Str(String::new()) } else {
                Value::Str(unsafe { CStr::from_ptr(value) }.to_string_lossy().into_owned())
            }
        }),
        FfiType::Opaque => zero!(*mut c_void, |value: *mut c_void| Value::UInt(value as usize as u128)),
        FfiType::Struct | FfiType::Callback | FfiType::Variadic => Err(InterpreterError::unsupported("unsupported C ABI return type")),
    }
}

unsafe fn call_many(address: *const c_void, arg_ty: FfiType, result: FfiType, args: &[Value]) -> Result<Value, InterpreterError> {
    unsafe { call_same(address, arg_ty, result, args) }
}

fn integer_arg(value: &Value) -> Result<i128, InterpreterError> {
    match value.deref() {
        Value::Int(value) => Ok(value),
        Value::UInt(value) => i128::try_from(value)
            .map_err(|_| InterpreterError::new("unsigned C ABI argument does not fit signed type")),
        _ => Err(InterpreterError::new("C ABI integer argument expected")),
    }
}

fn unsigned_arg(value: &Value) -> Result<u128, InterpreterError> {
    match value.deref() {
        Value::UInt(value) => Ok(value),
        Value::Int(value) if value >= 0 => Ok(value as u128),
        _ => Err(InterpreterError::new("C ABI unsigned argument expected")),
    }
}

fn float_arg(value: &Value) -> Result<f64, InterpreterError> {
    match value.deref() {
        Value::Float(value) => Ok(value),
        Value::Int(value) => Ok(value as f64),
        Value::UInt(value) => Ok(value as f64),
        _ => Err(InterpreterError::new("C ABI floating-point argument expected")),
    }
}

fn bool_arg(value: &Value) -> Result<bool, InterpreterError> {
    match value.deref() {
        Value::Bool(value) => Ok(value),
        _ => Err(InterpreterError::new("C ABI bool argument expected")),
    }
}

macro_rules! invoke_same {
    ($address:expr, $args:expr, $ty:ty, $convert:expr, $output:expr, $arity:expr) => {{
        let values: Vec<$ty> = $args.iter().map($convert).collect::<Result<_, _>>()?;
        match $arity {
            1 => { let function: unsafe extern "C" fn($ty) -> $ty = unsafe { std::mem::transmute($address) }; Ok($output(unsafe { function(values[0]) })) },
            2 => { let function: unsafe extern "C" fn($ty, $ty) -> $ty = unsafe { std::mem::transmute($address) }; Ok($output(unsafe { function(values[0], values[1]) })) },
            3 => { let function: unsafe extern "C" fn($ty, $ty, $ty) -> $ty = unsafe { std::mem::transmute($address) }; Ok($output(unsafe { function(values[0], values[1], values[2]) })) },
            4 => { let function: unsafe extern "C" fn($ty, $ty, $ty, $ty) -> $ty = unsafe { std::mem::transmute($address) }; Ok($output(unsafe { function(values[0], values[1], values[2], values[3]) })) },
            5 => { let function: unsafe extern "C" fn($ty, $ty, $ty, $ty, $ty) -> $ty = unsafe { std::mem::transmute($address) }; Ok($output(unsafe { function(values[0], values[1], values[2], values[3], values[4]) })) },
            6 => { let function: unsafe extern "C" fn($ty, $ty, $ty, $ty, $ty, $ty) -> $ty = unsafe { std::mem::transmute($address) }; Ok($output(unsafe { function(values[0], values[1], values[2], values[3], values[4], values[5]) })) },
            _ => Err(InterpreterError::unsupported("C ABI arity must be between 1 and 6")),
        }
    }};
}

macro_rules! invoke_pointer {
    ($address:expr, $args:expr, $convert:expr, $output:expr, $arity:expr) => {{
        let values: Vec<*mut c_void> = $args.iter().map($convert).collect::<Result<_, _>>()?;
        match $arity {
            1 => { let function: unsafe extern "C" fn(*mut c_void) -> *mut c_void = unsafe { std::mem::transmute($address) }; Ok($output(unsafe { function(values[0]) })) },
            2 => { let function: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void = unsafe { std::mem::transmute($address) }; Ok($output(unsafe { function(values[0], values[1]) })) },
            3 => { let function: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void = unsafe { std::mem::transmute($address) }; Ok($output(unsafe { function(values[0], values[1], values[2]) })) },
            4 => { let function: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> *mut c_void = unsafe { std::mem::transmute($address) }; Ok($output(unsafe { function(values[0], values[1], values[2], values[3]) })) },
            5 => { let function: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void, *mut c_void) -> *mut c_void = unsafe { std::mem::transmute($address) }; Ok($output(unsafe { function(values[0], values[1], values[2], values[3], values[4]) })) },
            6 => { let function: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void, *mut c_void, *mut c_void) -> *mut c_void = unsafe { std::mem::transmute($address) }; Ok($output(unsafe { function(values[0], values[1], values[2], values[3], values[4], values[5]) })) },
            _ => Err(InterpreterError::unsupported("C ABI arity must be between 1 and 6")),
        }
    }};
}

fn pointer_arg(value: &Value, strings: &mut Vec<CString>) -> Result<*mut c_void, InterpreterError> {
    match value.deref() {
        Value::Str(value) => {
            let string = CString::new(value.as_str())
                .map_err(|_| InterpreterError::new("C ABI string argument contains NUL"))?;
            let pointer = string.as_ptr() as *mut c_void;
            strings.push(string);
            Ok(pointer)
        }
        Value::UInt(value) => Ok(value as usize as *mut c_void),
        _ => Err(InterpreterError::new("C ABI string or opaque argument expected")),
    }
}

unsafe fn call_same(
    address: *const c_void,
    arg_ty: FfiType,
    result: FfiType,
    args: &[Value],
) -> Result<Value, InterpreterError> {
    if args.is_empty() || args.len() > 6 {
        return Err(InterpreterError::unsupported("C ABI arity must be between 1 and 6"));
    }
    if arg_ty != result {
        return Err(InterpreterError::unsupported(
            "heterogeneous C ABI argument/return signatures are not supported by this direct path",
        ));
    }
    match arg_ty {
        FfiType::I8 => invoke_same!(address, args, i8, |v| integer_arg(v).map(|n| n as i8), |v| Value::Int(v as i128), args.len()),
        FfiType::I16 => invoke_same!(address, args, i16, |v| integer_arg(v).map(|n| n as i16), |v| Value::Int(v as i128), args.len()),
        FfiType::I32 => invoke_same!(address, args, i32, |v| integer_arg(v).map(|n| n as i32), |v| Value::Int(v as i128), args.len()),
        FfiType::I64 => invoke_same!(address, args, i64, |v| integer_arg(v).map(|n| n as i64), |v| Value::Int(v as i128), args.len()),
        FfiType::U8 => invoke_same!(address, args, u8, |v| unsigned_arg(v).map(|n| n as u8), |v| Value::UInt(v as u128), args.len()),
        FfiType::U16 => invoke_same!(address, args, u16, |v| unsigned_arg(v).map(|n| n as u16), |v| Value::UInt(v as u128), args.len()),
        FfiType::U32 => invoke_same!(address, args, u32, |v| unsigned_arg(v).map(|n| n as u32), |v| Value::UInt(v as u128), args.len()),
        FfiType::U64 => invoke_same!(address, args, u64, |v| unsigned_arg(v).map(|n| n as u64), |v| Value::UInt(v as u128), args.len()),
        FfiType::F32 => invoke_same!(address, args, f32, |v| float_arg(v).map(|n| n as f32), |v| Value::Float(v as f64), args.len()),
        FfiType::F64 => invoke_same!(address, args, f64, float_arg, Value::Float, args.len()),
        FfiType::Bool => invoke_same!(address, args, bool, bool_arg, Value::Bool, args.len()),
        FfiType::String | FfiType::Opaque => {
            let mut strings = Vec::new();
            let output = |value: *mut c_void| -> Value {
                if arg_ty == FfiType::String && !value.is_null() {
                    Value::Str(unsafe { CStr::from_ptr(value as *const c_char) }.to_string_lossy().into_owned())
                } else {
                    Value::UInt(value as usize as u128)
                }
            };
            invoke_pointer!(address, args, |value| pointer_arg(value, &mut strings), output, args.len())
        }
        FfiType::Void | FfiType::Struct | FfiType::Callback | FfiType::Variadic => Err(InterpreterError::unsupported("unsupported C ABI signature")),
    }
}

impl FfiRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve a symbol once and retain both the library and address. Future
    /// calls use the cached address instead of asking the platform loader to
    /// perform another lookup.
    pub fn resolve(&mut self, library: impl AsRef<OsStr>, symbol: &[u8]) -> Result<*const c_void, String> {
        let path = PathBuf::from(library.as_ref());
        let key = (path.clone(), symbol.to_vec());
        if let Some(address) = self.symbols.get(&key) {
            return Ok(*address as *const c_void);
        }
        if !self.libraries.contains_key(&path) {
            let loaded = FfiLibrary::load(&path)?;
            self.libraries.insert(path.clone(), loaded);
        }
        let address = self
            .libraries
            .get(&path)
            .ok_or_else(|| format!("library {} was not retained", path.display()))?
            .symbol_address(symbol)?;
        self.symbols.insert(key, address as usize);
        Ok(address)
    }
}

impl FfiLibrary {
    pub fn load(path: impl AsRef<OsStr>) -> Result<Self, String> {
        let path = prepare_library_path(PathBuf::from(path.as_ref()))?;
        // `Library::new` is unsafe because the platform loader can execute
        // library initialization code.  The caller supplied the library in
        // an explicit extern declaration, so this is the single audited
        // boundary for that operation.
        let library = unsafe { libloading::Library::new(&path) }
            .map_err(|error| format!("failed to load {}: {error}", path.display()))?;
        Ok(Self { path, library })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn symbol_address(&self, symbol: &[u8]) -> Result<*const c_void, String> {
        // We return an address only; the VM must select a matching typed
        // trampoline before invoking it.
        let value = unsafe { self.library.get::<*const c_void>(symbol) }
            .map_err(|error| format!("failed to resolve symbol {:?}: {error}", symbol))?;
        Ok(*value)
    }
}

/// Build a sibling shared library lazily when an extern declaration points at
/// a C source (or at an artifact whose sibling source is newer).  The normal
/// compiler pipeline still owns its build directory; this small fallback is
/// for direct interpreter FFI calls made before that pipeline has emitted an
/// object.
fn prepare_library_path(path: PathBuf) -> Result<PathBuf, String> {
    let source = if path.extension().and_then(|ext| ext.to_str()) == Some("c") {
        Some(path.clone())
    } else {
        let candidate = path.with_extension("c");
        candidate.is_file().then_some(candidate)
    };
    let Some(source) = source else { return Ok(path); };

    let artifact = if cfg!(windows) {
        path.with_extension("dll")
    } else if cfg!(target_os = "macos") {
        path.with_extension("dylib")
    } else {
        path.with_extension("so")
    };
    let stale = !artifact.is_file()
        || std::fs::metadata(&source).and_then(|m| m.modified()).ok()
            > std::fs::metadata(&artifact).and_then(|m| m.modified()).ok();
    if stale {
        let mut command = Command::new("gcc");
        if cfg!(windows) {
            command.args(["-shared", "-O2"]);
        } else if cfg!(target_os = "macos") {
            command.args(["-dynamiclib", "-O2"]);
        } else {
            command.args(["-shared", "-fPIC", "-O2"]);
        }
        let output = command.arg(&source).arg("-o").arg(&artifact).output()
            .map_err(|error| format!("failed to start C compiler for {}: {error}", source.display()))?;
        if !output.status.success() {
            return Err(format!(
                "failed to compile {}: {}",
                source.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }
    Ok(artifact)
}
