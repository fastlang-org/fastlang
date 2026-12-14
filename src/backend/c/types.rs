//! C99 type mapping for FastLang `BaseType`.

use crate::frontend::parser::ast::{BaseType, Expr, Size};

use crate::middle_end::monomorphize as mono;

/// Strips `struct::`/`enum::`/`blueprint::` kind qualifiers from a type
/// spelling. Delegates to the middle-end monomorphizer, which owns the
/// canonical naming and generic-type alias registry.
pub fn canonical_type_spelling(spelling: &str) -> String {
    mono::canonical_type_spelling(spelling)
}

/// Canonical `name<arg,arg>` spelling used to key monomorphized aliases.
pub fn generic_type_canonical(name: &str, generics: &[BaseType]) -> String {
    mono::generic_type_canonical(name, generics)
}

/// Registers that the generic type spelled `name<provided...>` monomorphizes
/// to the C name `c_name`.
pub fn register_generic_type_alias(name: &str, provided: &[BaseType], c_name: &str) {
    mono::register_generic_type_alias(name, provided, c_name);
}

/// Returns the registered monomorphized C name for a generic type spelling.
pub fn lookup_generic_type_alias(name: &str, generics: &[BaseType]) -> Option<String> {
    mono::lookup_generic_type_alias(name, generics)
}

/// `Result<T>` historically monomorphizes with `E = char[]` appended when the
/// caller omits it.
pub fn generic_enum_args(name: &str, generics: &[BaseType]) -> Vec<BaseType> {
    mono::generic_enum_args(name, generics)
}

/// Infers a parameter's C type from its default expression when the source
/// omitted an explicit type (`name := expression`).
pub fn parameter_type(param: &crate::frontend::parser::ast::Param) -> BaseType {
    if !matches!(param.type_node, BaseType::Unknown | BaseType::Auto) {
        return param.type_node.clone();
    }
    let Some(default) = &param.default_value else {
        return param.type_node.clone();
    };
    if let Expr::Call { callee, .. } = default
        && let Expr::PropertyAccess { object, property } = &**callee
        && property == "default"
        && let Expr::Identifier(name) = &**object
    {
        if name.len() == 1 && name.chars().next().is_some_and(char::is_uppercase) {
            return BaseType::GenericParam(name.clone());
        }
        return BaseType::from_str(name);
    }
    crate::frontend::parser::ast::type_from_expr(default)
}

/// Smart-pointer wrapper blueprints that lower to a plain pointer to their
/// first type argument in C99. The `shared* counter` reference-counting
/// machinery is C++-only; every use site (method forwarding, `del`,
/// assignment, `Option` payloads) already handles `T*` receivers, and `del`
/// on the pointer frees the pointee — matching `unique` ownership and
/// remaining leak-tolerant for shared `mutRef`/`pointer` aliases.
/// `iterator` is deliberately excluded: it carries `idx`/`total` state that
/// a bare pointer cannot represent. `ref` borrows are still collapsed —
/// `del` on them is rejected by the analyzer before codegen, so the borrow
/// never reaches `__fl_free`.
pub fn normalize_wrapper_type(bt: &BaseType) -> BaseType {
    const WRAPPERS: &[&str] = &["mutRef", "pointer", "unique", "ref"];
    let (name, generics) = match bt {
        BaseType::Blueprint { name, generics, .. } | BaseType::Struct { name, generics, .. } => {
            (name.as_str(), generics.as_slice())
        }
        _ => return bt.clone(),
    };
    let leaf = name.rsplit("::").next().unwrap_or(name);
    if WRAPPERS.contains(&leaf)
        && let Some(inner) = generics.first()
    {
        // Function types already decay to pointers; `ref<Fn<...>>` and
        // friends lower to the bare function-pointer type, not `Fn**`.
        if matches!(
            inner,
            BaseType::Fn { .. } | BaseType::Lambda { .. } | BaseType::Method { .. }
        ) {
            return inner.clone();
        }
        return BaseType::RawPointer(Box::new(inner.clone()));
    }
    bt.clone()
}

/// True when `bt` is a smart-pointer wrapper blueprint (`mutRef<T>`,
/// `pointer<T>`, `unique<T>`, `ref<T>`) that `normalize_wrapper_type`
/// collapses to `T*`. Used to keep `.ptr`/`.counter` field accesses
/// meaningful at collapsed use sites.
pub fn is_pointer_wrapper(bt: &BaseType) -> bool {
    const WRAPPERS: &[&str] = &["mutRef", "pointer", "unique", "ref"];
    let (name, generics) = match bt {
        BaseType::Blueprint { name, generics, .. } | BaseType::Struct { name, generics, .. } => {
            (name.as_str(), generics.as_slice())
        }
        _ => return false,
    };
    let leaf = name.rsplit("::").next().unwrap_or(name);
    WRAPPERS.contains(&leaf) && !generics.is_empty()
}

