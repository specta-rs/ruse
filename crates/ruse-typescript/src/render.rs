//! Rendering `specta` types and scalar values into TypeScript.

use std::{borrow::Cow, collections::BTreeMap};

use ruse::Schema;
use specta::{
    Format, FormatError, Types,
    datatype::{DataType, Field, Fields, NamedDataType, NamedReferenceType, Primitive, Reference},
};
use specta_typescript::Typescript;

use crate::{Bigint, Config, Error, plan::BodyValue};

/// Renders a body's value type.
pub(crate) fn body_type(
    exporter: &Typescript,
    types: &Types,
    value: BodyValue,
    config: &Config,
) -> Result<String, Error> {
    match value {
        BodyValue::Structured(schema) => type_of(exporter, types, schema, config),
        BodyValue::Text => Ok("string".into()),
        BodyValue::Binary => Ok("globalThis.Uint8Array".into()),
    }
}

/// Renders a schema as the TypeScript type a value of it has.
pub(crate) fn type_of(
    exporter: &Typescript,
    types: &Types,
    schema: Schema,
    config: &Config,
) -> Result<String, Error> {
    let dt = root_data_type(schema, config)?;
    if let Some(name) = tagged_name(&dt) {
        return Ok(name);
    }
    specta_typescript::primitives::reference(exporter, types, &dt).map_err(Error::Typescript)
}

/// The name of an inline `{"_tag": ".."}` body, when it has one.
///
/// The predefined errors in `ruse::errors` have a manual `specta::Type` impl
/// that produces this shape instead of a named declaration. Naming it here
/// gives the client a real exported type rather than an inline literal.
pub(crate) fn tagged_name(dt: &DataType) -> Option<String> {
    let DataType::Struct(strct) = dt else {
        return None;
    };
    let Fields::Named(named) = &strct.fields else {
        return None;
    };
    if named.fields.len() != 1 {
        return None;
    }
    let (field, value) = &named.fields[0];
    if field.as_ref() != "_tag" {
        return None;
    }
    let DataType::Enum(enm) = value.ty.as_ref()? else {
        return None;
    };
    if enm.variants.len() != 1 || !matches!(enm.variants[0].1.fields, Fields::Unit) {
        return None;
    }
    let name = enm.variants[0].0.to_string();
    is_identifier(&name).then_some(name)
}

fn is_identifier(value: &str) -> bool {
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || matches!(first, '_' | '$')) {
        return false;
    }
    characters.all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '$'))
}

/// Builds a schema's datatype, applying the big-integer mapping.
pub(crate) fn root_data_type(schema: Schema, config: &Config) -> Result<DataType, Error> {
    let dt = schema.data_type(&mut Types::default());
    if config.bigint_value() == Bigint::Forbid {
        return Ok(dt);
    }

    let mut temp = Types::default();
    let mut declaration = NamedDataType::new("__ruse_root");
    declaration.ty = Some(dt);
    temp.declare(declaration);
    let formatted = temp
        .format(&BigintFormat(config.bigint_value()))
        .map_err(Error::Format)?;
    formatted
        .iter_unsorted()
        .next()
        .and_then(|declaration| declaration.ty.clone())
        .ok_or_else(|| Error::UnsupportedType {
            message: "a type could not be formatted for TypeScript".into(),
        })
}

/// The field of a flat struct, as the client needs it.
pub(crate) struct FieldInfo {
    /// The field's wire name.
    pub(crate) name: String,
    /// Whether the field may be absent.
    pub(crate) optional: bool,
    /// Whether the field is a list.
    pub(crate) list: bool,
    /// How one value of the field is parsed from a string.
    pub(crate) shape: Shape,
}

/// How a scalar is parsed from a string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// A string or an enum variant.
    String,
    /// A number.
    Number,
    /// A boolean.
    Bool,
    /// A `bigint`.
    BigInt,
    /// Anything else, passed through and cast by the caller.
    Other,
}

