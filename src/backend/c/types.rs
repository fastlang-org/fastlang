//! C99 type mapping for FastLang `BaseType`.

use crate::frontend::parser::ast::{BaseType, Expr, Size};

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

/// Maps a FastLang `BaseType` to a C99 type spelling.
///
/// Returns `Err` with a diagnostic for any type outside the C99 MVP subset.
pub fn c_type(bt: &BaseType) -> Result<String, String> {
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
        BaseType::UChar => Ok("uint8_t".to_string()),
        BaseType::Str | BaseType::UStr => Ok("const char*".to_string()),
        BaseType::Bool => Ok("bool".to_string()),
        BaseType::Void => Ok("void".to_string()),
        BaseType::RawPointer(inner) => Ok(format!("{}*", c_type(inner)?)),
        BaseType::Address(inner) => Ok(format!("{}*", c_type(inner)?)),
        // Dynamic arrays lower to pointers to the element type in C99.
        BaseType::Array { base_type, .. } => Ok(format!("{}*", c_type(base_type)?)),
        BaseType::Struct { name, .. } | BaseType::Block { name, .. } => Ok(name.clone()),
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
        BaseType::Type(inner) => c_type(inner),
        // Generic parameters, function types, and other complex types are
        // unsupported in C99.
        _ => Err(unsupported("complex type")),
    }
}

pub fn generic_enum_args(name: &str, generics: &[BaseType]) -> Vec<BaseType> {
    let mut args = generics.to_vec();
    if name == "Result" && args.len() == 1 {
        args.push(BaseType::Array {
            base_type: Box::new(BaseType::Char),
            size: Box::new(None),
        });
    }
    args
}

pub fn generic_enum_c_name(name: &str, generics: &[BaseType]) -> String {
    let canonical = format!(
        "{}<{}>",
        name,
        generics
            .iter()
            .map(BaseType::as_str)
            .collect::<Vec<_>>()
            .join(",")
    );
    let encoded = canonical
        .as_bytes()
        .iter()
        .map(|byte| format!("{:02x}", byte))
        .collect::<String>();
    format!("__fl_enum_{}", encoded)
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