/// Maps a FastLang `BaseType` to a C99 type spelling.
///
/// Returns `Err` with a diagnostic for any type outside the C99 MVP subset.
pub fn c_type(bt: &BaseType) -> Result<String, String> {
    let normalized = normalize_wrapper_type(bt);
    let bt = &normalized;
    match bt {
        BaseType::Tuple(_) => Ok(bt.tuple_struct_name().unwrap()),
        BaseType::Int(Size::S8) => Ok("int8_t".to_string()),
        BaseType::Int(Size::S16) => Ok("int16_t".to_string()),
        BaseType::Int(Size::S32) => Ok("int32_t".to_string()),
        BaseType::Int(Size::S64) => Ok("int64_t".to_string()),
        BaseType::Int(Size::S128) => Err(unsupported("int128")),
        BaseType::UInt(Size::S8) => Ok("uint8_t".to_string()),
        BaseType::UInt(Size::S16) => Ok("uint16_t".to_string()),
        BaseType::UInt(Size::S32) => Ok("uint32_t".to_string()),
        BaseType::UInt(Size::S64) => Ok("uint64_t".to_string()),
        BaseType::UInt(Size::S128) => Err(unsupported("uint128")),
        BaseType::USize => Ok("size_t".to_string()),
        BaseType::ISize => Ok("int64_t".to_string()),
        BaseType::Float(Size::S32) => Ok("float".to_string()),
        BaseType::Float(Size::S64) => Ok("double".to_string()),
        BaseType::Char => Ok("char".to_string()),
        // `uchar`/`ustr` mirror the C++ backend's `char32_t`/`char32_t*`
        // model: a code point is a `uint32_t`, and `ustr` is a
        // length-headered `uint32_t` array (identical layout to
        // `array<uchar>`).
        BaseType::UChar => Ok("uint32_t".to_string()),
        BaseType::Str => Ok("const char*".to_string()),
        BaseType::UStr => Ok("uint32_t*".to_string()),
        BaseType::Bool => Ok("bool".to_string()),
        BaseType::Void => Ok("void".to_string()),
        BaseType::RawPointer(inner) | BaseType::Address(inner) => {
            Ok(format!("{}*", c_type(inner)?))
        }
        // Dynamic arrays lower to pointers to the element type in C99.
        BaseType::Array { base_type, .. } => Ok(format!("{}*", c_type(base_type)?)),
        BaseType::Block { name, .. } => Ok(name.clone()),
        // Blueprints that refer to user-defined types map
        // to their name; generic parameters and unresolved blueprints are
        // not implemented yet (needs monomorphization).
        BaseType::Blueprint { name, generics, .. } => {
            if matches!(name.as_str(), "Option" | "Result") && !generics.is_empty() {
                return Ok(generic_enum_c_name(
                    name,
                    &generic_enum_args(name, generics),
                ));
            }
            if is_generic_param_name(name) {
                Err(unsupported("generic type parameter"))
            } else if !generics.is_empty() {
                // Generic user type (struct or enum): resolve through the
                // instantiation alias registry first so defaulted/partial
                // argument lists map to the concrete monomorphized name.
                if let Some(alias) = lookup_generic_type_alias(name, generics) {
                    return Ok(alias);
                }
                Ok(generic_struct_c_name(name, generics))
            } else {
                // Strip any `blueprint::` namespace prefix for the C type name.
                let stripped = name.rsplit("::").next().unwrap_or(name);
                Ok(stripped.to_string())
            }
        }
        BaseType::Enum { name, generics, .. } => {
            if generics.is_empty() {
                Ok(name.clone())
            } else {
                Ok(generic_enum_c_name(
                    name,
                    &generic_enum_args(name, generics),
                ))
            }
        }
        BaseType::Struct { name, generics, .. } => {
            if generics.is_empty() {
                Ok(name.clone())
            } else {
                Ok(generic_struct_c_name(name, generics))
            }
        }
        BaseType::Type(inner) => c_type(inner),
        // Opaque handles: `auto`/`unknown` in extern `@c` signatures (C
        // pointers like `sqlite3*`, `pthread_t`, `FILE*`) and FastLang
        // functions with inferred/opaque types lower to `void*`.
        BaseType::Auto | BaseType::Unknown => Ok("void*".to_string()),
        // Meta-types (`function`, `object`, `identifier`, `expr`, ...) are
        // erased at runtime: values pass through `void*` and call sites
        // re-cast to the concrete signature.
        BaseType::Function { .. }
        | BaseType::Object
        | BaseType::Identifier
        | BaseType::Expr
        | BaseType::TypeExpr(_)
        | BaseType::New(_) => Ok("void*".to_string()),
        // `number` ("any numeric") has no single C99 spelling; `int64_t`
        // preserves the integer results produced by std (`fmt::numberfy`)
        // and matches the C++ backend's `auto` deduction for those bodies.
        BaseType::Number => Ok("int64_t".to_string()),
        // Function types lower to C function pointers. `lambda`/`Fn`/
        // `Method` share the `(params..., return)` shape; untyped slots
        // fall back to `int64_t` (lambda expressions infer concrete types
        // before this is reached for real signatures).
        BaseType::Fn {
            params,
            return_type,
            ..
        }
        | BaseType::Lambda {
            params,
            return_type,
            ..
        }
        | BaseType::Method {
            params,
            return_type,
            ..
        } => Ok(fn_ptr_alias_name(params, return_type)),
        // Generic parameters and other complex types are
        // unsupported in C99.
        _ => Err(format!(
            "not supported by C99 backend yet: complex type {:?}",
            bt
        )),
    }
}