/// The fields of a flat struct, following named references.
pub(crate) fn fields(
    types: &Types,
    schema: Schema,
    config: &Config,
) -> Result<Vec<FieldInfo>, Error> {
    let dt = root_data_type(schema, config)?;
    let fields = struct_fields(&dt, types).ok_or_else(|| Error::UnsupportedType {
        message: "a response headers or form body is not a flat struct".into(),
    })?;
    Ok(fields
        .into_iter()
        .filter_map(|(name, field)| {
            let ty = field.ty.as_ref()?;
            let nullable = is_nullable(ty);
            let inner = strip_nullable(ty);
            // `Vec<T>` is a named reference to an inline list, so resolve it
            // before deciding whether the field is a list.
            let resolved = resolve(inner, types).unwrap_or(inner);
            let (list, item) = match resolved {
                DataType::List(list) => (true, list.ty.as_ref()),
                other => (false, other),
            };
            Some(FieldInfo {
                name,
                optional: field.optional || nullable,
                list,
                shape: shape(item, types, config.bigint_value()),
            })
        })
        .collect())
}

/// An object literal that reads a declared response headers type.
pub(crate) fn header_object(fields: &[FieldInfo], indent: usize) -> String {
    let mut out = String::from("{\n");
    for field in fields {
        out.push_str(&" ".repeat(indent + 2));
        out.push('[');
        out.push_str(&ts_string(&field.name));
        out.push_str("]: ");
        out.push_str(&header_expr(field));
        out.push_str(",\n");
    }
    out.push_str(&" ".repeat(indent));
    out.push('}');
    out
}

/// An object literal that reads a form body's pairs.
pub(crate) fn form_object(fields: &[FieldInfo], indent: usize) -> String {
    let mut out = String::from("{\n");
    for field in fields {
        out.push_str(&" ".repeat(indent + 2));
        out.push('[');
        out.push_str(&ts_string(&field.name));
        out.push_str("]: ");
        out.push_str(&form_expr(field));
        out.push_str(",\n");
    }
    out.push_str(&" ".repeat(indent));
    out.push('}');
    out
}

fn header_expr(field: &FieldInfo) -> String {
    let name = ts_string(&field.name);
    let required = format!("__ruseHeader(__response.headers, {name})");
    if field.list {
        let map = item_map(field.shape);
        if field.optional {
            format!(
                "__ruseOptional(__response.headers, {name}, (value) => value.split(\", \"){map})"
            )
        } else {
            format!("{required}.split(\", \"){map}")
        }
    } else if field.optional {
        let parse = parse_expr(field.shape, "value");
        if parse == "value" {
            format!("__ruseOptional(__response.headers, {name}, (value) => value)")
        } else {
            format!("__ruseOptional(__response.headers, {name}, (value) => {parse})")
        }
    } else {
        parse_expr(field.shape, &required)
    }
}

fn form_expr(field: &FieldInfo) -> String {
    let name = ts_string(&field.name);
    let value = format!("__form[{name}]");
    if field.list {
        let map = item_map(field.shape);
        let list = format!("__ruseList({value}, {name}){map}");
        if field.optional {
            format!("({value} === undefined ? null : {list})")
        } else {
            list
        }
    } else {
        let scalar = format!("__ruseScalar({value}, {name})");
        let parse = parse_expr(field.shape, &scalar);
        if field.optional {
            format!("({value} === undefined ? null : {parse})")
        } else {
            parse
        }
    }
}

fn item_map(shape: Shape) -> String {
    let parse = parse_expr(shape, "value");
    if parse == "value" {
        String::new()
    } else {
        format!(".map((value) => {parse})")
    }
}

fn parse_expr(shape: Shape, value: &str) -> String {
    match shape {
        Shape::String | Shape::Other => value.to_owned(),
        Shape::Number => format!("Number({value})"),
        Shape::Bool => format!("({value} === \"true\")"),
        Shape::BigInt => format!("BigInt({value})"),
    }
}

/// A TypeScript string literal.
fn ts_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}

fn shape(dt: &DataType, types: &Types, bigint: Bigint) -> Shape {
    match dt {
        DataType::Primitive(primitive) => match primitive {
            Primitive::str | Primitive::char => Shape::String,
            Primitive::bool => Shape::Bool,
            Primitive::i64
            | Primitive::isize
            | Primitive::u64
            | Primitive::usize
            | Primitive::i128
            | Primitive::u128
            | Primitive::f128 => {
                if bigint == Bigint::BigInt {
                    Shape::BigInt
                } else {
                    Shape::Number
                }
            }
            _ => Shape::Number,
        },
        DataType::Nullable(inner) => shape(inner, types, bigint),
        DataType::Reference(Reference::Named(reference)) => match &reference.inner {
            NamedReferenceType::Inline { dt, .. } => shape(dt, types, bigint),
            NamedReferenceType::Reference { .. } => types
                .get(reference)
                .and_then(|declaration| declaration.ty.as_ref())
                .map_or(Shape::Other, |dt| shape(dt, types, bigint)),
            NamedReferenceType::Recursive(_) => Shape::Other,
        },
        _ => Shape::Other,
    }
}

