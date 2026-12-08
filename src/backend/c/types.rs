//! C99 type mapping for FastLang `BaseType`.

use crate::frontend::parser::ast::{BaseType, Size};

/// Maps a FastLang `BaseType` to a C99 type spelling.
///
/// Returns `Err` with a diagnostic for any type outside the C99 MVP subset.
pub fn c_type(bt: &BaseType) -> Result<String, String> {
    match bt {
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
        BaseType::Struct { name, .. }
        | BaseType::Blueprint { name, .. }
        | BaseType::Class { name, .. }
        | BaseType::Block { name, .. }
        | BaseType::Enum { name, .. } => Ok(name.clone()),
        BaseType::Type(inner) => c_type(inner),
        other => Err(unsupported(&other.as_str())),
    }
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