pub fn generic_enum_c_name(name: &str, generics: &[BaseType]) -> String {
    mono::mono_enum_name(name, generics)
}

/// Deterministic C name for a monomorphized generic `struct` instantiation.
pub fn generic_struct_c_name(name: &str, generics: &[BaseType]) -> String {
    mono::mono_struct_name(name, generics)
}

/// Returns true when the type is a signed integer type.
pub fn is_signed_int(bt: &BaseType) -> bool {
    matches!(bt, BaseType::Int(_) | BaseType::ISize)
}

/// Returns true when the type is an unsigned integer type.
pub fn is_unsigned_int(bt: &BaseType) -> bool {
    matches!(bt, BaseType::UInt(_) | BaseType::USize)
}

/// Returns true when the type is any integer type.
pub fn is_int(bt: &BaseType) -> bool {
    is_signed_int(bt) || is_unsigned_int(bt)
}

/// Returns true when the type is a floating point type.
pub fn is_float(bt: &BaseType) -> bool {
    matches!(bt, BaseType::Float(_))
}

/// Returns true when the type is a string type.
pub fn is_string(bt: &BaseType) -> bool {
    matches!(bt, BaseType::Str | BaseType::UStr)
}

/// Returns true when the type is bool.
pub fn is_bool(bt: &BaseType) -> bool {
    matches!(bt, BaseType::Bool)
}

fn unsupported(feature: &str) -> String {
    format!("not supported by C99 backend yet: {}", feature)
}

/// Returns true when a blueprint name looks like a generic type parameter
/// (single uppercase letter, possibly with `...` variadic prefix) rather than
/// a user-defined type name.
fn is_generic_param_name(name: &str) -> bool {
    // Strip variadic prefix and any namespace/blueprint prefix.
    let stripped = name.strip_prefix("...").unwrap_or(name);
    let stripped = stripped.rsplit("::").next().unwrap_or(stripped);
    // Single uppercase letter (T, K, V, ...) is the generic param convention.
    stripped.len() == 1
        && stripped
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
}