/// The field list of a flat struct, following named references.
fn struct_fields(dt: &DataType, types: &Types) -> Option<Vec<(String, Field)>> {
    match resolve(dt, types)? {
        DataType::Struct(strct) => match &strct.fields {
            Fields::Named(named) => Some(
                named
                    .fields
                    .iter()
                    .map(|(name, field)| (name.to_string(), field.clone()))
                    .collect(),
            ),
            Fields::Unnamed(_) | Fields::Unit => None,
        },
        _ => None,
    }
}

fn resolve<'a>(dt: &'a DataType, types: &'a Types) -> Option<&'a DataType> {
    match dt {
        DataType::Reference(Reference::Named(reference)) => match &reference.inner {
            NamedReferenceType::Reference { .. } => {
                resolve(types.get(reference)?.ty.as_ref()?, types)
            }
            NamedReferenceType::Inline { dt, .. } => resolve(dt, types),
            NamedReferenceType::Recursive(_) => None,
        },
        other => Some(other),
    }
}

fn is_nullable(dt: &DataType) -> bool {
    matches!(dt, DataType::Nullable(_))
}

fn strip_nullable(dt: &DataType) -> &DataType {
    match dt {
        DataType::Nullable(inner) => strip_nullable(inner),
        other => other,
    }
}

/// Rewrites 64-bit integer primitives so `specta-typescript` can render them.
pub(crate) struct BigintFormat(Bigint);

/// The format used to export the type graph.
pub(crate) fn export_format(config: &Config) -> BigintFormat {
    BigintFormat(config.bigint_value())
}

impl Format for BigintFormat {
    fn map_types<'a>(&'a self, types: &'a Types) -> Result<Cow<'a, Types>, FormatError> {
        Ok(Cow::Borrowed(types))
    }

    fn map_type<'a>(
        &'a self,
        _: &'a Types,
        dt: &'a DataType,
    ) -> Result<Cow<'a, DataType>, FormatError> {
        let DataType::Primitive(
            Primitive::i64
            | Primitive::isize
            | Primitive::u64
            | Primitive::usize
            | Primitive::i128
            | Primitive::u128
            | Primitive::f128,
        ) = dt
        else {
            return Ok(Cow::Borrowed(dt));
        };
        let raw = match self.0 {
            Bigint::Number => "number",
            Bigint::BigInt => "bigint",
            Bigint::Forbid => return Ok(Cow::Borrowed(dt)),
        };
        Ok(Cow::Owned(DataType::Reference(specta_typescript::define(
            raw,
        ))))
    }
}

/// Rejects two different types with the same TypeScript name.
pub(crate) fn check_duplicate_names(types: &Types) -> Result<(), Error> {
    let mut seen = BTreeMap::new();
    for declaration in types.iter_sorted() {
        if declaration.ty.is_none() {
            continue;
        }
        if let Some(first) =
            seen.insert(declaration.name.as_ref(), declaration.module_path.as_ref())
            && first != declaration.module_path.as_ref()
        {
            return Err(Error::DuplicateTypeName {
                name: declaration.name.to_string(),
                first: first.to_owned(),
                second: declaration.module_path.to_string(),
            });
        }
    }
    Ok(())
}

/// Reserves the `DecodeError` name for the type the client emits itself.
pub(crate) fn check_decode_error_name(types: &Types) -> Result<(), Error> {
    for declaration in types.iter_sorted() {
        if declaration.ty.is_some() && declaration.name == "DecodeError" {
            return Err(Error::DuplicateTypeName {
                name: "DecodeError".into(),
                first: declaration.module_path.to_string(),
                second: "ruse::codec::DecodeError".into(),
            });
        }
    }
    Ok(())
}