thread_local! {
    /// Every `__fl_fnptr_*` alias spelling ever produced by `c_type`,
    /// `fn_ptr_decl`, or `fn_ptr_typedef`, mapped to its typedef
    /// definition. Codegen can spell these aliases for locals, casts, and
    /// synthesized functions long after `emit_fn_ptr_typedefs_for` ran;
    /// `repair_late_tu_decls` consults this registry to inject any
    /// missing typedefs into the finished translation units.
    static FN_PTR_TYPEDEF_REGISTRY: std::cell::RefCell<
        std::collections::BTreeMap<String, String>,
    > = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

fn register_fn_ptr_typedef(name: &str, definition: String) {
    FN_PTR_TYPEDEF_REGISTRY.with(|registry| {
        registry
            .borrow_mut()
            .entry(name.to_string())
            .or_insert(definition);
    });
}

/// Snapshot of all registered function-pointer typedefs.
pub fn registered_fn_ptr_typedefs() -> std::collections::BTreeMap<String, String> {
    FN_PTR_TYPEDEF_REGISTRY.with(|registry| registry.borrow().clone())
}

/// Deterministic C identifier for a function-pointer signature.
pub fn fn_ptr_alias_name(params: &[BaseType], return_type: &BaseType) -> String {
    let spelling = format!("{:?}->{:?}", params, return_type);
    let hash = spelling.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    let name = format!("__fl_fnptr_{:016x}", hash);
    // Best-effort registration: nested signatures recurse through
    // `c_type` and register themselves on the way back up.
    if let (Ok(ret), Ok(param_list)) = (fn_ptr_ret(return_type), fn_ptr_param_types(params)) {
        register_fn_ptr_typedef(
            &name,
            format!("typedef {} (*{})({});", ret, name, param_list),
        );
    }
    name
}

pub fn fn_ptr_typedef(
    params: &[BaseType],
    return_type: &BaseType,
) -> Result<(String, String), String> {
    let name = fn_ptr_alias_name(params, return_type);
    let definition = format!(
        "typedef {} (*{})({});",
        fn_ptr_ret(return_type)?,
        name,
        fn_ptr_param_types(params)?
    );
    Ok((name, definition))
}

pub fn collect_fn_ptr_typedefs(
    bt: &BaseType,
    definitions: &mut std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    match normalize_wrapper_type(bt) {
        BaseType::Fn {
            params,
            return_type,
            ..
        }
        | BaseType::Lambda {
            params,
            return_type,
            ..
        }
        | BaseType::Method {
            params,
            return_type,
            ..
        } => {
            let (name, definition) = fn_ptr_typedef(&params, &return_type)?;
            definitions.insert(name, definition);
            for param in params {
                collect_fn_ptr_typedefs(&param, definitions)?;
            }
            collect_fn_ptr_typedefs(&return_type, definitions)?;
        }
        BaseType::RawPointer(inner)
        | BaseType::Address(inner)
        | BaseType::Array {
            base_type: inner, ..
        }
        | BaseType::Type(inner) => {
            collect_fn_ptr_typedefs(&inner, definitions)?;
        }
        BaseType::Tuple(fields) => {
            for (_, field) in fields {
                collect_fn_ptr_typedefs(&field, definitions)?;
            }
        }
        BaseType::Struct { generics, .. }
        | BaseType::Enum { generics, .. }
        | BaseType::Blueprint { generics, .. } => {
            for generic in generics {
                collect_fn_ptr_typedefs(&generic, definitions)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Returns the parameter-type list inside a function-pointer spelling
/// (`int32_t, const char*`), shared by `fn_ptr_c_type`/`fn_ptr_decl`.
fn fn_ptr_param_types(params: &[BaseType]) -> Result<String, String> {
    if params.is_empty() {
        return Ok("void".to_string());
    }
    params
        .iter()
        .map(|p| match p {
            BaseType::Unknown | BaseType::Auto | BaseType::GenericParam(_) => {
                Ok("int64_t".to_string())
            }
            other => c_type(other),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|v| v.join(", "))
}

/// Returns the return-type spelling for a function-pointer type.
fn fn_ptr_ret(return_type: &BaseType) -> Result<String, String> {
    match return_type {
        BaseType::Unknown | BaseType::Auto | BaseType::GenericParam(_) => Ok("int64_t".to_string()),
        other => c_type(other),
    }
}

/// If `bt` is a function type (`Fn`/`Lambda`/`Method`, including inside
/// collapsed wrappers), returns its `(params, return_type)` signature.
pub fn fn_signature(bt: &BaseType) -> Option<(Vec<BaseType>, BaseType)> {
    match normalize_wrapper_type(bt) {
        BaseType::Fn {
            params,
            return_type,
            ..
        }
        | BaseType::Lambda {
            params,
            return_type,
            ..
        }
        | BaseType::Method {
            params,
            return_type,
            ..
        } => Some((params, return_type.as_ref().clone())),
        _ => None,
    }
}

/// Renders a named declaration `decl` for type `bt`, inserting the name
/// into function-pointer declarators (`ret (*name)(params)`,
/// `ret (**name)(params)`) where appending ` name` to `c_type` would be
/// invalid C.
pub fn named_decl(name: &str, bt: &BaseType) -> Result<String, String> {
    Ok(format!("{} {}", c_type(bt)?, name))
}

/// Renders a named function-pointer declaration `ret (*name)(params)`.
/// Used wherever a `lambda`/`Fn`-typed variable or parameter is declared,
/// since `ret (*)(params) name` is not valid C declarator syntax.
pub fn fn_ptr_decl(
    name: &str,
    params: &[BaseType],
    return_type: &BaseType,
) -> Result<String, String> {
    Ok(format!(
        "{} {}",
        fn_ptr_alias_name(params, return_type),
        name
    ))
}
